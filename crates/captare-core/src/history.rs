//! Capture/upload history backed by SQLite.

use std::path::{Path, PathBuf};

use chrono::{DateTime, Local, NaiveDate, TimeZone};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

use crate::{fsutil, Result};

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
        }
    }

    /// The URL most useful to share: the short URL if any, else the main URL.
    pub fn best_url(&self) -> Option<&str> {
        self.short_url.as_deref().or(self.url.as_deref())
    }
}

pub struct History {
    conn: Connection,
}

#[derive(Debug, Clone, Default)]
pub struct HistoryQuery {
    pub search: Option<String>,
    pub kind: Option<EntryKind>,
    pub host: Option<String>,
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
}

impl History {
    pub fn open_default() -> Result<History> {
        Self::open(&crate::paths::history_db())
    }

    pub fn open(path: &Path) -> Result<History> {
        if let Some(dir) = path.parent() {
            fsutil::ensure_private_dir(dir)?;
        }
        let conn = Connection::open(path)?;
        Self::init(conn)
    }

    pub fn open_in_memory() -> Result<History> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(conn: Connection) -> Result<History> {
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
             CREATE INDEX IF NOT EXISTS history_created ON history(created DESC);",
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
        }
        Ok(History { conn })
    }

    pub fn add(&self, e: &HistoryEntry) -> Result<i64> {
        self.conn.execute(
            "INSERT INTO history (kind, created, file_path, file_name, url, thumbnail_url,
                deletion_url, short_url, host, width, height, size, tags, favorite)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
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
            ],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    /// Update URL fields of an entry after an upload completes.
    pub fn update_urls(&self, e: &HistoryEntry) -> Result<()> {
        self.conn.execute(
            "UPDATE history SET url=?2, thumbnail_url=?3, deletion_url=?4, short_url=?5, host=?6,
                file_path=?7 WHERE id=?1",
            params![
                e.id,
                e.url,
                e.thumbnail_url,
                e.deletion_url,
                e.short_url,
                e.host,
                e.file_path.as_ref().map(|p| p.to_string_lossy().into_owned())
            ],
        )?;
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

    /// Forget an entry's local file (it was deleted, e.g. after uploading).
    pub fn clear_file_path(&self, id: i64) -> Result<()> {
        self.conn.execute("UPDATE history SET file_path=NULL WHERE id=?1", params![id])?;
        Ok(())
    }

    pub fn delete(&self, id: i64) -> Result<()> {
        self.conn.execute("DELETE FROM history WHERE id=?1", params![id])?;
        Ok(())
    }

    /// Delete every entry. With `secure_delete` the old rows are overwritten, and the WAL
    /// is checkpointed and truncated so cleared URLs do not linger on disk. The caller
    /// removes the thumbnails.
    pub fn clear(&self) -> Result<()> {
        self.conn.execute("DELETE FROM history", [])?;
        let _ = self.conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);");
        Ok(())
    }

    /// Keep only the newest `max` entries; returns the ids removed (so their thumbnails
    /// can be deleted too).
    pub fn trim(&self, max: u32) -> Result<Vec<i64>> {
        let mut stmt = self.conn.prepare(
            "DELETE FROM history WHERE id NOT IN (SELECT id FROM history ORDER BY created DESC LIMIT ?1) RETURNING id",
        )?;
        let ids = stmt.query_map(params![max], |r| r.get::<_, i64>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(ids)
    }

    pub fn get(&self, id: i64) -> Result<Option<HistoryEntry>> {
        Ok(self
            .conn
            .query_row(&format!("SELECT {COLS} FROM history WHERE id=?1"), params![id], row_to_entry)
            .optional()?)
    }

    pub fn query(&self, q: &HistoryQuery) -> Result<Vec<HistoryEntry>> {
        let mut sql = format!("SELECT {COLS} FROM history WHERE 1=1");
        let mut args: Vec<rusqlite::types::Value> = Vec::new();
        if let Some(s) = q.search.as_ref().filter(|s| !s.is_empty()) {
            // Parameterized LIKE with escaped wildcards – no SQL injection, no wildcard abuse.
            let pat = format!("%{}%", s.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_"));
            sql.push_str(" AND (file_name LIKE ? ESCAPE '\\' OR url LIKE ? ESCAPE '\\' OR tags LIKE ? ESCAPE '\\')");
            args.extend([pat.clone().into(), pat.clone().into(), pat.into()]);
        }
        if let Some(k) = q.kind {
            sql.push_str(" AND kind = ?");
            args.push(k.as_str().to_string().into());
        }
        if let Some(h) = &q.host {
            sql.push_str(" AND host = ?");
            args.push(h.clone().into());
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
        sql.push_str(q.sort.order_by());
        sql.push_str(" LIMIT ? OFFSET ?");
        args.push(i64::from(if q.limit == 0 { 500 } else { q.limit }).into());
        args.push(i64::from(q.offset).into());
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(rusqlite::params_from_iter(args), row_to_entry)?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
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
            // Group by local calendar day in Rust (SQLite has no local-time zone knowledge).
            let mut stmt = self.conn.prepare("SELECT created FROM history")?;
            let rows = stmt.query_map([], |r| r.get::<_, i64>(0))?;
            let mut days = std::collections::BTreeMap::<NaiveDate, u64>::new();
            for r in rows {
                if let Some(t) = Local.timestamp_millis_opt(r?).single() {
                    *days.entry(t.date_naive()).or_default() += 1;
                }
            }
            st.by_day = days.into_iter().collect();
        }
        Ok(st)
    }

    pub fn hosts(&self) -> Result<Vec<String>> {
        let mut stmt = self.conn.prepare("SELECT DISTINCT host FROM history WHERE host IS NOT NULL ORDER BY host")?;
        let rows = stmt.query_map([], |r| r.get(0))?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }
}

const COLS: &str = "id, kind, created, file_path, file_name, url, thumbnail_url, deletion_url, short_url, host, width, height, size, tags, favorite";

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
    })
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let mut removed = h.trim(2).unwrap();
        removed.sort();
        assert_eq!(removed, vec![1, 2, 3], "trim must report removed ids so thumbnails can go too");
        let r = h.query(&HistoryQuery::default()).unwrap();
        assert_eq!(r.len(), 2);
        assert_eq!(r[0].file_name, "shot_4.png");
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
        let r = h.query(&HistoryQuery::default()).unwrap();
        assert_eq!(r.len(), 1);
        assert!(!r[0].favorite);
        h.set_favorite(r[0].id, true).unwrap();
        // Re-opening must not try to add the column again.
        drop(h);
        let h = History::open(&path).unwrap();
        assert!(h.get(1).unwrap().unwrap().favorite);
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
}
