//! What keeps a history of a million entries quick: plain indexes for the lists, and SQLite's
//! full-text index over every three letters (FTS5, `trigram`), which finds text in the middle
//! of a name without reading the entries.
//!
//! The text index only narrows a search down: what it finds is still compared with the search
//! itself, so results are the same with and without it. Triggers keep it up to date, also for
//! older versions of Captare that open the database.

use super::*;

const COLUMNS: &str = "file_name, url, short_url, text, tags";

/// Of the indexes on paths: Windows ignores the case of file names.
pub(super) const PATHS: &str = if cfg!(windows) { "NOCASE" } else { "BINARY" };

const TRIGGERS: &str = "
    CREATE TRIGGER IF NOT EXISTS history_text_added AFTER INSERT ON history BEGIN
        INSERT INTO history_text(rowid, file_name, url, short_url, text, tags) VALUES (new.id, new.file_name, new.url, new.short_url, new.text, new.tags);
    END;
    CREATE TRIGGER IF NOT EXISTS history_text_removed AFTER DELETE ON history BEGIN
        INSERT INTO history_text(history_text, rowid, file_name, url, short_url, text, tags) VALUES ('delete', old.id, old.file_name, old.url, old.short_url, old.text, old.tags);
    END;
    CREATE TRIGGER IF NOT EXISTS history_text_changed AFTER UPDATE OF file_name, url, short_url, text, tags ON history BEGIN
        INSERT INTO history_text(history_text, rowid, file_name, url, short_url, text, tags) VALUES ('delete', old.id, old.file_name, old.url, old.short_url, old.text, old.tags);
        INSERT INTO history_text(rowid, file_name, url, short_url, text, tags) VALUES (new.id, new.file_name, new.url, new.short_url, new.text, new.tags);
    END;";

const DROP_TRIGGERS: &str = "DROP TRIGGER IF EXISTS history_text_added; DROP TRIGGER IF EXISTS history_text_removed; DROP TRIGGER IF EXISTS history_text_changed;";

/// A search that fits more entries than this is read in order when only a page of it is
/// wanted: the first page is found right away.
const COMMON: u32 = 5_000;
/// The same for the whole list: beyond this, looking the entries up one by one costs more
/// than reading them all.
const COMMON_LIST: u32 = 200_000;

fn has_table(conn: &Connection, name: &str) -> Result<bool> {
    Ok(conn.query_row("SELECT 1 FROM sqlite_master WHERE name=?1", params![name], |_| Ok(())).optional()?.is_some())
}

/// Make the indexes a database of an older version doesn't have. `path` is its file: a copy
/// is kept beside it until the upgraded one has been checked. Returns whether there is a text
/// index; without one (the disk is full, say) searches read every entry, as they used to.
pub(super) fn ensure(conn: &Connection, path: Option<&Path>) -> Result<bool> {
    if has_table(conn, "history_text")? && has_table(conn, "history_time")? {
        return Ok(true);
    }
    let start = std::time::Instant::now();
    let count = || conn.query_row("SELECT COUNT(*) FROM history", [], |r| r.get::<_, i64>(0));
    let before = count()?;
    let sound = || conn.query_row("PRAGMA quick_check(1)", [], |r| r.get::<_, String>(0)).is_ok_and(|r| r == "ok");
    // Never change a damaged database, nor replace an earlier copy with one of it.
    if before > 0 && !sound() {
        log::error!("history database: it is damaged; not upgraded for quicker searches");
        return Ok(false);
    }
    let copy = path.filter(|_| before > 0).map(upgrade_copy);
    if let Some(copy) = &copy {
        // Left by an upgrade that was interrupted: the database is sound, as just checked.
        let _ = std::fs::remove_file(copy);
        if let Err(e) = conn.execute("VACUUM INTO ?1", params![copy.to_string_lossy()]) {
            log::warn!("history database: not upgraded for quicker searches, a copy can't be made first: {e}");
            let _ = std::fs::remove_file(copy);
            return Ok(false);
        }
    }
    if let Err(e) = build(conn) {
        // Nothing was changed: it is one transaction.
        log::warn!("history database: no index for quicker searches: {e:#}");
        copy.iter().for_each(|c| drop(std::fs::remove_file(c)));
        return Ok(false);
    }
    let sound = sound() && count()? == before;
    match &copy {
        Some(c) if sound => drop(std::fs::remove_file(c)),
        Some(c) => log::error!("history database: something is wrong with it after its upgrade; the one from before is {}", c.display()),
        None => {}
    }
    log::debug!("history database: indexes made for {before} entries ({} ms)", start.elapsed().as_millis());
    Ok(true)
}

/// Where the database is copied to while it is upgraded.
pub(super) fn upgrade_copy(path: &Path) -> PathBuf {
    let mut p = path.as_os_str().to_owned();
    p.push(".before-upgrade");
    PathBuf::from(p)
}

fn build(conn: &Connection) -> Result<()> {
    let tx = rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Immediate)?;
    tx.execute_batch(&format!(
        "CREATE INDEX IF NOT EXISTS history_time ON history(created);
         CREATE INDEX IF NOT EXISTS history_kind_time ON history(kind, created);
         CREATE INDEX IF NOT EXISTS history_favorites ON history(created) WHERE favorite = 1;
         CREATE INDEX IF NOT EXISTS history_host_time ON history(host, created) WHERE host IS NOT NULL;
         CREATE INDEX IF NOT EXISTS history_file ON history(file_path COLLATE {PATHS}) WHERE file_path IS NOT NULL;
         CREATE INDEX IF NOT EXISTS history_found ON history(found_path COLLATE {PATHS}) WHERE found_path IS NOT NULL;
         DROP INDEX IF EXISTS history_created;"
    ))?;
    // Another Captare may have made it while this one waited.
    if !has_table(&tx, "history_text")? {
        tx.execute_batch(&format!(
            "CREATE VIRTUAL TABLE history_text USING fts5({COLUMNS}, content='history', content_rowid='id', tokenize='trigram');
             INSERT INTO history_text(history_text, rank) VALUES ('secure-delete', 1);
             INSERT INTO history_text(history_text) VALUES ('rebuild');
             {TRIGGERS}"
        ))?;
    }
    tx.commit()?;
    Ok(())
}

/// Give up on a text index that is damaged, so that entries can still be added. It is made
/// again at the next start.
pub(super) fn remove(conn: &Connection) -> Result<()> {
    conn.execute_batch(&format!("BEGIN IMMEDIATE; {DROP_TRIGGERS} DROP TABLE IF EXISTS history_text; COMMIT;")).inspect_err(|_| {
        let _ = conn.execute_batch("ROLLBACK");
    })?;
    Ok(())
}

/// Empty the history and its text index at once (one row at a time would take minutes for a
/// long one).
pub(super) fn clear(conn: &Connection, indexed: bool) -> Result<usize> {
    if !indexed {
        return Ok(conn.execute("DELETE FROM history", [])?);
    }
    let tx = conn.unchecked_transaction()?;
    tx.execute_batch(DROP_TRIGGERS)?;
    let n = tx.execute("DELETE FROM history", [])?;
    tx.execute("INSERT INTO history_text(history_text) VALUES ('delete-all')", [])?;
    tx.execute_batch(TRIGGERS)?;
    tx.commit()?;
    Ok(n)
}

/// What to look for in the text index for a search: every run of three letters or more it is
/// sure to contain. `None` when there is none (a shorter search, a regular expression).
fn terms(typed: &str) -> Option<String> {
    let s = typed.trim();
    // A regular expression, or a pattern with alternatives: what is in it need not be found.
    if s.len() > 2 && s.starts_with('/') && s.ends_with('/') {
        return None;
    }
    let runs: Vec<&str> = if s.contains(['*', '?']) {
        if s.contains(['[', '{']) {
            return None;
        }
        s.split(['*', '?']).collect()
    } else {
        vec![s]
    };
    let runs: Vec<String> = runs.into_iter().filter(|r| r.chars().count() >= 3 && !r.contains('\0')).map(|r| format!("\"{}\"", r.replace('"', "\"\""))).collect();
    (!runs.is_empty()).then(|| runs.join(" AND "))
}

/// The text index's search for what was typed, when using it is quicker than reading the
/// entries in order. `page`: only the first entries are wanted.
pub(super) fn narrow(conn: &Connection, typed: &str, page: bool) -> Result<Option<String>> {
    let Some(terms) = terms(typed) else { return Ok(None) };
    let most = if page { COMMON } else { COMMON_LIST };
    let n: u32 = conn
        .prepare_cached("SELECT COUNT(*) FROM (SELECT 1 FROM history_text WHERE history_text MATCH ?1 LIMIT ?2)")?
        .query_row(params![terms, most + 1], |r| r.get(0))?;
    Ok((n <= most).then_some(terms))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terms_are_what_a_match_must_contain() {
        assert_eq!(terms(" shot 1 ").as_deref(), Some("\"shot 1\""));
        assert_eq!(terms("a\"bc").as_deref(), Some("\"a\"\"bc\""));
        assert_eq!(terms("shot_??.png").as_deref(), Some("\"shot_\" AND \".png\""));
        for none in ["ab", "a?b*c", "/shot.*/", "*.{png,jpg}", "sho[tp]*", ""] {
            assert_eq!(terms(none), None, "{none}");
        }
        // Not regular expressions: no closing slash.
        assert!(terms("/shots").is_some());
    }

    /// Every search gives the same entries with the text index as without it.
    #[test]
    fn the_index_changes_no_result() {
        let h = History::open_in_memory().unwrap();
        let names = ["shot_12.png", "Shot_123.PNG", "my shot.jpg", "ÉCRAN été.png", "a%b_c.png", "x\"y'z.txt", "日本語スクリーン.png", "ab", "[a].{b}.png"];
        for (i, n) in names.iter().enumerate() {
            let mut e = HistoryEntry::new(EntryKind::Image, *n);
            e.url = (i % 2 == 0).then(|| format!("https://host.example/{i}?id=5&shot"));
            e.tags = (i % 3 == 0).then(|| "home, work trip".into());
            e.text = (i == 7).then(|| "Total amount due\nInvoice 991".into());
            h.add(&e).unwrap();
        }
        h.set_tags(2, Some("renamed tag".into())).unwrap();
        h.delete(1).unwrap();
        let plain = History::open_in_memory().unwrap();
        plain.indexed.set(false);
        for e in h.query(&HistoryQuery { sort: HistorySort::Oldest, ..Default::default() }).unwrap() {
            plain.add(&e).unwrap();
        }
        for typed in ["shot", "SHOT_12", "shot_12", "écran", "ÉTÉ", "%b_", "\"y'", "日本語", "スクリ", "id=5&", "work trip", "renamed", "invoice 9", "nothing", "*.png", "shot_??.png", "sh*t*", "[a].", "/^my/", "ab", "due\nInv", "{b}.p"] {
            let names = |h: &History| {
                let q = HistoryQuery { search: Some(typed.into()), sort: HistorySort::Name, ..Default::default() };
                let listed: Vec<String> = h.ids(&q).unwrap().into_iter().map(|id| h.get(id).unwrap().unwrap().file_name).collect();
                assert_eq!(listed, h.query(&q).unwrap().into_iter().map(|e| e.file_name).collect::<Vec<_>>(), "{typed}");
                listed
            };
            assert_eq!(names(&h), names(&plain), "{typed}");
        }
        assert!(h.indexed.get() && h.query(&HistoryQuery { search: Some("Shot_123".into()), ..Default::default() }).unwrap().len() == 1);
    }

    #[test]
    fn an_older_database_is_upgraded_with_everything_in_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.sqlite3");
        {
            let c = Connection::open(&path).unwrap();
            c.execute_batch(
                "CREATE TABLE history (id INTEGER PRIMARY KEY AUTOINCREMENT, kind TEXT NOT NULL, created INTEGER NOT NULL, file_path TEXT, file_name TEXT NOT NULL,
                    url TEXT, thumbnail_url TEXT, deletion_url TEXT, short_url TEXT, host TEXT, width INTEGER, height INTEGER, size INTEGER, tags TEXT);
                 CREATE INDEX history_created ON history(created DESC);
                 INSERT INTO history (kind, created, file_path, file_name) VALUES ('image', 5, '/s/old_shot.png', 'old_shot.png'), ('image', 6, NULL, 'b.png');",
            )
            .unwrap();
        }
        for _ in 0..2 {
            let h = History::open(&path).unwrap();
            assert!(h.indexed.get() && h.count().unwrap() == 2);
            assert_eq!(h.query(&HistoryQuery { search: Some("d_sho".into()), ..Default::default() }).unwrap()[0].id, 1);
            assert!(!upgrade_copy(&path).exists());
        }
        // Damaged: given up, and entries can still be added and found.
        let h = History::open(&path).unwrap();
        remove(&h.conn).unwrap();
        h.indexed.set(false);
        h.add(&HistoryEntry::new(EntryKind::Image, "new_shot.png")).unwrap();
        assert_eq!(h.query(&HistoryQuery { search: Some("_shot".into()), ..Default::default() }).unwrap().len(), 2);
        drop(h);
        let h = History::open(&path).unwrap();
        assert!(h.indexed.get() && h.query(&HistoryQuery { search: Some("_shot".into()), ..Default::default() }).unwrap().len() == 2);
        h.clear().unwrap();
        assert!(h.query(&HistoryQuery { search: Some("_shot".into()), ..Default::default() }).unwrap().is_empty());
        let id = h.add(&HistoryEntry::new(EntryKind::Image, "last_shot.png")).unwrap();
        assert_eq!(h.ids(&HistoryQuery { search: Some("_shot".into()), ..Default::default() }).unwrap(), [id]);
        h.conn.execute("INSERT INTO history_text(history_text) VALUES ('integrity-check')", []).unwrap();
    }
}

/// How long a history of a million entries takes:
/// `cargo test --release -p captare-core a_million -- --ignored --nocapture`
#[cfg(test)]
mod scale {
    use super::*;

    #[test]
    #[ignore = "makes a database of hundreds of megabytes"]
    fn a_million_entries() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.sqlite3");
        let n: i64 = std::env::var("CAPTARE_SCALE").ok().and_then(|n| n.parse().ok()).unwrap_or(1_000_000);
        let timed = |what: &str, f: &mut dyn FnMut() -> usize| {
            let t = std::time::Instant::now();
            let n = f();
            println!("{what:<44}{:>10.2} ms  {n}", t.elapsed().as_secs_f64() * 1000.0);
        };
        let size = || std::fs::metadata(&path).unwrap().len() >> 20;
        {
            // As an older version leaves it.
            let h = History::open(&path).unwrap();
            remove(&h.conn).unwrap();
            h.conn.execute_batch("DROP INDEX history_time; DROP INDEX history_kind_time; DROP INDEX history_favorites; DROP INDEX history_host_time; DROP INDEX history_file; DROP INDEX history_found;").unwrap();
            let apps = ["browser", "editor", "terminal", "game", "music", "mail"];
            let tx = h.conn.unchecked_transaction().unwrap();
            for i in 0..n {
                let k = i.wrapping_mul(2_654_435_761) as usize;
                let kind = if k % 100 < 90 { "image" } else if k % 100 < 96 { "video" } else { "text" };
                let name = format!("{}_{:010}.{}", if k.is_multiple_of(997) { "rare" } else { apps[k % 6] }, i * 7919 % 10_000_000_000, if kind == "video" { "mp4" } else { "png" });
                let up = k % 10 < 3;
                tx.prepare_cached("INSERT INTO history (kind, created, file_path, file_name, url, host, width, height, size, favorite) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 1920, 1080, ?7, ?8)")
                    .unwrap()
                    .execute(params![kind, i * 60_000, format!("/shots/{:04}/{name}", i / 3000), name, up.then(|| format!("https://h.example/{k:x}")), up.then_some("h.example"), k as i64 % 3_000_000, k.is_multiple_of(100)])
                    .unwrap();
            }
            tx.commit().unwrap();
        }
        let before = size();
        let mut h = None;
        timed("upgrade (once)", &mut || {
            h = Some(History::open(&path).unwrap());
            0
        });
        let h = h.unwrap();
        println!("{before} MB before, {} MB after", size());
        for _ in 0..2 {
            timed("Home: every id", &mut || h.ids(&HistoryQuery::default()).unwrap().len());
            let ids = h.ids(&HistoryQuery::default()).unwrap();
            timed("Home: entries around the screen", &mut || h.entries(&ids[ids.len() / 2..ids.len() / 2 + 120]).unwrap().len());
            let q = |s: &str| HistoryQuery { search: Some(s.into()), limit: 200, ..Default::default() };
            for s in ["browser", "rare_", "0007919.png", "zzqq", "rare*.mp4", "br", "/rare_.*mp4/"] {
                timed(&format!("search {s}: first 200"), &mut || h.query(&q(s)).unwrap().len());
                timed(&format!("search {s}: all"), &mut || h.ids(&q(s)).unwrap().len());
            }
            timed("videos", &mut || h.ids(&HistoryQuery { kind: Some(EntryKind::Video), ..Default::default() }).unwrap().len());
            timed("favorites", &mut || h.ids(&HistoryQuery { favorites_only: true, ..Default::default() }).unwrap().len());
            for (what, sort) in [("by name", HistorySort::Name), ("by size", HistorySort::Size)] {
                timed(what, &mut || h.query(&HistoryQuery { sort, limit: 200, ..Default::default() }).unwrap().len());
            }
            timed("hosts", &mut || h.hosts().unwrap().len());
            timed("entry of a file", &mut || h.ids_for_file(h.get(n / 2).unwrap().unwrap().file_path.as_deref().unwrap()).unwrap().len());
            let mut e = HistoryEntry::new(EntryKind::Image, "browser_new_capture.png");
            e.file_path = Some("/shots/new/browser_new_capture.png".into());
            timed("adding 100 captures, one by one", &mut || {
                for _ in 0..100 {
                    h.add(&e).unwrap();
                }
                100
            });
            timed("trim to the limit after a capture", &mut || h.trim(n as u32).unwrap().len());
        }
        timed("clear", &mut || {
            h.clear().unwrap();
            0
        });
    }
}
