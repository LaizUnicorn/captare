//! Capture/upload history backed by SQLite.

use std::path::{Path, PathBuf};

use chrono::{DateTime, Datelike as _, Local, NaiveDate, TimeZone, Timelike as _};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

use crate::search::Search;
use crate::{fsutil, Result};

mod found;
mod text_index;

pub use found::FoundFile;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntryKind {
    Image,
    Video,
    Text,
    File,
    Url,
}

impl EntryKind {
    pub fn as_str(self) -> &'static str {
        match self {
            EntryKind::Image => "image",
            EntryKind::Video => "video",
            EntryKind::Text => "text",
            EntryKind::File => "file",
            EntryKind::Url => "url",
        }
    }
    pub fn parse(s: &str) -> EntryKind {
        match s {
            "image" => EntryKind::Image,
            "video" => EntryKind::Video,
            "text" => EntryKind::Text,
            "url" => EntryKind::Url,
            _ => EntryKind::File,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HistoryEntry {
    pub id: i64,
    pub kind: EntryKind,
    pub created: DateTime<Local>,
    pub file_path: Option<PathBuf>,
    pub file_name: String,
    pub url: Option<String>,
    pub thumbnail_url: Option<String>,
    pub deletion_url: Option<String>,
    pub short_url: Option<String>,
    pub host: Option<String>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub size: Option<u64>,
    pub tags: Option<String>,
    #[serde(default)]
    pub favorite: bool,
    /// Name on the destination, kept for uploads without a link (see `UploadResult`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_name: Option<String>,
    /// The text of a text entry, or the text recognized in a capture (at most
    /// [`TEXT_LIMIT`] bytes): kept on this computer only, so a search finds it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// The uploader that made the upload (its id; `host` is its name for display).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uploader: Option<String>,
    /// What the uploader needs to delete or manage the upload later (JSON: ids and the
    /// upload's own tokens, never account credentials).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handle: Option<String>,
    /// The program whose window was captured (its short name, as `%pn` in file names) and
    /// the window's title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub program: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_title: Option<String>,
}

/// The most text an entry keeps (256 KiB): enough for any page of text, small next to a
/// screenshot.
pub const TEXT_LIMIT: usize = 256 * 1024;

/// `text` cut to [`TEXT_LIMIT`] bytes on a character boundary, or None when blank.
pub fn kept_text(text: &str) -> Option<String> {
    if text.trim().is_empty() {
        return None;
    }
    let mut end = text.len().min(TEXT_LIMIT);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    Some(text[..end].to_string())
}

/// The name a text entry is listed under: its first line that isn't blank, at most 80
/// characters (with "…" when cut), or "Text".
pub fn text_title(text: &str) -> String {
    let Some(line) = text.lines().map(str::trim).find(|l| !l.is_empty()) else { return "Text".into() };
    let mut t: String = line.chars().take(80).collect();
    if line.chars().count() > 80 {
        t.push('…');
    }
    t
}

impl HistoryEntry {
    pub fn new(kind: EntryKind, file_name: impl Into<String>) -> Self {
        Self {
            id: 0,
            kind,
            created: Local::now(),
            file_path: None,
            file_name: file_name.into(),
            url: None,
            thumbnail_url: None,
            deletion_url: None,
            short_url: None,
            host: None,
            width: None,
            height: None,
            size: None,
            tags: None,
            favorite: false,
            remote_name: None,
            text: None,
            uploader: None,
            handle: None,
            program: None,
            window_title: None,
        }
    }

    /// Note the captured window, as the names for file names have it.
    pub fn of_window(&mut self, names: &crate::naming::NameContext) {
        let tidy = |s: String| Some(s.chars().filter(|c| !c.is_control()).take(300).collect::<String>().trim().to_string()).filter(|s| !s.is_empty());
        self.program = names.process_name.as_deref().map(crate::naming::program_name).and_then(tidy);
        self.window_title = names.window_title.clone().and_then(tidy).filter(|_| self.program.is_some());
    }

    /// A text entry for `text`: named after its first line, the text kept for searching.
    pub fn for_text(text: &str) -> Self {
        let mut e = Self::new(EntryKind::Text, text_title(text));
        e.text = kept_text(text);
        e.size = Some(text.len() as u64);
        e
    }

    /// The URL most useful to share: the short URL if any, else the main URL.
    pub fn best_url(&self) -> Option<&str> {
        self.short_url.as_deref().or(self.url.as_deref())
    }
}

pub struct History {
    conn: Connection,
    temporary: bool,
    /// Searches use the text index (see [`text_index`]).
    indexed: std::cell::Cell<bool>,
}

/// An upload, as needed to recognise its file on the destination.
#[derive(Debug, Clone, PartialEq)]
pub struct Uploaded {
    pub id: i64,
    pub created: DateTime<Local>,
    pub url: Option<String>,
    pub host: Option<String>,
    pub remote_name: Option<String>,
    pub size: Option<u64>,
}

#[derive(Debug, Clone, Default)]
pub struct HistoryQuery {
    /// What was typed: see [`crate::search`].
    pub search: Option<String>,
    pub kind: Option<EntryKind>,
    pub host: Option<String>,
    /// Only captures of this program.
    pub program: Option<String>,
    pub favorites_only: bool,
    /// Only entries created at or after this time.
    pub since: Option<DateTime<Local>>,
    /// Only entries created before this time.
    pub until: Option<DateTime<Local>>,
    pub limit: u32,
    pub offset: u32,
    pub sort: HistorySort,
}

/// Order of [`History::query`] results.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum HistorySort {
    #[default]
    Newest,
    Oldest,
    /// File name, A to Z (case-insensitive).
    Name,
    /// Largest first; entries without a size last.
    Size,
}

impl HistorySort {
    fn order_by(self) -> &'static str {
        match self {
            HistorySort::Newest => "created DESC, id DESC",
            HistorySort::Oldest => "created ASC, id ASC",
            HistorySort::Name => "file_name COLLATE NOCASE ASC, created DESC",
            HistorySort::Size => "size IS NULL, size DESC, created DESC",
        }
    }
}

/// Aggregate numbers for the History statistics view.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct HistoryStats {
    pub total: u64,
    pub total_size: u64,
    pub by_kind: Vec<(EntryKind, u64)>,
    pub by_host: Vec<(String, u64)>,
    /// Entries per local calendar day, oldest first (only days with entries).
    pub by_day: Vec<(NaiveDate, u64)>,
    /// Entries per file extension (lower case, without the dot), most first.
    pub by_extension: Vec<(String, u64)>,
    /// Captures per program, most first.
    pub by_program: Vec<(String, u64)>,
    /// Entries per hour of the day, and per day of the week (from Monday).
    pub by_hour: [u64; 24],
    pub by_weekday: [u64; 7],
}

impl HistoryStats {
    /// Days in a row with entries: up to `today` (or yesterday, while today has none yet),
    /// and the most there ever were.
    pub fn streaks(&self, today: NaiveDate) -> (u32, u32) {
        let (mut run, mut longest, mut last) = (0, 0, None::<NaiveDate>);
        for (d, _) in &self.by_day {
            run = if last.and_then(|l| l.succ_opt()) == Some(*d) { run + 1 } else { 1 };
            longest = longest.max(run);
            last = Some(*d);
        }
        let goes_on = last.is_some_and(|l| l == today || l.succ_opt() == Some(today));
        (if goes_on { run } else { 0 }, longest)
    }
}

impl History {
    pub fn open_default() -> Result<History> {
        Self::open(&crate::paths::history_db())
    }

    pub fn open(path: &Path) -> Result<History> {
        if let Some(dir) = path.parent() {
            fsutil::ensure_private_dir(dir)?;
        }
        let start = std::time::Instant::now();
        let new = !path.exists();
        let conn = Connection::open(path)?;
        let h = Self::init(conn, Some(path))?;
        if log::log_enabled!(log::Level::Debug) {
            let count = h.count().map(|n| n.to_string()).unwrap_or_else(|e| format!("unknown ({e})"));
            let size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
            log::debug!("{} {}: {count} entries, {size} bytes ({} ms)", path.display(), if new { "created" } else { "opened" }, start.elapsed().as_millis());
        }
        Ok(h)
    }

    pub fn open_in_memory() -> Result<History> {
        Ok(History { temporary: true, ..Self::init(Connection::open_in_memory()?, None)? })
    }

    /// Kept in memory only (the database couldn't be opened): nothing recorded here
    /// outlives the app.
    pub fn is_temporary(&self) -> bool {
        self.temporary
    }

    fn init(conn: Connection, path: Option<&Path>) -> Result<History> {
        // The app and the command line may write at the same time.
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA synchronous=NORMAL;
             PRAGMA secure_delete=ON;
             CREATE TABLE IF NOT EXISTS history (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                kind TEXT NOT NULL,
                created INTEGER NOT NULL,
                file_path TEXT,
                file_name TEXT NOT NULL,
                url TEXT,
                thumbnail_url TEXT,
                deletion_url TEXT,
                short_url TEXT,
                host TEXT,
                width INTEGER,
                height INTEGER,
                size INTEGER,
                tags TEXT
             );
             CREATE TABLE IF NOT EXISTS archive_files (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                archive TEXT NOT NULL,
                member TEXT NOT NULL,
                kind TEXT NOT NULL,
                size INTEGER NOT NULL,
                modified INTEGER NOT NULL,
                history_id INTEGER,
                dest TEXT,
                remote TEXT,
                remote_size INTEGER
             );
             CREATE INDEX IF NOT EXISTS archive_files_archive ON archive_files(archive);
             CREATE INDEX IF NOT EXISTS archive_files_history ON archive_files(history_id);
             CREATE TABLE IF NOT EXISTS backup_files (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                source TEXT NOT NULL,
                member TEXT NOT NULL,
                kind TEXT NOT NULL,
                size INTEGER NOT NULL,
                modified INTEGER NOT NULL,
                history_id INTEGER,
                dest TEXT,
                remote TEXT,
                remote_size INTEGER,
                mirror INTEGER NOT NULL DEFAULT 0
             );
             CREATE INDEX IF NOT EXISTS backup_files_source ON backup_files(source);
             CREATE INDEX IF NOT EXISTS backup_files_history ON backup_files(history_id);
             CREATE TABLE IF NOT EXISTS file_hashes (
                path TEXT PRIMARY KEY,
                hash TEXT NOT NULL,
                size INTEGER NOT NULL,
                modified INTEGER NOT NULL,
                verified INTEGER NOT NULL,
                corrupt INTEGER NOT NULL DEFAULT 0
             );
             CREATE INDEX IF NOT EXISTS file_hashes_verified ON file_hashes(verified);",
        )?;
        // Migrations for databases created by older versions.
        let has_favorite = {
            let mut stmt = conn.prepare("PRAGMA table_info(history)")?;
            let cols = stmt.query_map([], |r| r.get::<_, String>(1))?;
            let mut found = false;
            for c in cols {
                if c? == "favorite" {
                    found = true;
                }
            }
            found
        };
        if !has_favorite {
            conn.execute_batch("ALTER TABLE history ADD COLUMN favorite INTEGER NOT NULL DEFAULT 0;")?;
            log::debug!("history database: added the favorites");
        }
        let archive_cols: Vec<String> = {
            let mut stmt = conn.prepare("PRAGMA table_info(archive_files)")?;
            let cols = stmt.query_map([], |r| r.get::<_, String>(1))?;
            cols.collect::<std::result::Result<_, _>>()?
        };
        let history_cols: Vec<String> = {
            let mut stmt = conn.prepare("PRAGMA table_info(history)")?;
            let cols = stmt.query_map([], |r| r.get::<_, String>(1))?;
            cols.collect::<std::result::Result<_, _>>()?
        };
        if !history_cols.iter().any(|c| c == "remote_name") {
            conn.execute_batch("ALTER TABLE history ADD COLUMN remote_name TEXT;")?;
            log::debug!("history database: added the names on destinations");
        }
        if !history_cols.iter().any(|c| c == "text") {
            conn.execute_batch("ALTER TABLE history ADD COLUMN text TEXT;")?;
            log::debug!("history database: added the text of text entries");
        }
        if !history_cols.iter().any(|c| c == "handle") {
            conn.execute_batch("ALTER TABLE history ADD COLUMN uploader TEXT; ALTER TABLE history ADD COLUMN handle TEXT;")?;
            log::debug!("history database: added what managing uploads needs");
        }
        if !history_cols.iter().any(|c| c == "found_path") {
            conn.execute_batch("ALTER TABLE history ADD COLUMN found_path TEXT;")?;
            log::debug!("history database: added the files found in the capture folders");
        }
        if !history_cols.iter().any(|c| c == "imported") {
            conn.execute_batch("BEGIN; ALTER TABLE history ADD COLUMN program TEXT; ALTER TABLE history ADD COLUMN window_title TEXT; ALTER TABLE history ADD COLUMN imported INTEGER; COMMIT;")?;
            log::debug!("history database: added the captured windows");
        }
        // Holds both, so a search in them reads nothing else.
        conn.execute_batch("CREATE INDEX IF NOT EXISTS history_window ON history(program, window_title) WHERE program IS NOT NULL;")?;
        conn.execute_batch(found::TABLES)?;
        if !archive_cols.iter().any(|c| c == "dest") {
            conn.execute_batch("ALTER TABLE archive_files ADD COLUMN dest TEXT; ALTER TABLE archive_files ADD COLUMN remote TEXT;")?;
            log::debug!("history database: added archives on destinations");
        }
        if !archive_cols.iter().any(|c| c == "remote_size") {
            conn.execute_batch("ALTER TABLE archive_files ADD COLUMN remote_size INTEGER;")?;
            log::debug!("history database: added the sizes of archives on destinations");
        }
        let indexed = text_index::ensure(&conn, path)?;
        Ok(History { conn, temporary: false, indexed: indexed.into() })
    }

    pub fn add(&self, e: &HistoryEntry) -> Result<i64> {
        if let Some(p) = &e.file_path {
            self.found_no_more(p)?;
        }
        match self.insert(e) {
            // A damaged text index must not keep a capture out of the list.
            Err(rusqlite::Error::SqliteFailure(f, _)) if f.extended_code == rusqlite::ffi::SQLITE_CORRUPT_VTAB && self.indexed.get() => {
                log::error!("history database: its text index is damaged; searching without it until Captare starts again");
                text_index::remove(&self.conn)?;
                self.indexed.set(false);
                Ok(self.insert(e)?)
            }
            id => Ok(id?),
        }
    }

    fn insert(&self, e: &HistoryEntry) -> rusqlite::Result<i64> {
        self.conn.execute(
            "INSERT INTO history (kind, created, file_path, file_name, url, thumbnail_url,
                deletion_url, short_url, host, width, height, size, tags, favorite, remote_name, text, uploader, handle, program, window_title)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20)",
            params![
                e.kind.as_str(),
                e.created.timestamp_millis(),
                e.file_path.as_ref().map(|p| p.to_string_lossy().into_owned()),
                e.file_name,
                e.url,
                e.thumbnail_url,
                e.deletion_url,
                e.short_url,
                e.host,
                e.width,
                e.height,
                e.size.map(|s| s as i64),
                e.tags,
                e.favorite,
                e.remote_name,
                e.text,
                e.uploader,
                e.handle,
                e.program,
                e.window_title,
            ],
        )?;
        let id = self.conn.last_insert_rowid();
        log::debug!("entry {id} added: {} {}, {}", e.kind.as_str(), e.file_name, if e.url.is_some() { "with a link" } else { "no link" });
        Ok(id)
    }

    /// Update URL fields of an entry after an upload completes. The file's path is left as
    /// it is: the entry may have been renamed while the upload ran.
    pub fn update_urls(&self, e: &HistoryEntry) -> Result<()> {
        let n = self.conn.execute(
            "UPDATE history SET url=?2, thumbnail_url=?3, deletion_url=?4, short_url=?5, host=?6,
                remote_name=?7, uploader=?8, handle=?9 WHERE id=?1",
            params![e.id, e.url, e.thumbnail_url, e.deletion_url, e.short_url, e.host, e.remote_name, e.uploader, e.handle],
        )?;
        if n == 0 {
            log::warn!("entry {} is gone; its upload couldn't be recorded", e.id);
        } else {
            log::debug!("entry {} updated after its upload to {}", e.id, e.host.as_deref().unwrap_or("an unnamed destination"));
        }
        Ok(())
    }

    /// What the user changed about an entry by hand: its type, destination and links.
    pub fn set_links(&self, e: &HistoryEntry) -> Result<()> {
        self.conn.execute(
            "UPDATE history SET kind=?2, host=?3, url=?4, short_url=?5, thumbnail_url=?6, deletion_url=?7 WHERE id=?1",
            params![e.id, e.kind.as_str(), e.host, e.url, e.short_url, e.thumbnail_url, e.deletion_url],
        )?;
        Ok(())
    }

    /// Change an entry's links and handle after its upload was managed: all of them gone
    /// once it was deleted from its host, the public link gone once sharing was stopped.
    pub fn set_remote(&self, e: &HistoryEntry) -> Result<()> {
        self.conn.execute(
            "UPDATE history SET url=?2, thumbnail_url=?3, deletion_url=?4, short_url=?5, handle=?6 WHERE id=?1",
            params![e.id, e.url, e.thumbnail_url, e.deletion_url, e.short_url, e.handle],
        )?;
        log::debug!("entry {} changed after its upload was managed", e.id);
        Ok(())
    }

    /// Keep the text recognized in an entry's capture (OCR), for searching.
    pub fn set_text(&self, id: i64, text: &str) -> Result<()> {
        self.conn.execute("UPDATE history SET text=?2 WHERE id=?1", params![id, kept_text(text)])?;
        Ok(())
    }

    pub fn set_favorite(&self, id: i64, favorite: bool) -> Result<()> {
        self.conn.execute("UPDATE history SET favorite=?2 WHERE id=?1", params![id, favorite])?;
        Ok(())
    }

    pub fn set_tags(&self, id: i64, tags: Option<String>) -> Result<()> {
        let tags = tags.map(|t| t.trim().to_string()).filter(|t| !t.is_empty());
        self.conn.execute("UPDATE history SET tags=?2 WHERE id=?1", params![id, tags])?;
        Ok(())
    }

    /// The entry's local file was renamed or moved to `path`.
    pub fn set_file_path(&self, id: i64, path: &Path) -> Result<()> {
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        // Its hash goes with it (unless the new place has its own: a new file saved there).
        self.conn.execute(
            "UPDATE OR IGNORE file_hashes SET path=?2 WHERE path=(SELECT file_path FROM history WHERE id=?1)",
            params![id, path.to_string_lossy().into_owned()],
        )?;
        self.conn.execute("UPDATE history SET file_path=iif(found_path IS NULL, ?2, NULL), found_path=iif(found_path IS NULL, NULL, ?2), file_name=?3 WHERE id=?1", params![id, path.to_string_lossy().into_owned(), name])?;
        log::debug!("entry {id}: its file is now {}", path.display());
        Ok(())
    }

    /// Forget an entry's local file (it was deleted, e.g. after uploading).
    pub fn clear_file_path(&self, id: i64) -> Result<()> {
        self.conn.execute("UPDATE history SET file_path=NULL, found_path=NULL WHERE id=?1", params![id])?;
        log::debug!("entry {id}: its file is gone");
        Ok(())
    }

    /// Record the hash of a file Captare wrote (replacing an older one).
    pub fn record_hash(&self, path: &Path, r: &crate::integrity::Record) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO file_hashes (path, hash, size, modified, verified, corrupt) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![path.to_string_lossy().into_owned(), r.hash, r.size as i64, r.modified, r.verified, r.corrupt],
        )?;
        Ok(())
    }

    /// The recorded hash of the file at `path`.
    pub fn hash_record(&self, path: &Path) -> Result<Option<crate::integrity::Record>> {
        Ok(self
            .conn
            .query_row(
                "SELECT hash, size, modified, verified, corrupt FROM file_hashes WHERE path=?1",
                params![path.to_string_lossy().into_owned()],
                |r| Ok(crate::integrity::Record { hash: r.get(0)?, size: r.get::<_, i64>(1)? as u64, modified: r.get(2)?, verified: r.get(3)?, corrupt: r.get(4)? }),
            )
            .optional()?)
    }

    /// Up to `limit` recorded files last checked in full before `before` (seconds since
    /// 1970), the longest unchecked first.
    pub fn hashes_due(&self, before: i64, limit: usize) -> Result<Vec<(std::path::PathBuf, crate::integrity::Record)>> {
        let mut stmt = self.conn.prepare("SELECT path, hash, size, modified, verified, corrupt FROM file_hashes WHERE verified < ?1 ORDER BY verified LIMIT ?2")?;
        let rows = stmt.query_map(params![before, limit as i64], |r| {
            Ok((
                std::path::PathBuf::from(r.get::<_, String>(0)?),
                crate::integrity::Record { hash: r.get(1)?, size: r.get::<_, i64>(2)? as u64, modified: r.get(3)?, verified: r.get(4)?, corrupt: r.get(5)? },
            ))
        })?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    /// When the soonest full check falls due: the oldest check time (seconds since 1970).
    pub fn oldest_hash_check(&self) -> Result<Option<i64>> {
        Ok(self.conn.query_row("SELECT MIN(verified) FROM file_hashes", [], |r| r.get(0))?)
    }

    /// A check of the file at `path` against the record `old` ended with `new`. Kept only while
    /// `old` is still the record: a file written again or accepted during the check has a newer
    /// one, which the check says nothing about. Returns whether it was kept.
    pub fn update_hash(&self, path: &Path, old: &crate::integrity::Record, new: &crate::integrity::Record) -> Result<bool> {
        let n = self.conn.execute(
            "UPDATE file_hashes SET hash=?2, size=?3, modified=?4, verified=?5, corrupt=?6 WHERE path=?1 AND hash=?7 AND size=?8 AND modified=?9 AND verified=?10 AND corrupt=?11",
            params![
                path.to_string_lossy().into_owned(),
                new.hash,
                new.size as i64,
                new.modified,
                new.verified,
                new.corrupt,
                old.hash,
                old.size as i64,
                old.modified,
                old.verified,
                old.corrupt
            ],
        )?;
        Ok(n > 0)
    }

    /// Forget the hashes of files that are gone and no entry names (an archive or backup
    /// removed, an entry deleted): an entry's missing file keeps its hash, so it can be
    /// checked when it comes back. Returns how many were forgotten.
    pub fn forget_hash_if_unlisted(&self, path: &Path) -> Result<bool> {
        let p = path.to_string_lossy().into_owned();
        Ok(self.conn.execute("DELETE FROM file_hashes WHERE path=?1 AND NOT EXISTS (SELECT 1 FROM history WHERE file_path=?1)", params![p])? > 0)
    }

    /// Ask for a full check of every recorded file at the next run.
    pub fn recheck_all_hashes(&self) -> Result<usize> {
        Ok(self.conn.execute("UPDATE file_hashes SET verified=0", [])?)
    }

    pub fn delete(&self, id: i64) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        let file: Option<String> = tx.query_row("SELECT COALESCE(file_path, found_path) FROM history WHERE id=?1", params![id], |r| r.get(0)).optional()?.flatten();
        if let Some(f) = file {
            Self::leave_out_on(&tx, Path::new(&f))?;
        }
        tx.execute("DELETE FROM file_hashes WHERE path=(SELECT file_path FROM history WHERE id=?1)", params![id])?;
        tx.execute("DELETE FROM history WHERE id=?1", params![id])?;
        tx.execute("UPDATE archive_files SET history_id=NULL WHERE history_id=?1", params![id])?;
        tx.execute("UPDATE backup_files SET history_id=NULL WHERE history_id=?1", params![id])?;
        tx.commit()?;
        log::debug!("entry {id} deleted");
        Ok(())
    }

    /// Delete every entry. With `secure_delete` the old rows are overwritten, and the WAL
    /// is checkpointed and truncated so cleared URLs do not linger on disk. The caller
    /// removes the thumbnails.
    pub fn clear(&self) -> Result<()> {
        self.conn.execute("DELETE FROM file_hashes WHERE path IN (SELECT file_path FROM history)", [])?;
        let n = text_index::clear(&self.conn, self.indexed.get())?;
        self.found_cleared()?;
        self.conn.execute("UPDATE archive_files SET history_id=NULL", [])?;
        self.conn.execute("UPDATE backup_files SET history_id=NULL", [])?;
        if let Err(e) = self.conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);") {
            log::warn!("history cleared, but its write-ahead file couldn't be emptied: {e}");
        }
        log::info!("history cleared: {n} entries");
        Ok(())
    }

    /// Keep the favorites and the newest `max` other entries; returns the ids removed (so
    /// their thumbnails can be deleted too). `max` 0 means no limit: as elsewhere in the
    /// settings (a hand-edited `max_entries = 0` removed every entry, even the new one).
    pub fn trim(&self, max: u32) -> Result<Vec<i64>> {
        if max == 0 {
            return Ok(Vec::new());
        }
        // Files that were only found (Maximum Entries was on All before) go first: they never
        // push out an entry of Captare's own.
        let (mut ids, found) = self.trim_found()?;
        // How many too many, then those from the oldest on: this runs after every capture, and
        // most times there is nothing or one to remove.
        let favorites: i64 = self.conn.query_row("SELECT COUNT(*) FROM history WHERE favorite = 1", [], |r| r.get(0))?;
        let extra = self.count()? as i64 - found - favorites - i64::from(max);
        if extra > 0 {
            let mut stmt = self.conn.prepare(&format!("DELETE FROM history WHERE id IN (SELECT id FROM history WHERE favorite = 0 AND NOT ({}) ORDER BY created, id LIMIT ?1) RETURNING id, file_path", found::ONLY_FOUND))?;
            let mut files = Vec::new();
            for row in stmt.query_map(params![extra], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, Option<String>>(1)?)))? {
                let (id, path) = row?;
                ids.push(id);
                if let Some(p) = path {
                    files.push(p);
                }
            }
            if !files.is_empty() {
                let mut del_hash = self.conn.prepare("DELETE FROM file_hashes WHERE path=?1")?;
                files.iter().try_for_each(|p| del_hash.execute(params![p]).map(drop))?;
            }
        }
        if !ids.is_empty() {
            log::debug!("removed {} entries beyond the newest {max}", ids.len());
            let mut stmt = self.conn.prepare("UPDATE archive_files SET history_id=NULL WHERE history_id=?1")?;
            ids.iter().try_for_each(|id| stmt.execute(params![id]).map(drop))?;
            let mut stmt = self.conn.prepare("UPDATE backup_files SET history_id=NULL WHERE history_id=?1")?;
            ids.iter().try_for_each(|id| stmt.execute(params![id]).map(drop))?;
        }
        Ok(ids)
    }

    pub fn get(&self, id: i64) -> Result<Option<HistoryEntry>> {
        Ok(self
            .conn
            .query_row(&format!("SELECT {COLS} FROM history WHERE id=?1"), params![id], row_to_entry)
            .optional()?)
    }

    pub fn query(&self, q: &HistoryQuery) -> Result<Vec<HistoryEntry>> {
        let start = std::time::Instant::now();
        let limit = if q.limit == 0 { 500 } else { q.limit };
        let (which, mut args) = self.which(q, limit <= 1000)?;
        let mut stmt = self.conn.prepare(&format!("SELECT {COLS} FROM history {which} LIMIT ? OFFSET ?"))?;
        args.push(i64::from(limit).into());
        args.push(i64::from(q.offset).into());
        let rows = stmt.query_map(rusqlite::params_from_iter(args), row_to_entry)?;
        let found = rows.collect::<std::result::Result<Vec<_>, _>>()?;
        let ms = start.elapsed().as_millis();
        log::log!(if ms >= 250 { log::Level::Debug } else { log::Level::Trace }, "{} entries read ({ms} ms)", found.len());
        Ok(found)
    }

    /// The ids of every entry that fits `q`, in its order (its limit and offset aside): a
    /// list of any length in a few bytes for each. [`History::entries`] reads those shown.
    pub fn ids(&self, q: &HistoryQuery) -> Result<Vec<i64>> {
        let start = std::time::Instant::now();
        let (which, args) = self.which(q, false)?;
        let mut stmt = self.conn.prepare(&format!("SELECT id FROM history {which}"))?;
        let ids = stmt.query_map(rusqlite::params_from_iter(args), |r| r.get(0))?.collect::<std::result::Result<Vec<_>, _>>()?;
        let ms = start.elapsed().as_millis();
        log::log!(if ms >= 250 { log::Level::Debug } else { log::Level::Trace }, "{} entries found ({ms} ms)", ids.len());
        Ok(ids)
    }

    /// The entries with these ids, in their order (one that is gone is left out).
    pub fn entries(&self, ids: &[i64]) -> Result<Vec<HistoryEntry>> {
        let mut stmt = self.conn.prepare_cached(&format!("SELECT {COLS} FROM history WHERE id=?1"))?;
        let mut out = Vec::with_capacity(ids.len());
        for id in ids {
            out.extend(stmt.query_row(params![id], row_to_entry).optional()?);
        }
        Ok(out)
    }

    /// The conditions and order of a query. `page`: only its first entries are wanted.
    fn which(&self, q: &HistoryQuery, page: bool) -> Result<(String, Vec<rusqlite::types::Value>)> {
        let mut sql = "WHERE 1=1".to_string();
        let mut args: Vec<rusqlite::types::Value> = Vec::new();
        let narrowed = match q.search.as_deref() {
            Some(s) if self.indexed.get() => text_index::narrow(&self.conn, s, page).unwrap_or_else(|e| {
                log::warn!("history database: searching without the text index: {e:#}");
                None
            }),
            _ => None,
        };
        let by_id = narrowed.is_some();
        let search = q.search.as_deref().map(Search::new).filter(|s| !s.is_empty());
        // SQLite's LIKE ignores case for ASCII letters only: other text is searched as
        // wildcards are, upper or lower case.
        let typed = search.as_ref().filter(|s| !s.is_plain() || !q.search.as_deref().unwrap_or_default().is_ascii());
        // Parameterized LIKE with escaped wildcards - no SQL injection, no wildcard abuse.
        let plain = q.search.as_deref().map(str::trim).filter(|s| !s.is_empty() && typed.is_none()).map(|s| format!("%{}%", s.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_")));
        if let Some(s) = typed {
            self.add_search(s)?;
        }
        // The program and window title aren't in the text index: their own small one is read.
        let in_window = if typed.is_some() { "fits(program) OR fits(window_title)" } else { "program LIKE ? ESCAPE '\\' OR window_title LIKE ? ESCAPE '\\'" };
        if let Some(terms) = narrowed {
            sql.push_str(&format!(" AND (id IN (SELECT rowid FROM history_text WHERE history_text MATCH ?) OR id IN (SELECT id FROM history WHERE program IS NOT NULL AND ({in_window})))"));
            args.push(terms.into());
            args.extend(plain.iter().flat_map(|p| [p.clone().into(), p.clone().into()]));
        }
        if typed.is_some() {
            sql.push_str(&format!(" AND (fits(file_name) OR fits(url) OR fits(short_url) OR fits(text) OR tags_fit(tags) OR {in_window})"));
        } else if let Some(pat) = plain {
            sql.push_str(&format!(" AND (file_name LIKE ? ESCAPE '\\' OR url LIKE ? ESCAPE '\\' OR short_url LIKE ? ESCAPE '\\' OR text LIKE ? ESCAPE '\\' OR tags LIKE ? ESCAPE '\\' OR {in_window})"));
            args.extend(std::iter::repeat_n(rusqlite::types::Value::from(pat), 7));
        }
        if let Some(k) = q.kind {
            sql.push_str(" AND kind = ?");
            args.push(k.as_str().to_string().into());
        }
        if let Some(h) = &q.host {
            sql.push_str(" AND host = ?");
            args.push(h.clone().into());
        }
        if let Some(p) = &q.program {
            sql.push_str(" AND program = ?");
            args.push(p.clone().into());
        }
        if q.favorites_only {
            sql.push_str(" AND favorite = 1");
        }
        if let Some(t) = q.since {
            sql.push_str(" AND created >= ?");
            args.push(t.timestamp_millis().into());
        }
        if let Some(t) = q.until {
            sql.push_str(" AND created < ?");
            args.push(t.timestamp_millis().into());
        }
        sql.push_str(" ORDER BY ");
        // The plus keeps SQLite from walking the whole list in this order, when the few that
        // fit are known already.
        sql.push_str(if by_id { "+" } else { "" });
        sql.push_str(q.sort.order_by());
        Ok((sql, args))
    }

    /// Give the next statement `fits(name)` and `tags_fit(tags)`, which search for `s`.
    fn add_search(&self, s: &Search) -> Result<()> {
        use rusqlite::functions::{Context, FunctionFlags};
        let flags = FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC | FunctionFlags::SQLITE_DIRECTONLY;
        let for_names = s.clone();
        self.conn.create_scalar_function("fits", 1, flags, move |c: &mut Context<'_>| Ok(c.get::<Option<String>>(0)?.is_some_and(|v| for_names.name(&v))))?;
        let for_tags = s.clone();
        self.conn.create_scalar_function("tags_fit", 1, flags, move |c: &mut Context<'_>| Ok(c.get::<Option<String>>(0)?.is_some_and(|v| for_tags.tags(&v))))?;
        Ok(())
    }

    pub fn count(&self) -> Result<u64> {
        Ok(self.conn.query_row("SELECT COUNT(*) FROM history", [], |r| r.get::<_, i64>(0))? as u64)
    }

    pub fn stats(&self) -> Result<HistoryStats> {
        let mut st = HistoryStats::default();
        let (total, size): (i64, i64) =
            self.conn.query_row("SELECT COUNT(*), COALESCE(SUM(size), 0) FROM history", [], |r| Ok((r.get(0)?, r.get(1)?)))?;
        st.total = total as u64;
        st.total_size = size.max(0) as u64;
        {
            let mut stmt = self.conn.prepare("SELECT kind, COUNT(*) FROM history GROUP BY kind ORDER BY COUNT(*) DESC")?;
            let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
            for r in rows {
                let (k, n) = r?;
                st.by_kind.push((EntryKind::parse(&k), n as u64));
            }
        }
        {
            let mut stmt = self.conn.prepare(
                "SELECT host, COUNT(*) FROM history WHERE host IS NOT NULL AND host <> '' GROUP BY host ORDER BY COUNT(*) DESC",
            )?;
            let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
            for r in rows {
                let (h, n) = r?;
                st.by_host.push((h, n as u64));
            }
        }
        {
            let mut stmt = self.conn.prepare("SELECT program, COUNT(*) FROM history WHERE program IS NOT NULL GROUP BY program ORDER BY COUNT(*) DESC, program")?;
            let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? as u64)))?;
            st.by_program = rows.collect::<std::result::Result<_, _>>()?;
        }
        {
            // Group by local calendar day in Rust (SQLite has no local-time zone knowledge).
            let mut stmt = self.conn.prepare("SELECT created FROM history")?;
            let rows = stmt.query_map([], |r| r.get::<_, i64>(0))?;
            let mut days = std::collections::BTreeMap::<NaiveDate, u64>::new();
            for r in rows {
                if let Some(t) = Local.timestamp_millis_opt(r?).single() {
                    *days.entry(t.date_naive()).or_default() += 1;
                    st.by_hour[t.hour() as usize] += 1;
                    st.by_weekday[t.weekday().num_days_from_monday() as usize] += 1;
                }
            }
            st.by_day = days.into_iter().collect();
        }
        {
            let mut stmt = self.conn.prepare("SELECT file_name FROM history")?;
            let rows = stmt.query_map([], |r| r.get::<_, Option<String>>(0))?;
            let mut exts = std::collections::HashMap::<String, u64>::new();
            for r in rows {
                let ext = r?.as_deref().and_then(|n| Path::new(n).extension()).map(|e| e.to_string_lossy().to_lowercase()).filter(|e| !e.is_empty() && e.len() <= 10);
                if let Some(e) = ext {
                    *exts.entry(e).or_default() += 1;
                }
            }
            let mut v: Vec<_> = exts.into_iter().collect();
            v.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
            st.by_extension = v;
        }
        Ok(st)
    }

    /// Ids of the entries whose local file is `path`.
    pub fn ids_for_file(&self, path: &Path) -> Result<Vec<i64>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT id FROM history WHERE file_path=?1 COLLATE {0} UNION ALL SELECT id FROM history WHERE found_path=?1 COLLATE {0}",
            text_index::PATHS
        ))?;
        let rows = stmt.query_map(params![path.to_string_lossy()], |r| r.get(0))?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    /// The file of every entry that has one, as recorded. Never the files only found in the
    /// capture folders: archiving goes by this.
    pub fn file_paths(&self) -> Result<Vec<PathBuf>> {
        let mut stmt = self.conn.prepare("SELECT DISTINCT file_path FROM history WHERE file_path IS NOT NULL")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        Ok(rows.map(|r| r.map(PathBuf::from)).collect::<std::result::Result<_, _>>()?)
    }

    /// Every upload that has a link or a known name on its destination.
    pub fn uploads(&self) -> Result<Vec<Uploaded>> {
        let mut stmt = self.conn.prepare("SELECT id, created, url, host, remote_name, size FROM history WHERE url IS NOT NULL OR remote_name IS NOT NULL")?;
        let rows = stmt.query_map([], |r| {
            Ok(Uploaded {
                id: r.get(0)?,
                created: Local.timestamp_millis_opt(r.get(1)?).single().unwrap_or_else(Local::now),
                url: r.get(2)?,
                host: r.get(3)?,
                remote_name: r.get(4)?,
                size: r.get::<_, Option<i64>>(5)?.and_then(|s| u64::try_from(s).ok()),
            })
        })?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    /// Record the files that went into an archive, in one transaction.
    pub fn add_archived(&self, files: &[ArchivedFile]) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        {
            let mut stmt = tx.prepare(
                "INSERT INTO archive_files (archive, member, kind, size, modified, history_id, dest, remote, remote_size) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            )?;
            for f in files {
                stmt.execute(params![
                    f.archive.to_string_lossy(),
                    f.member,
                    f.kind.as_str(),
                    f.size as i64,
                    f.modified.timestamp_millis(),
                    f.history_id,
                    f.remote.as_ref().map(|r| r.dest.as_str()),
                    f.remote.as_ref().map(|r| r.path.as_str()),
                    f.remote.as_ref().and_then(|r| r.size).map(|s| s as i64)
                ])?;
            }
        }
        tx.commit()?;
        log::debug!("{} archived files recorded", files.len());
        Ok(())
    }

    /// Where an entry's file went when it was archived.
    pub fn archived_for(&self, history_id: i64) -> Result<Option<ArchivedFile>> {
        Ok(self
            .conn
            .query_row(
                &format!("SELECT {ARCHIVE_COLS} FROM archive_files WHERE history_id=?1 ORDER BY id DESC LIMIT 1"),
                params![history_id],
                row_to_archived,
            )
            .optional()?)
    }

    /// Archived files, newest first; `search` matches the file name or the archive's name
    /// (not the folders it is in, which every archive there would match).
    pub fn archived_files(&self, search: Option<&str>) -> Result<Vec<ArchivedFile>> {
        let mut sql = format!("SELECT {ARCHIVE_COLS} FROM archive_files");
        if let Some(s) = search.map(Search::new).filter(|s| !s.is_empty()) {
            use rusqlite::functions::{Context, FunctionFlags};
            self.add_search(&s)?;
            let flags = FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC | FunctionFlags::SQLITE_DIRECTONLY;
            self.conn.create_scalar_function("archive_fits", 1, flags, move |c: &mut Context<'_>| {
                Ok(c.get::<Option<String>>(0)?.is_some_and(|v| s.name(v.rsplit(['/', '\\']).next().unwrap_or(&v))))
            })?;
            sql.push_str(" WHERE fits(member) OR archive_fits(archive)");
        }
        sql.push_str(" ORDER BY modified DESC, id DESC");
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map([], row_to_archived)?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    /// Write a consistent copy of the whole database to `dest` (which must not exist), while
    /// it stays in use.
    pub fn copy_to(&self, dest: &Path) -> Result<()> {
        self.conn.execute("VACUUM INTO ?1", params![dest.to_string_lossy()])?;
        Ok(())
    }

    /// Every archive the records know, with how many files it holds and their size.
    pub fn archive_summaries(&self) -> Result<Vec<ArchiveSummary>> {
        // A file kept for several History entries has a row for each: count it once.
        let mut stmt = self.conn.prepare(
            "SELECT archive, dest, remote, MAX(remote_size), COUNT(*), COALESCE(SUM(size), 0) FROM              (SELECT DISTINCT archive, member, size, dest, remote, remote_size FROM archive_files) GROUP BY archive, dest, remote ORDER BY archive",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(ArchiveSummary {
                archive: PathBuf::from(r.get::<_, String>(0)?),
                remote: match (r.get::<_, Option<String>>(1)?, r.get::<_, Option<String>>(2)?) {
                    (Some(dest), Some(path)) => Some(RemoteArchive { dest, path, size: r.get::<_, Option<i64>>(3)?.and_then(|s| u64::try_from(s).ok()) }),
                    _ => None,
                },
                files: r.get::<_, i64>(4)?.max(0) as u64,
                bytes: r.get::<_, i64>(5)?.max(0) as u64,
            })
        })?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    /// Forget an archive's files (the archive was deleted or moved away).
    pub fn forget_archive(&self, archive: &Path) -> Result<()> {
        let n = self.conn.execute("DELETE FROM archive_files WHERE archive=?1", params![archive.to_string_lossy()])?;
        log::debug!("forgot the {n} files of archive {}", archive.display());
        Ok(())
    }

    /// History entry ids that have at least one archived copy recorded.
    pub fn all_archived_history_ids(&self) -> Result<std::collections::HashSet<i64>> {
        let mut stmt = self.conn.prepare("SELECT DISTINCT history_id FROM archive_files WHERE history_id IS NOT NULL")?;
        let rows = stmt.query_map([], |r| r.get::<_, i64>(0))?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    /// Archive paths already recorded in `archive_files`.
    pub fn archive_sources(&self) -> Result<std::collections::HashSet<PathBuf>> {
        let mut stmt = self.conn.prepare("SELECT DISTINCT archive FROM archive_files")?;
        let rows = stmt.query_map([], |r| Ok(PathBuf::from(r.get::<_, String>(0)?)))?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    /// Record files kept in a backup (archive or mirror), in one transaction.
    pub fn add_backup_files(&self, files: &[BackupFile]) -> Result<()> {
        if files.is_empty() {
            return Ok(());
        }
        let tx = self.conn.unchecked_transaction()?;
        {
            let mut exists = tx.prepare_cached(
                "SELECT EXISTS (SELECT 1 FROM backup_files WHERE source=?1 AND member=?2 AND history_id IS ?3)",
            )?;
            let mut stmt = tx.prepare_cached(
                "INSERT INTO backup_files (source, member, kind, size, modified, history_id, dest, remote, remote_size, mirror)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            )?;
            for f in files {
                let src = f.source.to_string_lossy();
                if exists.query_row(params![src.as_ref(), f.member, f.history_id], |r| r.get::<_, bool>(0))? {
                    continue;
                }
                stmt.execute(params![
                    src.as_ref(),
                    f.member,
                    f.kind.as_str(),
                    f.size as i64,
                    f.modified.timestamp_millis(),
                    f.history_id,
                    f.remote.as_ref().map(|r| r.dest.as_str()),
                    f.remote.as_ref().map(|r| r.path.as_str()),
                    f.remote.as_ref().and_then(|r| r.size).map(|s| s as i64),
                    f.mirror,
                ])?;
            }
        }
        tx.commit()?;
        log::debug!("{} backup files recorded", files.len());
        Ok(())
    }

    /// Replace all recorded rows for one backup source (used when re-indexing a mirror file).
    pub fn replace_backup_source(&self, source: &Path, files: &[BackupFile]) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        tx.execute("DELETE FROM backup_files WHERE source=?1", params![source.to_string_lossy()])?;
        {
            let mut stmt = tx.prepare_cached(
                "INSERT INTO backup_files (source, member, kind, size, modified, history_id, dest, remote, remote_size, mirror)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            )?;
            for f in files {
                stmt.execute(params![
                    f.source.to_string_lossy(),
                    f.member,
                    f.kind.as_str(),
                    f.size as i64,
                    f.modified.timestamp_millis(),
                    f.history_id,
                    f.remote.as_ref().map(|r| r.dest.as_str()),
                    f.remote.as_ref().map(|r| r.path.as_str()),
                    f.remote.as_ref().and_then(|r| r.size).map(|s| s as i64),
                    f.mirror,
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// All archived copies for a history entry, newest first (for fallback if the newest is gone).
    pub fn archived_all_for(&self, history_id: i64) -> Result<Vec<ArchivedFile>> {
        let mut stmt = self.conn.prepare(&format!("SELECT {ARCHIVE_COLS} FROM archive_files WHERE history_id=?1 ORDER BY (dest IS NOT NULL) ASC, id DESC"))?;
        let rows = stmt.query_map(params![history_id], row_to_archived)?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    /// All backup copies for a history entry, ordered local mirror → local archive → remote.
    pub fn backup_all_for(&self, history_id: i64) -> Result<Vec<BackupFile>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {BACKUP_COLS} FROM backup_files WHERE history_id=?1
             ORDER BY (dest IS NOT NULL) ASC, mirror DESC, modified DESC, id DESC"
        ))?;
        let rows = stmt.query_map(params![history_id], row_to_backup)?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    /// History entry ids that have at least one backup copy recorded, and whether a local
    /// mirror copy exists for each.
    pub fn all_backup_history_kinds(&self) -> Result<std::collections::HashMap<i64, bool>> {
        let mut stmt = self.conn.prepare("SELECT history_id, MAX(mirror) FROM backup_files WHERE history_id IS NOT NULL GROUP BY history_id")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, bool>(1)?)))?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    /// History entry ids that have at least one backup copy recorded.
    pub fn all_backup_history_ids(&self) -> Result<std::collections::HashSet<i64>> {
        let mut stmt = self.conn.prepare("SELECT DISTINCT history_id FROM backup_files WHERE history_id IS NOT NULL")?;
        let rows = stmt.query_map([], |r| r.get::<_, i64>(0))?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    /// Backup archive or mirror paths already recorded in `backup_files`.
    pub fn backup_sources(&self) -> Result<std::collections::HashSet<PathBuf>> {
        let mut stmt = self.conn.prepare("SELECT DISTINCT source FROM backup_files")?;
        let rows = stmt.query_map([], |r| Ok(PathBuf::from(r.get::<_, String>(0)?)))?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    /// Forget a backup archive or mirror file (removed by retention or deleted).
    pub fn forget_backup_source(&self, source: &Path) -> Result<()> {
        let n = self.conn.execute("DELETE FROM backup_files WHERE source=?1", params![source.to_string_lossy()])?;
        log::debug!("forgot the {n} files of backup {}", source.display());
        Ok(())
    }

    /// Find history entries matching a file name and byte size (used when scanning
    /// unindexed archives or backups to link back to existing entries without duplicating).
    pub fn ids_for_name_and_size(&self, file_name: &str, size: u64) -> Result<Vec<i64>> {
        let mut stmt = self.conn.prepare("SELECT id FROM history WHERE file_name=?1 COLLATE NOCASE AND size=?2")?;
        let rows = stmt.query_map(params![file_name, size as i64], |r| r.get(0))?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    /// The programs captured, by name.
    pub fn programs(&self) -> Result<Vec<String>> {
        // As for the hosts below.
        let mut stmt = self.conn.prepare(
            "WITH RECURSIVE p(program) AS (SELECT MIN(program) FROM history WHERE program IS NOT NULL
                UNION ALL SELECT (SELECT MIN(program) FROM history WHERE program > p.program) FROM p WHERE p.program IS NOT NULL)
             SELECT program FROM p WHERE program IS NOT NULL",
        )?;
        let rows = stmt.query_map([], |r| r.get(0))?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    pub fn hosts(&self) -> Result<Vec<String>> {
        // From one host to the next by their index, without reading the entries between.
        let mut stmt = self.conn.prepare(
            "WITH RECURSIVE h(host) AS (SELECT MIN(host) FROM history WHERE host IS NOT NULL
                UNION ALL SELECT (SELECT MIN(host) FROM history WHERE host > h.host) FROM h WHERE h.host IS NOT NULL)
             SELECT host FROM h WHERE host IS NOT NULL",
        )?;
        let rows = stmt.query_map([], |r| r.get(0))?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }
}

const ARCHIVE_COLS: &str = "id, archive, member, kind, size, modified, history_id, dest, remote, remote_size";
const BACKUP_COLS: &str = "id, source, member, kind, size, modified, history_id, dest, remote, remote_size, mirror";

/// A file kept inside a backup (either a Full/Changes backup archive or a mirror copy).
#[derive(Debug, Clone, PartialEq)]
pub struct BackupFile {
    pub id: i64,
    /// Backup archive path, or local mirror file path (display name when `remote` is `Some`).
    pub source: PathBuf,
    /// Path inside the backup archive (`Screenshots/...`), or mirror relative path.
    pub member: String,
    pub kind: EntryKind,
    pub size: u64,
    pub modified: DateTime<Local>,
    pub history_id: Option<i64>,
    pub remote: Option<RemoteArchive>,
    /// True when stored as a standalone file (plain or `.age`) in a mirror backup.
    pub mirror: bool,
}

impl BackupFile {
    /// The file name without folders inside the backup.
    pub fn file_name(&self) -> &str {
        let name = if self.member.is_empty() {
            self.source.file_name().and_then(|n| n.to_str()).unwrap_or("")
        } else {
            self.member.rsplit('/').next().unwrap_or(&self.member)
        };
        name.strip_suffix(".age").or_else(|| name.strip_suffix(".AGE")).unwrap_or(name)
    }
}

fn row_to_backup(r: &rusqlite::Row<'_>) -> rusqlite::Result<BackupFile> {
    let source: String = r.get(1)?;
    let kind: String = r.get(3)?;
    let size: i64 = r.get(4)?;
    let modified: i64 = r.get(5)?;
    Ok(BackupFile {
        id: r.get(0)?,
        source: PathBuf::from(source),
        member: r.get(2)?,
        kind: EntryKind::parse(&kind),
        size: size.max(0) as u64,
        modified: Local.timestamp_millis_opt(modified).single().unwrap_or_else(Local::now),
        history_id: r.get(6)?,
        remote: match (r.get::<_, Option<String>>(7)?, r.get::<_, Option<String>>(8)?) {
            (Some(dest), Some(path)) => Some(RemoteArchive { dest, path, size: r.get::<_, Option<i64>>(9)?.and_then(|s| u64::try_from(s).ok()) }),
            _ => None,
        },
        mirror: r.get(10)?,
    })
}

/// Where an archive kept on a destination (not on this computer) is.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RemoteArchive {
    /// The destination's id (`s3`, `google_drive`, …).
    pub dest: String,
    /// The archive's path on it (an ID for Google Drive).
    pub path: String,
    /// Its size when it was uploaded (unknown for those of older versions).
    pub size: Option<u64>,
}

/// A file kept inside an archive of old captures.
#[derive(Debug, Clone, PartialEq)]
pub struct ArchivedFile {
    pub id: i64,
    pub archive: PathBuf,
    /// Path inside the archive, with `/` separators.
    pub member: String,
    pub kind: EntryKind,
    pub size: u64,
    pub modified: DateTime<Local>,
    pub history_id: Option<i64>,
    /// Set when the archive is on a destination; `archive` is then a name for display.
    pub remote: Option<RemoteArchive>,
}

impl ArchivedFile {
    /// The file name, without the folders inside the archive.
    pub fn file_name(&self) -> &str {
        self.member.rsplit('/').next().unwrap_or(&self.member)
    }
}

/// One archive and what is in it, for the statistics.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchiveSummary {
    /// The archive's path (a name for display when it is on a destination).
    pub archive: PathBuf,
    pub remote: Option<RemoteArchive>,
    pub files: u64,
    /// The files' size before packing.
    pub bytes: u64,
}

fn row_to_archived(r: &rusqlite::Row<'_>) -> rusqlite::Result<ArchivedFile> {
    let archive: String = r.get(1)?;
    let kind: String = r.get(3)?;
    let size: i64 = r.get(4)?;
    let modified: i64 = r.get(5)?;
    Ok(ArchivedFile {
        id: r.get(0)?,
        archive: PathBuf::from(archive),
        member: r.get(2)?,
        kind: EntryKind::parse(&kind),
        size: size.max(0) as u64,
        modified: Local.timestamp_millis_opt(modified).single().unwrap_or_else(Local::now),
        history_id: r.get(6)?,
        remote: match (r.get::<_, Option<String>>(7)?, r.get::<_, Option<String>>(8)?) {
            (Some(dest), Some(path)) => Some(RemoteArchive { dest, path, size: r.get::<_, Option<i64>>(9)?.and_then(|s| u64::try_from(s).ok()) }),
            _ => None,
        },
    })
}

const COLS: &str = "id, kind, created, COALESCE(file_path, found_path), file_name, url, thumbnail_url, deletion_url, short_url, host, width, height, size, tags, favorite, remote_name, text, uploader, handle, program, window_title";

fn row_to_entry(r: &rusqlite::Row<'_>) -> rusqlite::Result<HistoryEntry> {
    let kind: String = r.get(1)?;
    let created: i64 = r.get(2)?;
    let file_path: Option<String> = r.get(3)?;
    let size: Option<i64> = r.get(12)?;
    Ok(HistoryEntry {
        id: r.get(0)?,
        kind: EntryKind::parse(&kind),
        created: Local.timestamp_millis_opt(created).single().unwrap_or_else(Local::now),
        file_path: file_path.map(PathBuf::from),
        file_name: r.get(4)?,
        url: r.get(5)?,
        thumbnail_url: r.get(6)?,
        deletion_url: r.get(7)?,
        short_url: r.get(8)?,
        host: r.get(9)?,
        width: r.get(10)?,
        height: r.get(11)?,
        size: size.map(|s| s as u64),
        tags: r.get(13)?,
        favorite: r.get::<_, Option<bool>>(14)?.unwrap_or(false),
        remote_name: r.get(15)?,
        text: r.get(16)?,
        uploader: r.get(17)?,
        handle: r.get(18)?,
        program: r.get(19)?,
        window_title: r.get(20)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_added_after_an_upload_keep_a_rename() {
        let h = History::open_in_memory().unwrap();
        let mut e = HistoryEntry::new(EntryKind::Image, "shot.png");
        e.file_path = Some(PathBuf::from("/shots/shot.png"));
        e.id = h.add(&e).unwrap();
        // Renamed in History while the upload ran; the upload still holds the old path.
        h.set_file_path(e.id, Path::new("/shots/bug.png")).unwrap();
        // A renamed file keeps its hash.
        let rec = crate::integrity::Record { hash: "sha3-256:ab".into(), size: 3, modified: 9, verified: 0, corrupt: false };
        h.record_hash(Path::new("/shots/bug.png"), &rec).unwrap();
        h.set_file_path(e.id, Path::new("/shots/bug2.png")).unwrap();
        assert_eq!(h.hash_record(Path::new("/shots/bug2.png")).unwrap(), Some(rec.clone()));
        assert_eq!(h.hash_record(Path::new("/shots/bug.png")).unwrap(), None);
        assert_eq!(h.hashes_due(1, 10).unwrap().len(), 1);
        let checked = crate::integrity::Record { verified: 50, corrupt: true, ..rec.clone() };
        assert!(h.update_hash(Path::new("/shots/bug2.png"), &rec, &checked).unwrap());
        // It isn't the record any more: what a check of it found is not kept.
        assert!(!h.update_hash(Path::new("/shots/bug2.png"), &rec, &rec).unwrap());
        assert!(h.hashes_due(50, 10).unwrap().is_empty());
        assert!(h.hash_record(Path::new("/shots/bug2.png")).unwrap().unwrap().corrupt);
        // Listed by an entry: kept; an unlisted one is forgotten.
        assert!(!h.forget_hash_if_unlisted(Path::new("/shots/bug2.png")).unwrap());
        h.record_hash(Path::new("/archives/2020-01.7z"), &rec).unwrap();
        assert!(h.forget_hash_if_unlisted(Path::new("/archives/2020-01.7z")).unwrap());
        h.set_file_path(e.id, Path::new("/shots/bug.png")).unwrap();
        e.url = Some("https://x.example/a".into());
        h.update_urls(&e).unwrap();
        let back = h.get(e.id).unwrap().unwrap();
        assert_eq!((back.file_path, back.url.as_deref()), (Some(PathBuf::from("/shots/bug.png")), Some("https://x.example/a")));
    }

    #[test]
    fn delete_rolls_back_every_related_row_on_error() {
        let h = History::open_in_memory().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.png");
        std::fs::write(&path, b"AAAA").unwrap();
        let mut e = HistoryEntry::new(EntryKind::Image, "a.png");
        e.file_path = Some(path.clone());
        let id = h.add(&e).unwrap();
        let rec = crate::integrity::Record { hash: "sha3-256:ab".into(), size: 4, modified: 9, verified: 0, corrupt: false };
        h.record_hash(&path, &rec).unwrap();
        h.conn
            .execute("INSERT INTO archive_files (archive, member, kind, size, modified, history_id) VALUES ('a.7z', 'a.png', 'image', 4, 0, ?1)", params![id])
            .unwrap();
        h.conn
            .execute_batch("CREATE TRIGGER fail_archive_detach BEFORE UPDATE ON archive_files BEGIN SELECT RAISE(ABORT, 'forced detach failure'); END;")
            .unwrap();
        let e = h.delete(id).unwrap_err();
        assert!(format!("{e:#}").contains("forced detach failure"), "{e:#}");
        assert!(h.get(id).unwrap().is_some(), "the history row must survive a rolled-back delete");
        assert!(h.hash_record(&path).unwrap().is_some(), "the hash must survive too");
        let markers: i64 = h.conn.query_row("SELECT COUNT(*) FROM left_out", [], |r| r.get(0)).unwrap();
        assert_eq!(markers, 0, "the leave-out marker must roll back as well");
    }

    #[test]
    fn backup_files_prefer_local_mirror_and_clear_with_history() {
        let h = History::open_in_memory().unwrap();
        let mut e = HistoryEntry::new(EntryKind::Image, "shot.png");
        e.size = Some(42);
        let id = h.add(&e).unwrap();
        assert_eq!(h.ids_for_name_and_size("SHOT.PNG", 42).unwrap(), vec![id]);

        let now = Local::now();
        let remote = BackupFile {
            id: 0,
            source: PathBuf::from("S3/Captare Backup 2026-01-01 0000 Full.7z"),
            member: "Screenshots/shot.png".into(),
            kind: EntryKind::Image,
            size: 42,
            modified: now,
            history_id: Some(id),
            remote: Some(RemoteArchive { dest: "s3".into(), path: "b/full.7z".into(), size: Some(100) }),
            mirror: false,
        };
        let local_arch = BackupFile {
            source: PathBuf::from("/backups/Captare Backup 2026-01-01 0000 Full.7z"),
            remote: None,
            ..remote.clone()
        };
        let local_mirror = BackupFile {
            source: PathBuf::from("/backups/Captare Mirror/Screenshots/shot.png"),
            mirror: true,
            ..local_arch.clone()
        };
        h.add_backup_files(&[remote.clone(), local_arch.clone(), local_mirror.clone()]).unwrap();
        // Duplicates are skipped.
        h.add_backup_files(std::slice::from_ref(&local_mirror)).unwrap();
        assert_eq!(h.backup_sources().unwrap().len(), 3);
        assert_eq!(h.all_backup_history_ids().unwrap(), std::collections::HashSet::from([id]));
        // Local mirror wins over local archive, which wins over remote.
        assert_eq!(h.backup_all_for(id).unwrap()[0].source, local_mirror.source);
        h.forget_backup_source(&local_mirror.source).unwrap();
        assert_eq!(h.backup_all_for(id).unwrap()[0].source, local_arch.source);
        h.forget_backup_source(&local_arch.source).unwrap();
        assert_eq!(h.backup_all_for(id).unwrap()[0].source, remote.source);
        // Deleting the history entry detaches backup rows without deleting them.
        h.delete(id).unwrap();
        assert!(h.backup_all_for(id).unwrap().is_empty());
        assert_eq!(h.backup_sources().unwrap().len(), 1);
    }

    #[test]
    fn archived_files_point_back_to_history() {
        let h = History::open_in_memory().unwrap();
        let mut e = HistoryEntry::new(EntryKind::Image, "a_b.png");
        e.file_path = Some(PathBuf::from("/shots/2026-01/a_b.png"));
        let id = h.add(&e).unwrap();
        assert_eq!(h.ids_for_file(Path::new("/shots/2026-01/a_b.png")).unwrap(), vec![id]);
        let f = ArchivedFile {
            id: 0,
            archive: PathBuf::from("/shots/2026-01.7z"),
            member: "a_b.png".into(),
            kind: EntryKind::Image,
            size: 10,
            modified: Local.timestamp_millis_opt(1_700_000_000_000).unwrap(),
            history_id: Some(id),
            remote: None,
        };
        h.add_archived(std::slice::from_ref(&f)).unwrap();
        let got = h.archived_for(id).unwrap().unwrap();
        assert_eq!((got.archive.clone(), got.member.as_str(), got.size), (f.archive.clone(), "a_b.png", 10));
        // `_` is literal in the search, not a wildcard.
        assert_eq!(h.archived_files(Some("a_b")).unwrap().len(), 1);
        assert_eq!(h.archived_files(Some("x_y")).unwrap().len(), 0);
        assert_eq!(h.archived_files(Some("a_?.*")).unwrap().len(), 1);
        assert_eq!(h.archived_files(Some("/^nothing/")).unwrap().len(), 0);
        // Not the folders the archive is in, which every archive there would match.
        assert_eq!(h.archived_files(Some("shots")).unwrap().len(), 0);
        assert_eq!(h.archived_files(Some("2026-01.7Z")).unwrap().len(), 1);
        assert_eq!(h.file_paths().unwrap(), vec![PathBuf::from("/shots/2026-01/a_b.png")]);
        // The same file for a second entry counts once; an archive on a destination apart.
        let remote = RemoteArchive { dest: "s3".into(), path: "a/2026-02.7z".into(), size: Some(7) };
        h.add_archived(&[ArchivedFile { history_id: None, ..f.clone() }, ArchivedFile { archive: "s3: a/2026-02.7z".into(), remote: Some(remote.clone()), ..f.clone() }]).unwrap();
        let sums = h.archive_summaries().unwrap();
        assert_eq!(sums.iter().map(|s| (s.files, s.bytes, s.remote.clone())).collect::<Vec<_>>(), vec![(1, 10, None), (1, 10, Some(remote))]);
        h.delete(id).unwrap();
        assert_eq!(h.archived_files(None).unwrap()[0].history_id, None);
        h.forget_archive(&f.archive).unwrap();
        assert_eq!(h.archived_files(None).unwrap().len(), 1);
    }

    #[test]
    fn uploads_and_remote_archives() {
        let h = History::open_in_memory().unwrap();
        let mut e = HistoryEntry::new(EntryKind::Image, "local.png");
        e.url = Some("https://bucket.example/shots/a%20b_1.png?x=1".into());
        let id = h.add(&e).unwrap();
        // Never uploaded: not listed.
        h.add(&HistoryEntry::new(EntryKind::Image, "kept.png")).unwrap();
        let ups = h.uploads().unwrap();
        assert_eq!(ups.len(), 1);
        assert_eq!((ups[0].id, &ups[0].url), (id, &e.url));
        assert!(h.is_temporary());
        let f = ArchivedFile {
            id: 0,
            archive: PathBuf::from("Amazon S3/shots/2026-01.7z"),
            member: "a b_1.png".into(),
            kind: EntryKind::Image,
            size: 1,
            modified: Local::now(),
            history_id: Some(id),
            remote: Some(RemoteArchive { dest: "s3".into(), path: "shots/2026-01.7z".into(), size: Some(7) }),
        };
        h.add_archived(std::slice::from_ref(&f)).unwrap();
        assert_eq!(h.archived_for(id).unwrap().unwrap().remote, f.remote);
    }

    #[test]
    fn text_is_kept_and_searched() {
        let h = History::open_in_memory().unwrap();
        let e = HistoryEntry::for_text("\n  Meeting notes  \nthe budget is in column F");
        assert_eq!((e.kind, e.file_name.as_str()), (EntryKind::Text, "Meeting notes"));
        let text_id = h.add(&e).unwrap();
        // Text recognized in a capture goes with the capture's entry.
        let shot = h.add(&HistoryEntry::new(EntryKind::Image, "shot.png")).unwrap();
        h.set_text(shot, "Invoice 4471 due Friday").unwrap();
        let found = |s: &str| h.query(&HistoryQuery { search: Some(s.into()), ..Default::default() }).unwrap().into_iter().map(|e| e.id).collect::<Vec<_>>();
        assert_eq!(found("budget"), vec![text_id]);
        assert_eq!(found("*column f*"), vec![text_id]);
        assert_eq!(found("invoice 4471"), vec![shot]);
        assert_eq!(h.get(shot).unwrap().unwrap().text.as_deref(), Some("Invoice 4471 due Friday"));
        // Long first lines are cut for the name; blank text has none kept.
        assert_eq!(text_title(&"a".repeat(100)).chars().count(), 81);
        assert_eq!(text_title("   "), "Text");
        assert_eq!(kept_text(" \n"), None);
        let big = "é".repeat(TEXT_LIMIT);
        assert!(kept_text(&big).unwrap().len() <= TEXT_LIMIT);
    }

    #[test]
    fn short_links_are_searched() {
        let h = History::open_in_memory().unwrap();
        let mut e = HistoryEntry::new(EntryKind::Url, "https://www.wikipedia.org/");
        e.url = Some("https://www.wikipedia.org/".into());
        e.short_url = Some("https://is.gd/Xy12ab".into());
        h.add(&e).unwrap();
        let found = |s: &str| h.query(&HistoryQuery { search: Some(s.into()), ..Default::default() }).unwrap().len();
        // Plain, wildcard and regex searches all look at the short link.
        for s in ["is.gd", "Xy12ab", "*is.gd/xy*", "/is\\.gd/"] {
            assert_eq!(found(s), 1, "{s}");
        }
        assert_eq!(found("wikipedia"), 1);
        let urls = h.query(&HistoryQuery { kind: Some(EntryKind::Url), ..Default::default() }).unwrap();
        assert_eq!(urls.len(), 1);
    }

    #[test]
    fn add_query_trim() {
        let h = History::open_in_memory().unwrap();
        for i in 0..5 {
            let mut e = HistoryEntry::new(EntryKind::Image, format!("shot_{i}.png"));
            e.created = Local.timestamp_millis_opt(1_700_000_000_000 + i).unwrap();
            e.url = Some(format!("https://example.com/{i}"));
            h.add(&e).unwrap();
        }
        assert_eq!(h.count().unwrap(), 5);
        let r = h.query(&HistoryQuery { search: Some("shot_3".into()), ..Default::default() }).unwrap();
        assert_eq!(r.len(), 1);
        // Wildcards from user input are literal.
        let r = h.query(&HistoryQuery { search: Some("%".into()), ..Default::default() }).unwrap();
        assert!(r.is_empty());
        // Upper or lower case beyond ASCII too.
        h.add(&HistoryEntry::new(EntryKind::Image, "Ärger Écran.png")).unwrap();
        for q in ["ärger", "ÉCRAN", "Ärger"] {
            assert_eq!(h.query(&HistoryQuery { search: Some(q.into()), ..Default::default() }).unwrap().len(), 1, "{q}");
        }
        h.delete(6).unwrap();
        // No limit: nothing goes.
        assert!(h.trim(0).unwrap().is_empty());
        assert_eq!(h.count().unwrap(), 5);
        let mut removed = h.trim(2).unwrap();
        removed.sort();
        assert_eq!(removed, vec![1, 2, 3], "trim must report removed ids so thumbnails can go too");
        let r = h.query(&HistoryQuery::default()).unwrap();
        assert_eq!(r.len(), 2);
        assert_eq!(r[0].file_name, "shot_4.png");
    }

    #[test]
    fn favorites_outlive_the_limit() {
        let h = History::open_in_memory().unwrap();
        for i in 0..6 {
            let mut e = HistoryEntry::new(EntryKind::Image, format!("shot_{i}.png"));
            e.created = Local.timestamp_millis_opt(1_700_000_000_000 + i).unwrap();
            e.favorite = i < 3;
            h.add(&e).unwrap();
        }
        // Three favorites don't take the place of the two newest captures.
        assert_eq!(h.trim(2).unwrap(), vec![4]);
        let names: Vec<_> = h.query(&HistoryQuery::default()).unwrap().into_iter().map(|e| e.file_name).collect();
        assert_eq!(names, ["shot_5.png", "shot_4.png", "shot_2.png", "shot_1.png", "shot_0.png"]);
    }

    #[test]
    fn sort_orders() {
        let h = History::open_in_memory().unwrap();
        for (i, (name, size)) in [("b.png", Some(10)), ("A.png", None), ("c.png", Some(30))].into_iter().enumerate() {
            let mut e = HistoryEntry::new(EntryKind::Image, name);
            e.created = Local.timestamp_millis_opt(1_700_000_000_000 + i as i64).unwrap();
            e.size = size;
            h.add(&e).unwrap();
        }
        let names = |sort| h.query(&HistoryQuery { sort, ..Default::default() }).unwrap().into_iter().map(|e| e.file_name).collect::<Vec<_>>();
        assert_eq!(names(HistorySort::Newest), ["c.png", "A.png", "b.png"]);
        assert_eq!(names(HistorySort::Oldest), ["b.png", "A.png", "c.png"]);
        assert_eq!(names(HistorySort::Name), ["A.png", "b.png", "c.png"]);
        assert_eq!(names(HistorySort::Size), ["c.png", "b.png", "A.png"]);
    }

    #[test]
    fn migrates_old_schema() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("old.sqlite3");
        {
            let c = Connection::open(&path).unwrap();
            c.execute_batch(
                "CREATE TABLE history (id INTEGER PRIMARY KEY AUTOINCREMENT, kind TEXT NOT NULL, created INTEGER NOT NULL,
                  file_path TEXT, file_name TEXT NOT NULL, url TEXT, thumbnail_url TEXT, deletion_url TEXT, short_url TEXT,
                  host TEXT, width INTEGER, height INTEGER, size INTEGER, tags TEXT);
                 INSERT INTO history (kind, created, file_name) VALUES ('image', 1700000000000, 'old.png');",
            )
            .unwrap();
        }
        let h = History::open(&path).unwrap();
        assert!(!h.is_temporary());
        let r = h.query(&HistoryQuery::default()).unwrap();
        assert_eq!(r.len(), 1);
        assert!(!r[0].favorite);
        h.set_favorite(r[0].id, true).unwrap();
        // Re-opening must not try to add the column again.
        drop(h);
        let h = History::open(&path).unwrap();
        assert!(h.get(1).unwrap().unwrap().favorite);
        // The text column is added to an old database, its entries untouched.
        assert_eq!(h.get(1).unwrap().unwrap().text, None);
        h.set_text(1, "kept").unwrap();
        assert_eq!(h.get(1).unwrap().unwrap().file_name, "old.png");
        assert_eq!(h.query(&HistoryQuery { search: Some("kept".into()), ..Default::default() }).unwrap().len(), 1);
        // So are the uploader and handle columns; managing an upload changes its links.
        let mut e = h.get(1).unwrap().unwrap();
        assert_eq!((e.uploader.as_deref(), e.handle.as_deref()), (None, None));
        e.url = Some("https://x.example/a".into());
        e.uploader = Some("imgur".into());
        e.handle = Some(r#"{"deletehash":"h"}"#.into());
        h.update_urls(&e).unwrap();
        let back = h.get(1).unwrap().unwrap();
        assert_eq!((back.uploader.as_deref(), back.handle.as_deref()), (Some("imgur"), Some(r#"{"deletehash":"h"}"#)));
        e.url = None;
        e.handle = None;
        h.set_remote(&e).unwrap();
        let gone = h.get(1).unwrap().unwrap();
        assert_eq!((gone.url, gone.handle, gone.uploader.as_deref()), (None, None, Some("imgur")));
    }

    #[test]
    fn favorites_dates_tags_stats() {
        let h = History::open_in_memory().unwrap();
        let day = |d: u32, host: &str, kind: EntryKind| {
            let mut e = HistoryEntry::new(kind, format!("f{d}"));
            e.created = Local.with_ymd_and_hms(2026, 3, d, 12, 0, 0).unwrap();
            e.host = Some(host.into());
            e.size = Some(100);
            h.add(&e).unwrap()
        };
        let a = day(1, "imgur", EntryKind::Image);
        day(1, "catbox", EntryKind::File);
        let c = day(5, "imgur", EntryKind::Image);
        h.set_favorite(c, true).unwrap();
        h.set_tags(a, Some("  work  ".into())).unwrap();
        assert_eq!(h.get(a).unwrap().unwrap().tags.as_deref(), Some("work"));
        h.set_tags(a, Some("   ".into())).unwrap();
        assert_eq!(h.get(a).unwrap().unwrap().tags, None);

        let favs = h.query(&HistoryQuery { favorites_only: true, ..Default::default() }).unwrap();
        assert_eq!(favs.len(), 1);
        assert_eq!(favs[0].id, c);

        let since = Local.with_ymd_and_hms(2026, 3, 2, 0, 0, 0).unwrap();
        let recent = h.query(&HistoryQuery { since: Some(since), ..Default::default() }).unwrap();
        assert_eq!(recent.len(), 1);
        let older = h.query(&HistoryQuery { until: Some(since), ..Default::default() }).unwrap();
        assert_eq!(older.len(), 2);

        let st = h.stats().unwrap();
        assert_eq!(st.total, 3);
        assert_eq!(st.total_size, 300);
        assert_eq!(st.by_host[0], ("imgur".to_string(), 2));
        assert_eq!(st.by_kind[0], (EntryKind::Image, 2));
        assert_eq!(st.by_day.len(), 2);
        assert_eq!(st.by_day[0].1, 2);
    }

    #[test]
    fn wildcards_and_regular_expressions() {
        let h = History::open_in_memory().unwrap();
        for (name, url, tags) in [("shot_1.png", None, Some("work, trip")), ("shot_12.jpg", Some("https://example.com/a?id=5"), None), ("notes.txt", None, None)] {
            let mut e = HistoryEntry::new(EntryKind::File, name);
            (e.url, e.tags) = (url.map(Into::into), tags.map(Into::into));
            h.add(&e).unwrap();
        }
        let found = |s: &str, limit, offset| h.query(&HistoryQuery { search: Some(s.into()), limit, offset, ..Default::default() }).unwrap().len();
        assert_eq!((found("shot_?.png", 0, 0), found("shot*", 0, 0), found("*.{png,txt}", 0, 0)), (1, 2, 2));
        assert_eq!((found(r"/_\d{2}\./", 0, 0), found("tri?", 0, 0), found("?id=5", 0, 0)), (1, 1, 1));
        // Pages count only what fits, another search replaces the last one, and a mistake finds nothing.
        assert_eq!((found("shot*", 1, 1), found("shot*", 1, 2), found("note*", 0, 0), found("/(/", 0, 0), found(" shot ", 0, 0)), (1, 0, 1, 0, 2));
    }

    #[test]
    fn captured_windows_are_kept_searched_and_counted() {
        let h = History::open_in_memory().unwrap();
        let add = |name: &str, program: Option<&str>, title: &str| {
            let mut e = HistoryEntry::new(EntryKind::Image, name);
            e.of_window(&crate::naming::NameContext { process_name: program.map(Into::into), window_title: Some(title.into()), ..Default::default() });
            h.add(&e).unwrap()
        };
        let a = add("a.png", Some("Browser.exe"), "Holiday\u{7} plans");
        let b = add("holiday.png", Some("editor"), "notes_1");
        let c = add("c.png", None, "nobody's");
        let e = h.get(a).unwrap().unwrap();
        assert_eq!((e.program.as_deref(), e.window_title.as_deref()), (Some("browser"), Some("Holiday plans")));
        assert_eq!(h.get(c).unwrap().unwrap().window_title, None);
        let find = |s: &str| {
            let mut v = h.ids(&HistoryQuery { search: Some(s.into()), ..Default::default() }).unwrap();
            assert_eq!(v.len(), h.query(&HistoryQuery { search: Some(s.into()), ..Default::default() }).unwrap().len(), "{s}");
            v.sort_unstable();
            v
        };
        assert_eq!(find("holiday"), [a, b]);
        assert_eq!(find("browser"), [a]);
        assert_eq!(find("s_1"), [b]);
        assert_eq!(find("br"), [a]);
        assert_eq!(find("*plans"), [a]);
        assert!(find("nobody").is_empty());
        assert_eq!(h.ids(&HistoryQuery { program: Some("editor".into()), ..Default::default() }).unwrap(), [b]);
        assert_eq!(h.programs().unwrap(), ["browser", "editor"]);
        let st = h.stats().unwrap();
        assert_eq!(st.by_program, [("browser".to_string(), 1), ("editor".to_string(), 1)]);
        assert_eq!((st.by_hour.iter().sum::<u64>(), st.by_weekday.iter().sum::<u64>()), (3, 3));
    }

    #[test]
    fn streaks_are_days_in_a_row() {
        let day = |d| NaiveDate::from_ymd_opt(2026, 3, d).unwrap();
        let st = HistoryStats { by_day: [1, 2, 3, 7, 8].map(|d| (day(d), 1)).into(), ..Default::default() };
        assert_eq!(st.streaks(day(8)), (2, 3));
        assert_eq!(st.streaks(day(9)), (2, 3));
        assert_eq!(st.streaks(day(10)), (0, 3));
        assert_eq!(HistoryStats::default().streaks(day(1)), (0, 0));
    }

    #[test]
    fn links_can_be_changed_by_hand() {
        let h = History::open_in_memory().unwrap();
        let mut e = HistoryEntry::new(EntryKind::Image, "a.png");
        e.id = h.add(&e).unwrap();
        (e.kind, e.url, e.host) = (EntryKind::File, Some("https://h.example/new".into()), Some("h.example".into()));
        h.set_links(&e).unwrap();
        let got = h.get(e.id).unwrap().unwrap();
        assert_eq!((got.kind, got.url, got.host), (e.kind, e.url, e.host));
        assert_eq!(h.ids(&HistoryQuery { search: Some("example/new".into()), ..Default::default() }).unwrap(), [e.id]);
    }
}
