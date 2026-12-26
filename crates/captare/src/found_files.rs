//! Maximum Entries on All: History also lists the files in the capture folders that Captare
//! has no entry for.
//!
//! Files are only listed, never opened, changed or moved. A folder is read again only when its
//! date says that something was added or removed, so looking costs one question per folder,
//! however many files there are.

use crate::state::AppState;
use captare_core::config::Config;
use captare_core::history::{EntryKind, FoundFile, History};
use gpui::{App, AppContext as _};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

/// Folders deeper than this are not looked at, as for archives.
const MAX_DEPTH: usize = 16;
/// Files listed at once: captures needn't wait long for the database.
const BATCH: usize = 500;
/// A file changed since then may still be being written (a recording): next time.
const SETTLED: Duration = Duration::from_secs(60);
/// Not again sooner, just because Home is opened again.
const PAUSE: Duration = Duration::from_secs(120);

static RUNNING: AtomicBool = AtomicBool::new(false);
static AGAIN: AtomicBool = AtomicBool::new(false);
static LAST: Mutex<Option<Instant>> = Mutex::new(None);

fn wanted(cfg: &Config) -> bool {
    cfg.history.enabled && cfg.history.max_entries == 0
}

/// Scan Captare's capture directories once (blocking) and return how many new files were
/// added to History. Used by the manual "Scan Archives & Backups" action.
pub fn scan_capture_dirs_blocking(cfg: &Config, history: &Mutex<History>) -> usize {
    let Ok(mut s) = Search::new(cfg, history, false) else { return 0 };
    while !s.todo.is_empty() {
        s.go_on(history, Duration::from_secs(30));
    }
    s.added
}

/// Look for new files soon, unless that was just done. For when Captare starts and Home opens.
pub fn look(after: Duration, cx: &mut App) {
    if !wanted(AppState::config(cx)) || LAST.lock().is_ok_and(|l| l.is_some_and(|t| t.elapsed() < PAUSE)) {
        return;
    }
    start(after, false, cx);
}

/// All was chosen: list every file, also those taken out of the list before.
pub fn look_at_everything(cx: &mut App) {
    start(Duration::ZERO, true, cx);
}

fn start(after: Duration, everything: bool, cx: &mut App) {
    if RUNNING.swap(true, Ordering::SeqCst) {
        AGAIN.fetch_or(everything, Ordering::SeqCst);
        return;
    }
    let hist = AppState::get(cx).history.clone();
    cx.spawn(async move |cx| {
        cx.background_executor().timer(after).await;
        let mut everything = everything;
        loop {
            let cfg = cx.update(|cx| AppState::config(cx).clone());
            if wanted(&cfg) {
                let (h, all) = (hist.clone(), everything);
                let mut search = cx.background_spawn(async move { Search::new(&cfg, &h, all) }).await.inspect_err(|e| log::warn!("history: can't look for files: {e:#}")).ok();
                // In turns of a few seconds, showing what was found so far.
                while let Some(mut s) = search.take() {
                    let h = hist.clone();
                    let (s, added) = cx
                        .background_spawn(async move {
                            let added = s.go_on(&h, Duration::from_secs(3));
                            (s, added)
                        })
                        .await;
                    if added > 0 {
                        cx.update(crate::ui::main_window::refresh_history);
                    }
                    search = (!s.todo.is_empty()).then_some(s);
                }
            }
            everything = AGAIN.swap(false, Ordering::SeqCst);
            if !everything {
                break;
            }
        }
        if let Ok(mut l) = LAST.lock() {
            *l = Some(Instant::now());
        }
        RUNNING.store(false, Ordering::SeqCst);
    })
    .detach();
}

/// Add the pictures and videos of a folder the user chooses to History. The files stay
/// where they are.
pub fn import(cx: &mut App) {
    use crate::i18n::tr;
    if IMPORTING.swap(true, Ordering::SeqCst) {
        return crate::pipeline::notify_text(tr("A folder is being imported already"), "", cx);
    }
    let hist = AppState::get(cx).history.clone();
    cx.spawn(async move |cx| {
        let picked = cx.background_spawn(async { crate::ui::dialogs::open_file_dialog(tr("Import a Folder into History"), false, true, &[]) }).await;
        match picked {
            Ok(dirs) => {
                if let Some(dir) = dirs.into_iter().next() {
                    log::info!("history: importing {}", dir.display());
                    let mut s = Search::of_folder(dir.clone());
                    while !s.todo.is_empty() {
                        let h = hist.clone();
                        let added;
                        (s, added) = cx
                            .background_spawn(async move {
                                let added = s.go_on(&h, Duration::from_secs(3));
                                (s, added)
                            })
                            .await;
                        if added > 0 {
                            cx.update(crate::ui::main_window::refresh_history);
                        }
                    }
                    let h = hist.clone();
                    let count = cx.background_spawn(async move { h.lock().ok().and_then(|h| h.count().ok()).unwrap_or(0) }).await;
                    cx.update(|cx| {
                        let max = AppState::config(cx).history.max_entries;
                        let known = s.met - s.added;
                        let mut body = vec![dir.display().to_string()];
                        if known > 0 {
                            body.push(trn!("{n} was in History already", "{n} were in History already", known));
                        }
                        if max > 0 && count > u64::from(max) {
                            body.push(trf!("Maximum Entries is {n}: the oldest entries leave the list with the next capture", n = max));
                        }
                        crate::pipeline::notify_text(trn!("{n} file added to History", "{n} files added to History", s.added), body.join("\n"), cx);
                    });
                }
            }
            Err(e) => cx.update(|cx| crate::pipeline::error(tr("File dialog failed"), &e, cx)),
        }
        IMPORTING.store(false, Ordering::SeqCst);
    })
    .detach();
}

static IMPORTING: AtomicBool = AtomicBool::new(false);

struct Search {
    /// A folder the user chose: its pictures and videos, whenever they were made.
    import: bool,
    /// The files looked at.
    met: usize,
    todo: Vec<(PathBuf, usize)>,
    /// Folders seen before with their dates, and the folders in each.
    known: HashMap<PathBuf, i64>,
    inside: HashMap<PathBuf, Vec<PathBuf>>,
    /// Captare's own folders, should they be inside a capture folder.
    skip: Vec<PathBuf>,
    read: usize,
    added: usize,
    since: Instant,
}

fn millis(t: std::io::Result<SystemTime>) -> i64 {
    t.ok().and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok()).map_or(0, |d| d.as_millis() as i64)
}

/// Whether a file of this name is one of the user's: not hidden, a system's own, unfinished
/// or a backup Captare made.
fn is_users(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    !(name.starts_with('.') || ["desktop.ini", "thumbs.db"].contains(&lower.as_str()) || lower.ends_with(".partial") || lower.ends_with(".tmp") || crate::backup::is_backup_name(name))
}

impl Search {
    fn new(cfg: &Config, history: &Mutex<History>, everything: bool) -> anyhow::Result<Search> {
        let known = {
            let h = history.lock().map_err(|_| anyhow::anyhow!("the history database is unavailable"))?;
            if everything {
                h.find_everything()?;
            }
            h.found_dirs()?
        };
        let mut inside: HashMap<PathBuf, Vec<PathBuf>> = HashMap::new();
        for d in known.keys() {
            if let Some(p) = d.parent() {
                inside.entry(p.to_path_buf()).or_default().push(d.clone());
            }
        }
        // A folder inside the other one is reached from there.
        let roots = [&cfg.output.screenshots_dir, &cfg.recording.output_dir, &cfg.output.second_dir];
        let mut todo: Vec<(PathBuf, usize)> = Vec::new();
        for (i, r) in roots.iter().enumerate() {
            let reached = |(j, other): (usize, &&PathBuf)| i != j && !other.as_os_str().is_empty() && r.starts_with(other) && (r != other || i > j);
            if !r.as_os_str().is_empty() && !roots.iter().enumerate().any(reached) {
                todo.push((r.to_path_buf(), 0));
            }
        }
        let skip = vec![cfg.backup.folder.clone(), captare_core::paths::data_dir(), captare_core::paths::cache_dir(), captare_core::paths::config_dir()];
        Ok(Search { import: false, met: 0, todo, known, inside, skip, read: 0, added: 0, since: Instant::now() })
    }

    fn of_folder(dir: PathBuf) -> Search {
        let skip = vec![captare_core::paths::data_dir(), captare_core::paths::cache_dir(), captare_core::paths::config_dir()];
        Search { import: true, met: 0, todo: vec![(dir, 0)], known: HashMap::new(), inside: HashMap::new(), skip, read: 0, added: 0, since: Instant::now() }
    }

    /// Look for as long as `time`; returns how many files were listed.
    fn go_on(&mut self, history: &Mutex<History>, time: Duration) -> usize {
        let (start, before) = (Instant::now(), self.added);
        while let Some((dir, depth)) = self.todo.pop() {
            if let Err(e) = self.folder(&dir, depth, history) {
                log::debug!("history: files in {} not listed: {e:#}", dir.display());
            }
            if start.elapsed() > time {
                break;
            }
        }
        if self.todo.is_empty() {
            log::debug!("history: {} files found in the capture folders, {} folders read ({} ms)", self.added, self.read, self.since.elapsed().as_millis());
        }
        self.added - before
    }

    fn folder(&mut self, dir: &Path, depth: usize, history: &Mutex<History>) -> anyhow::Result<()> {
        if depth > MAX_DEPTH || self.skip.iter().any(|s| s == dir) {
            return Ok(());
        }
        let settled = SystemTime::now().checked_sub(SETTLED).unwrap_or(SystemTime::UNIX_EPOCH);
        let date = std::fs::metadata(dir)?.modified();
        let modified = millis(date);
        if self.known.get(dir) == Some(&modified) {
            self.todo.extend(self.inside.remove(dir).unwrap_or_default().into_iter().map(|d| (d, depth + 1)));
            return Ok(());
        }
        self.read += 1;
        let mut complete = modified < millis(Ok(settled));
        let mut batch = Vec::new();
        for e in std::fs::read_dir(dir)? {
            let e = e?;
            // Links aren't followed.
            let t = e.file_type()?;
            if captare_tools::indexer::hidden_by_attribute(&e) {
                continue;
            }
            if t.is_dir() {
                if !e.file_name().to_string_lossy().starts_with('.') {
                    self.todo.push((e.path(), depth + 1));
                }
            } else if t.is_file() && is_users(&e.file_name().to_string_lossy()) {
                let Ok(m) = e.metadata() else { continue };
                let changed = millis(m.modified());
                if changed > millis(Ok(settled)) && !self.import {
                    complete = false;
                    continue;
                }
                let path = e.path();
                let kind = crate::archiving::kind_of(&e.file_name().to_string_lossy());
                if self.import && !matches!(kind, EntryKind::Image | EntryKind::Video) {
                    continue;
                }
                batch.push(FoundFile { path, kind, size: m.len(), modified: changed });
                if batch.len() == BATCH {
                    self.list(&mut batch, history)?;
                }
            }
        }
        self.list(&mut batch, history)?;
        if complete && !self.import {
            history.lock().map_err(|_| anyhow::anyhow!("the history database is unavailable"))?.set_found_dir(dir, modified)?;
        }
        Ok(())
    }

    fn list(&mut self, batch: &mut Vec<FoundFile>, history: &Mutex<History>) -> anyhow::Result<()> {
        if !batch.is_empty() {
            self.met += batch.len();
            let h = history.lock().map_err(|_| anyhow::anyhow!("the history database is unavailable"))?;
            self.added += if self.import { h.import(batch)? } else { h.add_found(batch)? };
            batch.clear();
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use captare_core::history::HistoryEntry;

    #[test]
    fn every_file_of_the_capture_folders_is_listed_once() {
        let dir = tempfile::tempdir().unwrap();
        let shots = dir.path().join("Shots");
        let old = |p: &Path| {
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, b"x").unwrap();
            std::fs::File::options().write(true).open(p).unwrap().set_modified(SystemTime::now() - Duration::from_secs(9000)).unwrap();
        };
        for n in ["a.png", "2026-01/b.mp4", "2026-01/deep/c.pdf", "2026-01/own.png", ".hidden", ".trash/gone.png", "desktop.ini", "Backups/x.png", "Captare Backup 2026-01-01 0100 Full.7z"] {
            old(&shots.join(n));
        }
        std::fs::write(shots.join("being-written.mp4"), b"x").unwrap();
        let mut cfg = Config::default();
        cfg.output.screenshots_dir = shots.clone();
        cfg.recording.output_dir = shots.join("2026-01");
        cfg.backup.folder = shots.join("Backups");
        cfg.history.max_entries = 0;
        assert!(wanted(&cfg) && !wanted(&Config::default()));
        let h = Mutex::new(History::open_in_memory().unwrap());
        let mut own = HistoryEntry::new(EntryKind::Image, "own.png");
        own.file_path = Some(shots.join("2026-01/own.png"));
        // The way a walk spells it.
        own.file_path = own.file_path.map(|p| p.components().collect());
        h.lock().unwrap().add(&own).unwrap();
        let look = |everything| {
            let mut s = Search::new(&cfg, &h, everything).unwrap();
            assert_eq!(s.todo.len(), 1);
            let n = s.go_on(&h, Duration::from_secs(60));
            assert!(s.todo.is_empty());
            (n, s.read)
        };
        assert_eq!(look(false).0, 3);
        assert_eq!(look(false).0, 0);
        // A folder whose date is the known one isn't read again; its folders are looked at.
        let date = |p: &Path| millis(std::fs::metadata(p).unwrap().modified());
        for d in [shots.clone(), shots.join("2026-01"), shots.join("2026-01").join("deep")] {
            h.lock().unwrap().set_found_dir(&d, date(&d)).unwrap();
        }
        assert_eq!(look(false), (0, 0));
        old(&shots.join("2026-01/deep/new.png"));
        let d = shots.join("2026-01").join("deep");
        h.lock().unwrap().set_found_dir(&d, 1).unwrap();
        assert_eq!(look(false), (1, 1));
        assert_eq!(look(true).0, 0);
        let h = h.lock().unwrap();
        assert_eq!(h.count().unwrap(), 5);
        // Archiving still knows only Captare's own.
        assert_eq!(h.file_paths().unwrap().len(), 1);
    }

    #[test]
    fn a_chosen_folder_gives_its_pictures_and_videos_once() {
        let dir = tempfile::tempdir().unwrap();
        for n in ["a.png", "deep/b.mp4", "deep/notes.txt", ".hidden.png", "c.JPG"] {
            let p = dir.path().join(n);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, b"x").unwrap();
        }
        let h = Mutex::new(History::open_in_memory().unwrap());
        let run = || {
            let mut s = Search::of_folder(dir.path().to_path_buf());
            while !s.todo.is_empty() {
                s.go_on(&h, Duration::from_secs(5));
            }
            (s.added, s.met)
        };
        assert_eq!(run(), (3, 3));
        assert_eq!(run(), (0, 3));
        // Nothing is moved, and archiving doesn't see them.
        assert!(dir.path().join("deep/b.mp4").exists() && h.lock().unwrap().file_paths().unwrap().is_empty());
        assert!(h.lock().unwrap().found_dirs().unwrap().is_empty());
    }
}
