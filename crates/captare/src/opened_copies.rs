//! Copies taken out of archives, backups and links that were opened in another program.
//!
//! They are temporary: [`crate::archiving`] empties their folder when Captare starts and
//! quits. But another program may have saved changes to one, and then it is the only copy of
//! them. So each file is noted as it was when it was opened, and before the folder is emptied
//! everything that changed since, or was saved beside it, is moved to a folder of the user's.
//! What can't be moved stays where it is.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::UNIX_EPOCH;

use anyhow::{Context as _, Result};
use captare_core::config::Config;
use captare_core::fsutil;
use gpui::App;
use serde::{Deserialize, Serialize};

use crate::command::Command;
use crate::i18n::tr;

/// The folder edited copies are moved to, inside the screenshots folder.
const FOLDER: &str = "Edited Copies";

/// The folders of the scratch folder that hold such copies, each in a folder of its own.
const PLACES: [&str; 2] = ["open", "links"];

/// A file's size and time of change: what tells that it was changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
struct Stamp {
    size: u64,
    /// Nanoseconds since 1970.
    changed: i64,
}

impl Stamp {
    fn of(file: &Path) -> std::io::Result<Stamp> {
        let m = std::fs::metadata(file)?;
        let changed = m.modified()?.duration_since(UNIX_EPOCH).map(|d| d.as_nanos() as i64).unwrap_or(0);
        Ok(Stamp { size: m.len(), changed })
    }
}

/// Kept on disk: Captare may not get to clean up before it is started again.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct Notes {
    /// The folder of each opened copy, with its files as they were taken out.
    folders: BTreeMap<PathBuf, BTreeMap<PathBuf, Stamp>>,
    /// Edited copies that were moved, which the user hasn't been told about.
    moved: Vec<PathBuf>,
}

/// Where the notes are kept, and one change to them at a time.
struct Store {
    /// The scratch folder.
    scratch: PathBuf,
    file: PathBuf,
}

static LOCK: Mutex<()> = Mutex::new(());

fn store() -> Store {
    let scratch = crate::archiving::scratch_dir();
    Store { file: scratch.with_file_name("opened-copies.json"), scratch }
}

/// `path` is about to be opened in another program. If it is a temporary copy, note how it is
/// now. An error means it can't be, so changes to it would be lost: don't open it.
pub fn note(path: &Path) -> Result<()> {
    store().note(path, false)
}

/// A new copy was just made beside one that is noted already.
pub fn note_new(path: &Path) -> Result<()> {
    store().note(path, true)
}

/// Where edited copies go: the first of these that can be written to.
pub fn places(cfg: &Config) -> [PathBuf; 2] {
    [cfg.output.screenshots_dir.join(FOLDER), captare_core::paths::data_dir().join(FOLDER)]
}

/// Move every edited copy to a folder of the user's. Returns the folders that must not be
/// emptied, because something in them could not be moved.
pub fn keep_edited(to: &[PathBuf]) -> HashSet<PathBuf> {
    store().keep_edited(to)
}

/// Say where the edited copies are that were moved since this was said last.
pub fn tell(moved: Vec<PathBuf>, cx: &App) {
    let Some(first) = moved.first() else { return };
    let folder = first.parent().unwrap_or(first).display().to_string();
    let body = format!("{}\n{folder}", trn!("{n} file you changed in another program was kept in:", "{n} files you changed in other programs were kept in:", moved.len()));
    crate::pipeline::notify(tr("Edited Copies Kept"), body, None, vec![(Command::RevealPath { path: first.clone() }, tr("Show in Folder"))], cx);
}

/// The edited copies that were moved since this was asked last.
pub fn take_moved() -> Vec<PathBuf> {
    store().take_moved()
}

/// Files that programs and systems leave in a folder, not something the user saved.
fn is_litter(file: &Path) -> bool {
    let name = file.file_name().unwrap_or_default().to_string_lossy().to_lowercase();
    ["thumbs.db", "desktop.ini", ".ds_store", ".directory"].contains(&name.as_str()) || name.starts_with("~$") || name.starts_with(".~lock.") || name.ends_with(".partial")
}

/// The regular files in `dir`, also in folders in it.
fn files_in(dir: &Path, out: &mut Vec<PathBuf>) -> std::io::Result<()> {
    for e in std::fs::read_dir(dir)? {
        let e = e?;
        let t = e.file_type()?;
        if t.is_dir() {
            files_in(&e.path(), out)?;
        } else if t.is_file() {
            out.push(e.path());
        }
    }
    Ok(())
}

impl Store {
    fn read(&self) -> Result<Notes> {
        match std::fs::read(&self.file) {
            Ok(b) => serde_json::from_slice(&b).with_context(|| format!("reading {}", self.file.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Notes::default()),
            Err(e) => Err(e).with_context(|| format!("reading {}", self.file.display())),
        }
    }

    fn write(&self, n: &Notes) -> Result<()> {
        if n.folders.is_empty() && n.moved.is_empty() {
            return match std::fs::remove_file(&self.file) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
                _ => Ok(()),
            };
        }
        if let Some(dir) = self.file.parent() {
            fsutil::ensure_private_dir(dir)?;
        }
        Ok(fsutil::atomic_write(&self.file, &serde_json::to_vec(n)?, 0o600)?)
    }

    /// The folder a temporary copy has for itself (`open/KEY`), `None` for any other file.
    fn folder_of(&self, path: &Path) -> Option<PathBuf> {
        let mut parts = path.strip_prefix(&self.scratch).ok()?.components();
        let place = parts.next()?;
        let key = parts.next()?;
        parts.next()?;
        PLACES.iter().any(|p| place.as_os_str() == *p).then(|| self.scratch.join(place).join(key))
    }

    fn note(&self, path: &Path, new: bool) -> Result<()> {
        let Some(folder) = self.folder_of(path) else { return Ok(()) };
        let _one = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut n = self.read()?;
        // Opened before: how it is now may already be what the user made of it.
        if n.folders.contains_key(&folder) && !new {
            return Ok(());
        }
        n.folders.entry(folder).or_default().insert(path.to_path_buf(), Stamp::of(path)?);
        self.write(&n)
    }

    fn keep_edited(&self, to: &[PathBuf]) -> HashSet<PathBuf> {
        let _one = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut stay = HashSet::new();
        let mut n = match self.read() {
            Ok(n) => n,
            // Nothing tells which are changed: keep every copy.
            Err(e) => {
                log::error!("the notes about opened copies can't be read, so all copies are kept: {e:#}");
                let folders = PLACES.iter().flat_map(|p| std::fs::read_dir(self.scratch.join(p)).into_iter().flatten().flatten());
                Notes { folders: folders.map(|e| (e.path(), BTreeMap::new())).collect(), moved: Vec::new() }
            }
        };
        if n.folders.is_empty() {
            return stay;
        }
        for (folder, known) in &mut n.folders {
            let mut files = Vec::new();
            match files_in(folder, &mut files) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => {
                    log::warn!("{} stays: it can't be looked through for edited copies: {e}", folder.display());
                    stay.insert(folder.clone());
                    continue;
                }
                Ok(()) => {}
            }
            for f in files {
                let now = Stamp::of(&f).ok();
                if is_litter(&f) || now.is_some() && now == known.get(&f).copied() || now.is_some_and(|s| s.size == 0) {
                    continue;
                }
                match to.iter().find_map(|dir| crate::headless::move_into(&f, dir).map_err(|e| log::warn!("an edited copy can't go to {}: {e:#}", dir.display())).ok()) {
                    Some(kept) => {
                        log::info!("{} was changed in another program: kept as {}", f.display(), kept.display());
                        n.moved.push(kept);
                        // Should it still be there (in use), only later changes count.
                        if let Some(s) = now {
                            known.insert(f, s);
                        }
                    }
                    None => {
                        log::error!("the edited copy {} can't be moved anywhere: it stays there", f.display());
                        stay.insert(folder.clone());
                    }
                }
            }
        }
        // A program may still save into a folder that is left: its notes stay as long.
        if let Err(e) = self.write(&n) {
            log::error!("the notes about opened copies can't be saved: {e:#}");
        }
        stay
    }

    /// Drop the notes on folders that are gone, and return what was moved.
    fn take_moved(&self) -> Vec<PathBuf> {
        let _one = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let Ok(mut n) = self.read() else { return Vec::new() };
        let folders = n.folders.len();
        n.folders.retain(|f, _| f.exists());
        let moved = std::mem::take(&mut n.moved);
        if (!moved.is_empty() || n.folders.len() != folders)
            && let Err(e) = self.write(&n)
        {
            log::warn!("the notes about opened copies can't be saved: {e:#}");
        }
        moved
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A scratch folder with one opened copy, and where edited ones go.
    fn setup() -> (tempfile::TempDir, Store, PathBuf, PathBuf) {
        let t = tempfile::tempdir().unwrap();
        let scratch = t.path().join("archive-view");
        let copy = scratch.join("open/a-1/shot.png");
        std::fs::create_dir_all(copy.parent().unwrap()).unwrap();
        std::fs::write(&copy, "original").unwrap();
        let s = Store { file: t.path().join("opened-copies.json"), scratch };
        s.note(&copy, false).unwrap();
        let to = t.path().join("Edited Copies");
        (t, s, copy, to)
    }

    #[test]
    fn an_unchanged_copy_is_left_to_be_removed() {
        let (_t, s, copy, to) = setup();
        assert!(s.keep_edited(std::slice::from_ref(&to)).is_empty());
        assert!(copy.exists() && !to.exists());
        std::fs::remove_dir_all(copy.parent().unwrap()).unwrap();
        assert!(s.take_moved().is_empty());
        assert!(!s.file.exists(), "no notes are left");
    }

    #[test]
    fn what_was_edited_or_saved_beside_it_is_kept() {
        let (_t, s, copy, to) = setup();
        std::fs::write(&copy, "edited by the user").unwrap();
        // Opened again: that is not how it was taken out.
        s.note(&copy, false).unwrap();
        std::fs::write(copy.with_file_name("shot 2.png"), "saved as").unwrap();
        std::fs::write(copy.with_file_name("Thumbs.db"), "litter").unwrap();
        std::fs::create_dir_all(&to).unwrap();
        std::fs::write(to.join("shot.png"), "an earlier one").unwrap();
        assert!(s.keep_edited(std::slice::from_ref(&to)).is_empty());
        let moved = s.take_moved();
        assert_eq!(moved.len(), 2);
        assert_eq!(std::fs::read_to_string(to.join("shot.png")).unwrap(), "an earlier one");
        assert_eq!(std::fs::read_to_string(to.join("shot 2.png")).unwrap(), "saved as");
        assert!(moved.iter().any(|m| std::fs::read_to_string(m).unwrap() == "edited by the user"));
        assert!(!copy.exists() && copy.with_file_name("Thumbs.db").exists());
        assert!(s.take_moved().is_empty(), "told once");
        // The program is still open and saves again.
        std::fs::write(&copy, "edited once more").unwrap();
        assert!(s.keep_edited(&[to]).is_empty());
        assert_eq!(std::fs::read_to_string(&s.take_moved()[0]).unwrap(), "edited once more");
    }

    #[test]
    fn a_new_copy_beside_an_edited_one_is_not_an_edit() {
        let (_t, s, copy, to) = setup();
        std::fs::write(&copy, "edited by the user").unwrap();
        let second = copy.with_file_name("shot-copy-1.png");
        std::fs::write(&second, "original").unwrap();
        s.note(&second, true).unwrap();
        assert!(s.keep_edited(&[to]).is_empty());
        assert_eq!(s.take_moved().len(), 1);
        assert!(second.exists() && !copy.exists());
    }

    #[test]
    fn it_stays_when_it_cannot_be_moved() {
        let (t, s, copy, to) = setup();
        std::fs::write(&copy, "edited by the user").unwrap();
        let file = t.path().join("a file");
        std::fs::write(&file, "").unwrap();
        // No folder can be made inside a file.
        let stay = s.keep_edited(&[file.join("x")]);
        assert_eq!(stay, HashSet::from([copy.parent().unwrap().to_path_buf()]));
        assert_eq!(std::fs::read_to_string(&copy).unwrap(), "edited by the user");
        // The second choice, next time.
        assert!(s.keep_edited(&[file.join("x"), to.clone()]).is_empty());
        assert_eq!(std::fs::read_to_string(to.join("shot.png")).unwrap(), "edited by the user");
    }

    #[test]
    fn without_notes_every_copy_is_kept() {
        let (_t, s, copy, to) = setup();
        std::fs::write(&s.file, "{broken").unwrap();
        assert!(s.note(&copy, false).is_err());
        assert!(s.keep_edited(std::slice::from_ref(&to)).is_empty());
        assert!(to.join("shot.png").exists());
    }

    #[test]
    fn only_temporary_copies_are_noted() {
        let (t, s, copy, _) = setup();
        assert_eq!(s.folder_of(&copy).as_deref(), copy.parent());
        for other in [t.path().join("shot.png"), s.scratch.join("open/shot.png"), s.scratch.join("work/a/b.png")] {
            assert_eq!(s.folder_of(&other), None);
            s.note(&other, false).unwrap();
        }
    }
}
