//! With Maximum Entries on All, History also lists the files in the capture folders that
//! Captare has no entry for.
//!
//! Their paths are in a column of their own (`found_path`), never in `file_path`: what works
//! on the files Captare made, above all archiving, which removes what it packed, doesn't see
//! them, and neither does an older version of Captare.

use super::*;

/// A file met in a capture folder.
#[derive(Debug, Clone, PartialEq)]
pub struct FoundFile {
    pub path: PathBuf,
    pub kind: EntryKind,
    pub size: u64,
    /// Milliseconds since 1970.
    pub modified: i64,
}

/// How a path is remembered that the user took out of the list: not readable as one.
fn mark(path: &Path) -> String {
    let p = path.to_string_lossy();
    let p = if cfg!(windows) { p.replace('/', "\\").to_lowercase() } else { p.into_owned() };
    crate::integrity::hash_bytes(crate::integrity::HashAlgorithm::Sha3_256, p.as_bytes())
}

pub(super) const TABLES: &str = "
    CREATE TABLE IF NOT EXISTS found_dirs (path TEXT PRIMARY KEY, modified INTEGER NOT NULL);
    CREATE TABLE IF NOT EXISTS left_out (mark TEXT PRIMARY KEY) WITHOUT ROWID;
    CREATE TABLE IF NOT EXISTS history_facts (name TEXT PRIMARY KEY, value INTEGER NOT NULL);";

/// A found file the user did nothing with.
pub(super) const ONLY_FOUND: &str = "found_path IS NOT NULL AND favorite = 0 AND tags IS NULL AND url IS NULL AND text IS NULL AND imported IS NULL";
/// Of those, how many go after one capture once there is a limit again: it mustn't wait long.
const GO_AT_ONCE: u32 = 5_000;

impl History {
    /// The folders looked through before, with their dates then: a folder with the same date
    /// has the same files.
    pub fn found_dirs(&self) -> Result<std::collections::HashMap<PathBuf, i64>> {
        let mut stmt = self.conn.prepare("SELECT path, modified FROM found_dirs")?;
        let rows = stmt.query_map([], |r| Ok((PathBuf::from(r.get::<_, String>(0)?), r.get(1)?)))?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    pub fn set_found_dir(&self, dir: &Path, modified: i64) -> Result<()> {
        self.conn.execute("INSERT OR REPLACE INTO found_dirs (path, modified) VALUES (?1, ?2)", params![dir.to_string_lossy(), modified])?;
        Ok(())
    }

    /// List the files that have no entry yet. Not those the user took out of the list, nor
    /// (after Clear History) older ones. Returns how many were added.
    pub fn add_found(&self, files: &[FoundFile]) -> Result<usize> {
        self.add_files(files, false)
    }

    /// List files of a folder the user chose: all that have no entry yet, also ones taken
    /// out of the list before. They stay like Captare's own, whatever Maximum Entries is
    /// set to, but as with found files nothing ever moves or archives them.
    pub fn import(&self, files: &[FoundFile]) -> Result<usize> {
        self.add_files(files, true)
    }

    fn add_files(&self, files: &[FoundFile], import: bool) -> Result<usize> {
        let tx = self.conn.unchecked_transaction()?;
        let cleared: i64 = tx.query_row("SELECT value FROM history_facts WHERE name='cleared'", [], |r| r.get(0)).optional()?.unwrap_or(i64::MIN);
        let cleared = if import { i64::MIN } else { cleared };
        let mut n = 0;
        {
            let paths = text_index::PATHS;
            let mut known = tx.prepare_cached(&format!(
                "SELECT EXISTS (SELECT 1 FROM history WHERE file_path=?1 COLLATE {paths}) OR EXISTS (SELECT 1 FROM history WHERE found_path=?1 COLLATE {paths})
                     OR (NOT ?3 AND EXISTS (SELECT 1 FROM left_out WHERE mark=?2)) OR EXISTS (SELECT 1 FROM archive_files WHERE archive=?1 COLLATE {paths})"
            ))?;
            let mut add = tx.prepare_cached("INSERT INTO history (kind, created, found_path, file_name, size, imported) VALUES (?1, ?2, ?3, ?4, ?5, ?6)")?;
            // Found before: from now on it is there because the user wants it.
            let mut keep = tx.prepare_cached(&format!("UPDATE history SET imported=1 WHERE found_path=?1 COLLATE {paths}"))?;
            for f in files.iter().filter(|f| f.modified > cleared) {
                let path = f.path.to_string_lossy();
                let Some(name) = f.path.file_name() else { continue };
                if !known.query_row(params![path, mark(&f.path), import], |r| r.get::<_, bool>(0))? {
                    add.execute(params![f.kind.as_str(), f.modified, path, name.to_string_lossy(), f.size as i64, import.then_some(1)])?;
                    n += 1;
                } else if import {
                    keep.execute(params![path])?;
                }
            }
        }
        tx.commit()?;
        Ok(n)
    }

    /// All was chosen again: look through every folder again, for every file.
    pub fn find_everything(&self) -> Result<()> {
        self.conn.execute_batch("BEGIN; DELETE FROM found_dirs; DELETE FROM left_out; DELETE FROM history_facts WHERE name='cleared'; COMMIT;")?;
        Ok(())
    }

    /// The user takes a file out of the list: it isn't found again (one that is gone can't be).
    /// This can be called inside a caller's transaction.
    pub(super) fn leave_out_on(conn: &rusqlite::Connection, path: &Path) -> Result<()> {
        if path.exists() {
            conn.execute("INSERT OR IGNORE INTO left_out (mark) VALUES (?1)", params![mark(path)])?;
        }
        Ok(())
    }

    /// The history was cleared: only files newer than now are found.
    pub(super) fn found_cleared(&self) -> Result<()> {
        self.conn.execute("DELETE FROM left_out", [])?;
        self.conn.execute("INSERT OR REPLACE INTO history_facts (name, value) VALUES ('cleared', ?1)", params![Local::now().timestamp_millis()])?;
        Ok(())
    }

    /// There is a limit (again): the files only found leave the list, a few thousand at a
    /// time. Returns the ids removed and how many such files are left.
    pub(super) fn trim_found(&self) -> Result<(Vec<i64>, i64)> {
        let mut stmt = self.conn.prepare(&format!("DELETE FROM history WHERE id IN (SELECT id FROM history WHERE {ONLY_FOUND} LIMIT ?1) RETURNING id"))?;
        let ids = stmt.query_map(params![GO_AT_ONCE], |r| r.get(0))?.collect::<rusqlite::Result<Vec<i64>>>()?;
        if ids.is_empty() {
            return Ok((ids, 0));
        }
        // With All again, they are looked for again.
        self.conn.execute("DELETE FROM found_dirs", [])?;
        let left = self.conn.query_row(&format!("SELECT COUNT(*) FROM history WHERE {ONLY_FOUND}"), [], |r| r.get(0))?;
        Ok((ids, left))
    }

    /// Captare made an entry for a file it had only found: that one goes, unless the user
    /// marked it or it has a link.
    pub(super) fn found_no_more(&self, path: &Path) -> Result<()> {
        self.conn.execute(
            &format!("DELETE FROM history WHERE found_path=?1 COLLATE {} AND {ONLY_FOUND}", text_index::PATHS),
            params![path.to_string_lossy()],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_limit_removes_found_files_before_captares_own_entries() {
        let h = History::open_in_memory().unwrap();
        let mut own = HistoryEntry::new(EntryKind::Image, "own.png");
        own.created = DateTime::from_timestamp_millis(5).unwrap().into();
        own.url = Some("https://h.example/own".into());
        let own = h.add(&own).unwrap();
        let files: Vec<_> = (0..GO_AT_ONCE as i64 + 10).map(|i| FoundFile { path: format!("/shots/{i}.png").into(), kind: EntryKind::Image, size: 1, modified: 1000 + i }).collect();
        h.add_found(&files).unwrap();
        h.set_found_dir(Path::new("/shots"), 1).unwrap();
        let marked = h.ids_for_file(&files[3].path).unwrap()[0];
        h.set_favorite(marked, true).unwrap();
        assert!(h.trim(0).unwrap().is_empty());
        // The own entry is the oldest by far, and stays.
        assert_eq!(h.trim(2).unwrap().len(), GO_AT_ONCE as usize);
        assert_eq!(h.trim(2).unwrap().len(), 9);
        assert!(h.trim(2).unwrap().is_empty() && h.found_dirs().unwrap().is_empty());
        assert_eq!(h.ids(&HistoryQuery::default()).unwrap(), [marked, own]);
    }

    #[test]
    fn found_files_are_listed_once_and_never_archived() {
        let dir = tempfile::tempdir().unwrap();
        let file = |n: &str, modified: i64| {
            let path = dir.path().join(n);
            std::fs::write(&path, b"x").unwrap();
            FoundFile { path, kind: EntryKind::Image, size: 1, modified }
        };
        let h = History::open_in_memory().unwrap();
        let mut own = HistoryEntry::new(EntryKind::Image, "own.png");
        own.file_path = Some(dir.path().join("own.png"));
        h.add(&own).unwrap();
        let files = [file("own.png", 5), file("other.png", 6), file("third.png", 7)];
        assert_eq!(h.add_found(&files).unwrap(), 2);
        assert_eq!(h.add_found(&files).unwrap(), 0);
        // Shown with its path, but not among the files archiving works on.
        let ids = h.ids_for_file(&files[1].path).unwrap();
        let e = h.get(ids[0]).unwrap().unwrap();
        assert_eq!((e.file_path.as_deref(), e.created.timestamp_millis(), e.size), (Some(files[1].path.as_path()), 6, Some(1)));
        assert_eq!(h.file_paths().unwrap(), vec![files[0].path.clone()]);
        // Renamed: still a found one.
        let renamed = file("renamed.png", 6);
        h.set_file_path(e.id, &renamed.path).unwrap();
        assert_eq!(h.get(e.id).unwrap().unwrap().file_path, Some(renamed.path.clone()));
        assert_eq!(h.file_paths().unwrap().len(), 1);
        // Taken out of the list: not found again, until All is chosen again.
        h.delete(e.id).unwrap();
        assert_eq!(h.add_found(std::slice::from_ref(&renamed)).unwrap(), 0);
        h.find_everything().unwrap();
        assert_eq!(h.add_found(std::slice::from_ref(&renamed)).unwrap(), 1);
        // Captare's own entry for it takes its place.
        let mut own = HistoryEntry::new(EntryKind::Image, "renamed.png");
        own.file_path = Some(renamed.path.clone());
        let id = h.add(&own).unwrap();
        assert_eq!(h.ids_for_file(&renamed.path).unwrap(), [id]);
        // Cleared: only newer files come back.
        h.clear().unwrap();
        assert_eq!(h.add_found(&files).unwrap(), 0);
        assert_eq!(h.add_found(&[file("new.png", Local::now().timestamp_millis() + 5000)]).unwrap(), 1);
        assert!(files.iter().all(|f| f.path.exists()));
        h.set_found_dir(dir.path(), 9).unwrap();
        assert_eq!(h.found_dirs().unwrap().get(dir.path()), Some(&9));
    }

    #[test]
    fn imported_files_stay_and_are_never_archived() {
        let dir = tempfile::tempdir().unwrap();
        let file = |n: &str| {
            let path = dir.path().join(n);
            std::fs::write(&path, b"x").unwrap();
            FoundFile { path, kind: EntryKind::Image, size: 1, modified: 5 }
        };
        let h = History::open_in_memory().unwrap();
        let files = [file("a.png"), file("b.png"), file("c.png")];
        h.add_found(&files[..1]).unwrap();
        let gone = h.add_found(&files[1..2]).unwrap();
        assert_eq!(gone, 1);
        h.delete(h.ids_for_file(&files[1].path).unwrap()[0]).unwrap();
        assert_eq!(h.import(&files).unwrap(), 2);
        assert_eq!(h.import(&files).unwrap(), 0);
        // A limit removes files only found, not these, the one found before included.
        assert!(h.trim(10).unwrap().is_empty() && h.count().unwrap() == 3);
        assert!(h.file_paths().unwrap().is_empty());
        assert_eq!(h.trim(1).unwrap().len(), 2);
    }
}
