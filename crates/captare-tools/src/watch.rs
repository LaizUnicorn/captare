//! Watch folders for new files (ShareX "Watch folders").
//!
//! Only files that appear are reported: files that were there already are remembered, so
//! editing, saving or renaming one is not a new file. A folder that isn't there (a USB
//! stick, a network drive) doesn't stop the others and is tried again now and then.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use captare_core::config::WatchFolder;
use notify::event::{ModifyKind, RenameMode};
use notify::{EventKind, RecursiveMode, Watcher};

/// Time a file's size must stay unchanged before it is reported.
const SETTLE: Duration = Duration::from_millis(500);

/// A file back under its name within this time was saved (many programs delete or rename
/// the old file and put a new one in its place); later it is a new file.
const SAVE_WINDOW: Duration = Duration::from_secs(2);
/// How often folders are checked: missing ones may be back, watched ones gone.
const CHECK_EVERY: Duration = Duration::from_secs(30);
/// Folders deeper than this are not looked through for existing files.
const MAX_DEPTH: usize = 64;

/// Keeps the watches alive; dropping it stops watching.
pub struct FolderWatcher {
    stop: Arc<AtomicBool>,
    /// Wakes the watch thread, which sleeps until something happens.
    wake: mpsc::Sender<Msg>,
    #[cfg(test)]
    watching: Arc<std::sync::atomic::AtomicUsize>,
}

impl Drop for FolderWatcher {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let _ = self.wake.send(Msg::Stop);
    }
}

/// What wakes the watch thread.
enum Msg {
    Event(notify::Result<notify::Event>),
    /// A folder check finished: its index and the real path.
    Checked(usize, std::io::Result<PathBuf>),
    Stop,
}

/// How often a file that is still being written is looked at again.
const PENDING_EVERY: Duration = Duration::from_millis(100);

/// Case-insensitive wildcard match supporting `*` and `?`.
pub fn wildcard(pattern: &str, name: &str) -> bool {
    let p: Vec<char> = pattern.to_lowercase().chars().collect();
    let n: Vec<char> = name.to_lowercase().chars().collect();
    let (mut pi, mut ni, mut star, mut mark) = (0, 0, None, 0);
    while ni < n.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == n[ni]) {
            pi += 1;
            ni += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            mark = ni;
            pi += 1;
        } else if let Some(s) = star {
            pi = s + 1;
            mark += 1;
            ni = mark;
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|c| *c == '*')
}

/// `filter` is a `;`/`,`-separated list such as `"*.png;*.jpg"`; empty matches all.
pub fn matches_filter(filter: &str, name: &str) -> bool {
    let pats: Vec<&str> = filter.split([';', ',', '|']).map(str::trim).filter(|s| !s.is_empty()).collect();
    pats.is_empty() || pats.iter().any(|p| wildcard(p, name))
}

fn is_temp(name: &str) -> bool {
    name.starts_with('.')
        || name.ends_with('~')
        || [".part", ".crdownload", ".tmp", ".swp", ".download", ".partial"].iter().any(|s| name.to_lowercase().ends_with(s))
}

/// `p` really lives under `root`: its parent resolves inside the root (no symlinked
/// directory on the way) and no directory between them is hidden (`.git`, `.ssh`, …).
fn inside_root(root: &Path, p: &Path) -> bool {
    let Ok(rel) = p.strip_prefix(root) else { return false };
    let hidden = rel.parent().is_some_and(|d| d.components().any(|c| c.as_os_str().to_string_lossy().starts_with('.')));
    if hidden {
        return false;
    }
    p.parent().and_then(|d| d.canonicalize().ok()).is_some_and(|d| d.starts_with(root))
}

struct Pending {
    size: u64,
    changed: Instant,
}

/// One watched folder.
struct Folder {
    cfg: WatchFolder,
    /// The real path while it is watched.
    root: Option<PathBuf>,
    /// A check is under way (a missing network drive can take long to answer).
    checking: bool,
    last_check: Instant,
    failures: u32,
}

/// Which file it is, whatever its name: its device and inode.
type FileId = (u64, u64);

/// The identity of the file `m` is of. Only macOS needs it: its rename events don't say which
/// two names belong together, the others' do.
#[cfg(target_os = "macos")]
fn file_id(m: &std::fs::Metadata) -> Option<FileId> {
    use std::os::unix::fs::MetadataExt;
    Some((m.dev(), m.ino()))
}
#[cfg(not(target_os = "macos"))]
fn file_id(_: &std::fs::Metadata) -> Option<FileId> {
    None
}

/// A file that is not new.
#[derive(Default)]
struct Seen {
    /// When it went away.
    gone: Option<Instant>,
    id: Option<FileId>,
    /// The file that had this name before (a save puts a new one in its place), and until when
    /// it was there: it may turn up under another name.
    before: Option<(FileId, Instant)>,
}

impl Seen {
    fn new(id: Option<FileId>) -> Seen {
        Seen { id, ..Default::default() }
    }

    /// It is there, as the file `id`.
    fn there(&mut self, id: Option<FileId>) {
        self.gone = None;
        if self.id != id {
            self.before = self.id.map(|old| (old, Instant::now()));
            self.id = id;
        }
    }

    fn is(&self, id: FileId) -> bool {
        self.id == Some(id) || self.before.is_some_and(|(old, t)| old == id && t.elapsed() < SAVE_WINDOW)
    }
}

/// Files that are not new: there when watching started, or reported already. A file that
/// went away is kept for [`SAVE_WINDOW`], with the time it went.
#[derive(Default)]
struct Known(HashMap<PathBuf, Seen>, Option<Instant>);

impl Known {
    /// Drop the files gone longer than [`SAVE_WINDOW`]. Only looks through them when one
    /// is due: a watched tree can hold many thousands of files.
    fn forget_gone(&mut self) {
        if self.1.is_none_or(|due| due > Instant::now()) {
            return;
        }
        self.0.retain(|_, s| s.gone.is_none_or(|t| t.elapsed() < SAVE_WINDOW));
        self.1 = self.0.values().filter_map(|s| s.gone).min().map(|t| t + SAVE_WINDOW);
    }

    /// `root` is watched (again): forget its files that went while it wasn't.
    fn forget_missing(&mut self, root: &Path) {
        let missing = |p: &Path| std::fs::symlink_metadata(p).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound);
        self.0.retain(|p, _| !p.starts_with(root) || !missing(p));
    }

    /// `p` (a file, or a folder with files in it) isn't there any more.
    fn gone(&mut self, p: &Path) {
        let now = Instant::now();
        let due = now + SAVE_WINDOW;
        self.1 = Some(self.1.map_or(due, |d| d.min(due)));
        if let Some(s) = self.0.get_mut(p) {
            s.gone.get_or_insert(now);
        } else {
            for (_, s) in self.0.iter_mut().filter(|(k, _)| k.starts_with(p)) {
                s.gone.get_or_insert(now);
            }
        }
    }

    /// `p`, a name not known yet, is a known file under a new name (see [`file_id`]).
    fn renamed(&mut self, p: &Path, m: &std::fs::Metadata) -> bool {
        let Some(id) = file_id(m).filter(|_| !self.0.contains_key(p)) else { return false };
        let names: Vec<PathBuf> = self.0.iter().filter(|(_, s)| s.is(id)).map(|(k, _)| k.clone()).collect();
        let lower = |p: &Path| p.to_string_lossy().to_lowercase();
        for old in names {
            if !std::fs::symlink_metadata(&old).is_ok_and(|m| file_id(&m) == Some(id)) {
                return true;
            }
            // Still there under the old name: a second name for it (a hard link) is new, but
            // most Macs' disks also find a file whose name only changed its case by the old one.
            if lower(&old) == lower(p) {
                self.0.remove(&old);
                return true;
            }
        }
        false
    }

    /// Remember the files in `dir` that would be reported if they were new.
    fn add_existing(&mut self, dir: &Path, cfg: &WatchFolder, stop: &AtomicBool, depth: usize) {
        let rd = match std::fs::read_dir(dir) {
            Ok(rd) => rd,
            Err(e) => {
                log::warn!("can't look through {}: {e}; files in it may be taken for new ones", dir.display());
                return;
            }
        };
        for e in rd.flatten() {
            if stop.load(Ordering::Relaxed) {
                return;
            }
            let name = e.file_name().to_string_lossy().into_owned();
            // Not followed: links are never reported.
            let Ok(t) = e.file_type() else { continue };
            if t.is_dir() && cfg.recursive && !name.starts_with('.') && depth < MAX_DEPTH {
                self.add_existing(&e.path(), cfg, stop, depth + 1);
            } else if t.is_file() && !is_temp(&name) && matches_filter(&cfg.filter, &name) {
                let id = if cfg!(target_os = "macos") { e.metadata().ok().and_then(|m| file_id(&m)) } else { None };
                self.0.insert(e.path(), Seen::new(id));
            }
        }
    }
}

impl FolderWatcher {
    /// Watch `folders`. `on_missing` gets a folder that can't be watched, once; it is
    /// watched as soon as it is there.
    pub fn start(folders: Vec<WatchFolder>, on_new_file: impl Fn(PathBuf) + Send + 'static, on_missing: impl Fn(PathBuf) + Send + 'static) -> Result<FolderWatcher> {
        Self::start_checking(folders, CHECK_EVERY, on_new_file, on_missing)
    }

    fn start_checking(folders: Vec<WatchFolder>, every: Duration, on_new_file: impl Fn(PathBuf) + Send + 'static, on_missing: impl Fn(PathBuf) + Send + 'static) -> Result<FolderWatcher> {
        // One channel for file events, finished checks and the stop: the thread sleeps
        // until one of them comes or the next check (or a settling file) is due.
        let (tx, rx) = mpsc::channel::<Msg>();
        let wake = tx.clone();
        let check_tx = tx.clone();
        // Never descend into symlinked directories: a link to ~/.ssh inside a watched tree
        // must not get its files uploaded.
        let cfg = notify::Config::default().with_follow_symlinks(false);
        let mut watcher = notify::RecommendedWatcher::new(
            move |e| {
                let _ = tx.send(Msg::Event(e));
            },
            cfg,
        )
        .context("cannot create file watcher")?;
        let stop = Arc::new(AtomicBool::new(false));
        let stop2 = stop.clone();
        #[cfg(test)]
        let watching = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        #[cfg(test)]
        let watching2 = watching.clone();
        log::debug!("{} watch folders are set up", folders.len());
        std::thread::Builder::new().name("captare-watch".into()).spawn(move || {
            let mut folders: Vec<Folder> = folders.into_iter().map(|cfg| Folder { cfg, root: None, checking: false, last_check: Instant::now(), failures: 0 }).collect();
            // Its own thread: a missing network drive can take long to answer.
            let check = |i: usize, f: &mut Folder| {
                f.checking = true;
                let (tx, path) = (check_tx.clone(), f.cfg.path.clone());
                let spawned = std::thread::Builder::new().name("captare-watch-check".into()).spawn(move || {
                    let _ = tx.send(Msg::Checked(i, path.canonicalize().and_then(|p| std::fs::read_dir(&p).map(|_| p))));
                });
                if let Err(e) = spawned {
                    log::warn!("can't check the watch folder {}: {e}", f.cfg.path.display());
                    f.checking = false;
                    f.last_check = Instant::now();
                }
            };
            for (i, f) in folders.iter_mut().enumerate() {
                check(i, f);
            }
            let mut pending: HashMap<PathBuf, Pending> = HashMap::new();
            let mut known = Known::default();
            // The last "renamed from": its tracker, and whether that file was known.
            let mut renamed: Option<(Option<usize>, bool)> = None;
            let take = |events: &mut Vec<notify::Event>, e: notify::Result<notify::Event>| match e {
                Ok(ev) => events.push(ev),
                Err(e) => log::warn!("watch error: {e}"),
            };
            let mut stopped = false;
            // Sort what came in: events in order, finished checks to handle.
            let sort = |m: Msg, events: &mut Vec<notify::Event>, checks: &mut std::collections::VecDeque<(usize, std::io::Result<PathBuf>)>, stopped: &mut bool| match m {
                Msg::Event(e) => take(events, e),
                Msg::Checked(i, found) => checks.push_back((i, found)),
                Msg::Stop => *stopped = true,
            };
            while !stopped && !stop2.load(Ordering::Relaxed) {
                let mut events = Vec::new();
                let mut checks = std::collections::VecDeque::new();
                let deadline = next_wake(folders.iter().filter(|f| !f.checking).map(|f| f.last_check + every), !pending.is_empty());
                let first = match deadline {
                    Some(at) => rx.recv_timeout(at.saturating_duration_since(Instant::now())),
                    None => rx.recv().map_err(|_| mpsc::RecvTimeoutError::Disconnected),
                };
                match first {
                    Ok(m) => sort(m, &mut events, &mut checks, &mut stopped),
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
                for m in rx.try_iter() {
                    sort(m, &mut events, &mut checks, &mut stopped);
                }
                if stopped {
                    break;
                }
                while let Some((i, found)) = checks.pop_front() {
                    let f = &mut folders[i];
                    f.checking = false;
                    f.last_check = Instant::now();
                    if found.as_ref().ok() != f.root.as_ref()
                        && let Some(old) = f.root.take()
                    {
                        match &found {
                            Ok(now) => log::info!("watch folder {} is now {}", f.cfg.path.display(), now.display()),
                            Err(e) => log::info!("watch folder {} is gone: {e}", f.cfg.path.display()),
                        }
                        let _ = watcher.unwatch(&old);
                    }
                    if f.root.is_some() {
                        continue;
                    }
                    let mode = if f.cfg.recursive { RecursiveMode::Recursive } else { RecursiveMode::NonRecursive };
                    match found.map_err(anyhow::Error::from).and_then(|root| watcher.watch(&root, mode).map(|_| root).map_err(Into::into)) {
                        Ok(root) => {
                            known.forget_missing(&root);
                            known.add_existing(&root, &f.cfg, &stop2, 0);
                            // Files made while that ran are new after all.
                            for m in rx.try_iter() {
                                sort(m, &mut events, &mut checks, &mut stopped);
                            }
                            for ev in events.iter().filter(|e| matches!(e.kind, EventKind::Create(_))) {
                                for p in ev.paths.iter().filter(|p| p.starts_with(&root)) {
                                    known.0.remove(p);
                                }
                            }
                            f.failures = 0;
                            log::info!(
                                "watching {}{}, filter {:?}: {} files are there already",
                                root.display(),
                                if f.cfg.recursive { " with its subfolders" } else { "" },
                                f.cfg.filter,
                                known.0.keys().filter(|p| p.starts_with(&root)).count()
                            );
                            f.root = Some(root);
                        }
                        Err(e) => {
                            f.failures += 1;
                            log::debug!("cannot watch {}: {e:#}", f.cfg.path.display());
                            // Not the first time: drives may still be connecting at login.
                            if f.failures == 2 {
                                log::warn!("cannot watch {}: {e:#}", f.cfg.path.display());
                                on_missing(f.cfg.path.clone());
                            }
                        }
                    }
                }
                #[cfg(test)]
                watching2.store(folders.iter().filter(|f| f.root.is_some()).count(), Ordering::Relaxed);
                for (i, f) in folders.iter_mut().enumerate() {
                    if !f.checking && f.last_check.elapsed() >= every {
                        check(i, f);
                    }
                }
                let folder_for = |p: &Path| -> Option<(&PathBuf, &WatchFolder)> {
                    folders.iter().filter_map(|f| f.root.as_ref().map(|r| (r, &f.cfg))).filter(|(r, _)| p.starts_with(r)).max_by_key(|(r, _)| r.as_os_str().len())
                };
                known.forget_gone();
                for ev in events {
                    if !matches!(ev.kind, EventKind::Create(_) | EventKind::Modify(_) | EventKind::Remove(_)) {
                        continue;
                    }
                    let rename = match ev.kind {
                        // FSEvents (macOS) doesn't say which side of a rename this is, or what the
                        // other one is. The old name is gone, which is handled below; the new one
                        // is told from a new file by `Known::renamed`.
                        EventKind::Modify(ModifyKind::Name(RenameMode::Any)) => Some(RenameMode::To),
                        EventKind::Modify(ModifyKind::Name(m)) => Some(m),
                        _ => None,
                    };
                    if rename == Some(RenameMode::From) {
                        renamed = Some((ev.tracker(), ev.paths.first().is_some_and(|p| known.0.contains_key(p))));
                    }
                    // A known file under another name isn't new.
                    let was_known = match rename {
                        Some(RenameMode::To) => renamed.take().is_some_and(|(t, k)| k && t == ev.tracker()),
                        Some(RenameMode::Both) => ev.paths.first().is_some_and(|p| known.0.contains_key(p)),
                        _ => false,
                    };
                    // Only these are logged: the log itself may be in a watched folder, and a
                    // message for each change to a file would never end.
                    let appeared = matches!(ev.kind, EventKind::Create(_)) || matches!(rename, Some(RenameMode::To | RenameMode::Both));
                    for p in ev.paths {
                        let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                        let Some((root, folder)) = folder_for(&p) else { continue };
                        // symlink_metadata: never report symlinks (they could point anywhere).
                        let Ok(meta) = std::fs::symlink_metadata(&p) else {
                            known.gone(&p);
                            continue;
                        };
                        if meta.is_dir() && matches!(rename, Some(RenameMode::To | RenameMode::Both)) && folder.recursive && !name.starts_with('.') {
                            // A renamed folder: the files in it aren't new.
                            log::debug!("{} is a renamed folder: the files in it aren't new", p.display());
                            known.add_existing(&p, folder, &stop2, 0);
                            continue;
                        }
                        let was_known = was_known || known.renamed(&p, &meta);
                        if appeared && !meta.is_dir() {
                            let why = if !meta.is_file() {
                                Some("it is a link")
                            } else if is_temp(&name) {
                                Some("it is hidden or temporary")
                            } else if !matches_filter(&folder.filter, &name) {
                                Some("the folder's filter leaves it out")
                            } else if !inside_root(root, &p) {
                                Some("it is in a hidden or linked folder")
                            } else if known.0.contains_key(&p) {
                                Some("it was there before")
                            } else if was_known {
                                Some("it was only renamed")
                            } else {
                                None
                            };
                            if let Some(why) = why {
                                log::debug!("not a new file: {} ({why})", p.display());
                            }
                        }
                        if !meta.is_file() || is_temp(&name) || !matches_filter(&folder.filter, &name) || !inside_root(root, &p) {
                            continue;
                        }
                        if let Some(seen) = known.0.get_mut(&p) {
                            seen.there(file_id(&meta));
                        } else if was_known {
                            pending.remove(&p);
                            known.0.insert(p, Seen::new(file_id(&meta)));
                        } else {
                            if !pending.contains_key(&p) {
                                log::debug!("{} appeared; waiting until it is complete", p.display());
                            }
                            pending.insert(p, Pending { size: meta.len(), changed: Instant::now() });
                        }
                    }
                }
                let now = Instant::now();
                let mut ready = Vec::new();
                pending.retain(|p, st| match std::fs::symlink_metadata(p) {
                    Ok(m) if m.is_file() => {
                        if m.len() != st.size {
                            st.size = m.len();
                            st.changed = now;
                            true
                        } else if now.duration_since(st.changed) >= SETTLE {
                            ready.push((p.clone(), file_id(&m)));
                            false
                        } else {
                            true
                        }
                    }
                    _ => {
                        log::debug!("{} was gone before it was complete", p.display());
                        false
                    }
                });
                for (p, id) in ready {
                    log::info!("new file in a watch folder: {}", p.display());
                    known.0.insert(p.clone(), Seen::new(id));
                    on_new_file(p);
                }
            }
            log::debug!("no longer watching folders");
        })?;
        Ok(FolderWatcher {
            stop,
            wake,
            #[cfg(test)]
            watching,
        })
    }
}

/// When the watch thread must look again without an event: the next folder check, or
/// soon while a file is still being written. `None`: only an event wakes it.
fn next_wake(checks: impl Iterator<Item = Instant>, pending: bool) -> Option<Instant> {
    let soon = pending.then(|| Instant::now() + PENDING_EVERY);
    checks.chain(soon).min()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sleeps_until_something_is_due() {
        let now = Instant::now();
        let later = now + Duration::from_secs(30);
        assert_eq!(next_wake(std::iter::empty(), false), None);
        assert_eq!(next_wake([later, now + Duration::from_secs(60)].into_iter(), false), Some(later));
        assert!(next_wake([later].into_iter(), true).unwrap() <= Instant::now() + PENDING_EVERY);
    }

    #[test]
    fn gone_files_are_only_looked_through_when_one_is_due() {
        let mut k = Known::default();
        k.0.insert(PathBuf::from("a"), Seen::default());
        k.forget_gone();
        assert!(k.1.is_none());
        k.gone(Path::new("a"));
        assert!(k.1.is_some_and(|d| d > Instant::now()));
        k.forget_gone();
        assert!(k.0.contains_key(Path::new("a")), "kept inside the save window");
        k.1 = Some(Instant::now());
        k.0.insert(PathBuf::from("a"), Seen { gone: Some(Instant::now() - SAVE_WINDOW), ..Default::default() });
        k.forget_gone();
        assert!(k.0.is_empty() && k.1.is_none());
    }

    #[test]
    fn wildcards() {
        assert!(wildcard("*.png", "Shot.PNG"));
        assert!(wildcard("shot_??.jpg", "shot_01.jpg"));
        assert!(!wildcard("*.png", "a.png.exe"));
        assert!(wildcard("*", "anything"));
        assert!(matches_filter("*.png; *.jpg", "x.jpg"));
        assert!(matches_filter("", "x.bin"));
        assert!(!matches_filter("*.png", "x.jpg"));
        assert!(is_temp("file.crdownload") && is_temp(".x") && !is_temp("a.png"));
    }

    #[cfg(unix)]
    #[test]
    fn root_confinement() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().canonicalize().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.join("sub")).unwrap();
        std::fs::create_dir(root.join(".git")).unwrap();
        std::os::unix::fs::symlink(outside.path(), root.join("link")).unwrap();
        assert!(inside_root(&root, &root.join("a.png")));
        assert!(inside_root(&root, &root.join("sub/a.png")));
        assert!(!inside_root(&root, &root.join(".git/a.png")));
        assert!(!inside_root(&root, &root.join("link/a.png")));
    }

    fn folder(path: &Path, filter: &str) -> WatchFolder {
        WatchFolder { path: path.to_path_buf(), filter: filter.into(), recursive: true, move_to_screenshots_dir: false, workflow: None }
    }

    /// A running watcher, the names it reports and the folders it can't find.
    fn watch(folders: Vec<WatchFolder>, ready: usize) -> (FolderWatcher, mpsc::Receiver<String>, mpsc::Receiver<PathBuf>) {
        let (tx, rx) = mpsc::channel();
        let (missing_tx, missing) = mpsc::channel();
        let w = FolderWatcher::start_checking(
            folders,
            Duration::from_millis(200),
            move |p| {
                let _ = tx.send(p.file_name().unwrap().to_string_lossy().into_owned());
            },
            move |p| {
                let _ = missing_tx.send(p);
            },
        )
        .unwrap();
        wait_for(&w, ready);
        (w, rx, missing)
    }

    fn wait_for(w: &FolderWatcher, n: usize) {
        let start = Instant::now();
        while w.watching.load(Ordering::Relaxed) != n {
            assert!(start.elapsed() < Duration::from_secs(20), "not watching {n} folders");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    const SOON: Duration = Duration::from_secs(10);
    const QUIET: Duration = Duration::from_millis(1200);

    #[test]
    fn detects_new_file() {
        let d = tempfile::tempdir().unwrap();
        let (_w, rx, _) = watch(vec![folder(d.path(), "*.png")], 1);
        std::fs::write(d.path().join("ignored.txt"), b"x").unwrap();
        std::fs::write(d.path().join("new.png"), b"png").unwrap();
        assert_eq!(rx.recv_timeout(SOON).unwrap(), "new.png");
        assert!(rx.recv_timeout(QUIET).is_err());
    }

    #[test]
    fn edited_saved_and_renamed_files_are_not_new() {
        let d = tempfile::tempdir().unwrap();
        let p = |n: &str| d.path().join(n);
        for n in ["edited.txt", "replaced.txt", "swapped.txt", "old name.txt"] {
            std::fs::write(p(n), b"old").unwrap();
        }
        let (_w, rx, _) = watch(vec![folder(d.path(), "")], 1);
        std::fs::write(p("edited.txt"), b"new text").unwrap();
        // Saved through a temporary file, over the old one…
        std::fs::write(p("a.tmp"), b"new text").unwrap();
        std::fs::rename(p("a.tmp"), p("replaced.txt")).unwrap();
        // … and with the old one moved out of the way first.
        std::fs::write(p("b.tmp"), b"new text").unwrap();
        std::fs::rename(p("swapped.txt"), p("swapped.tmp")).unwrap();
        std::fs::rename(p("b.tmp"), p("swapped.txt")).unwrap();
        std::fs::rename(p("old name.txt"), p("new name.txt")).unwrap();
        assert_eq!(rx.recv_timeout(QUIET), Err(mpsc::RecvTimeoutError::Timeout));
        // A finished download is new.
        std::fs::write(p("x.part"), b"download").unwrap();
        std::fs::rename(p("x.part"), p("x.zip")).unwrap();
        assert_eq!(rx.recv_timeout(SOON).unwrap(), "x.zip");
    }

    #[test]
    fn a_known_file_with_its_old_name_in_use_is_not_new() {
        let d = tempfile::tempdir().unwrap();
        let p = |n: &str| d.path().join(n);
        for n in ["notes.txt", "photo.png"] {
            std::fs::write(p(n), b"old").unwrap();
        }
        let (_w, rx, _) = watch(vec![folder(d.path(), "")], 1);
        // Saved with a backup beside it: the old name is there again at once.
        std::fs::rename(p("notes.txt"), p("notes.bak")).unwrap();
        std::fs::write(p("notes.txt"), b"new text").unwrap();
        // Where case doesn't matter, the old name still finds the file.
        std::fs::rename(p("photo.png"), p("Photo.png")).unwrap();
        assert_eq!(rx.recv_timeout(QUIET), Err(mpsc::RecvTimeoutError::Timeout));
    }

    #[test]
    fn a_file_moved_in_after_a_known_one_left_is_new() {
        let (d, away) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        std::fs::write(d.path().join("old.png"), b"old").unwrap();
        std::fs::write(away.path().join("new.png"), b"new").unwrap();
        let (_w, rx, _) = watch(vec![folder(d.path(), "")], 1);
        std::fs::rename(d.path().join("old.png"), away.path().join("old.png")).unwrap();
        std::thread::sleep(Duration::from_millis(400));
        std::fs::rename(away.path().join("new.png"), d.path().join("new.png")).unwrap();
        assert_eq!(rx.recv_timeout(SOON).unwrap(), "new.png");
        assert!(rx.recv_timeout(QUIET).is_err());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_renamed_file_is_told_by_its_identity() {
        let d = tempfile::tempdir().unwrap();
        let (a, b) = (d.path().join("a"), d.path().join("b"));
        let meta = |p: &Path| std::fs::symlink_metadata(p).unwrap();
        std::fs::write(&a, b"1").unwrap();
        let mut k = Known::default();
        k.0.insert(a.clone(), Seen::new(file_id(&meta(&a))));
        assert!(!k.renamed(&a, &meta(&a)), "the name it is known by");
        std::fs::hard_link(&a, &b).unwrap();
        assert!(!k.renamed(&b, &meta(&b)), "a second name for it");
        std::fs::remove_file(&b).unwrap();
        std::fs::rename(&a, &b).unwrap();
        assert!(k.renamed(&b, &meta(&b)));
        // Another file took the old name.
        std::fs::write(&a, b"2").unwrap();
        k.0.get_mut(&a).unwrap().there(file_id(&meta(&a)));
        assert!(k.renamed(&b, &meta(&b)));
        k.0.get_mut(&a).unwrap().before.as_mut().unwrap().1 -= SAVE_WINDOW;
        assert!(!k.renamed(&b, &meta(&b)), "too long ago");
    }

    #[test]
    fn files_in_a_renamed_folder_are_not_new() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir(d.path().join("sub")).unwrap();
        std::fs::write(d.path().join("sub/deep.txt"), b"old").unwrap();
        let (_w, rx, _) = watch(vec![folder(d.path(), "")], 1);
        std::fs::write(d.path().join("sub/deep.txt"), b"edited").unwrap();
        std::fs::rename(d.path().join("sub"), d.path().join("renamed")).unwrap();
        std::thread::sleep(Duration::from_millis(400));
        std::fs::write(d.path().join("renamed/deep.txt"), b"edited again").unwrap();
        assert_eq!(rx.recv_timeout(QUIET), Err(mpsc::RecvTimeoutError::Timeout));
    }

    #[test]
    fn a_name_can_come_back() {
        let d = tempfile::tempdir().unwrap();
        let scan = d.path().join("scan.png");
        let (_w, rx, _) = watch(vec![folder(d.path(), "")], 1);
        for _ in 0..2 {
            std::fs::write(&scan, b"page").unwrap();
            assert_eq!(rx.recv_timeout(SOON).unwrap(), "scan.png");
            std::fs::remove_file(&scan).unwrap();
            std::thread::sleep(SAVE_WINDOW + Duration::from_millis(700));
        }
    }

    #[test]
    fn a_missing_folder_is_reported_and_picked_up_later() {
        let d = tempfile::tempdir().unwrap();
        let (there, usb) = (d.path().join("there"), d.path().join("usb"));
        std::fs::create_dir(&there).unwrap();
        let (w, rx, missing) = watch(vec![folder(&usb, ""), folder(&there, "")], 1);
        std::fs::write(there.join("a.png"), b"a").unwrap();
        assert_eq!(rx.recv_timeout(SOON).unwrap(), "a.png");
        assert_eq!(missing.recv_timeout(SOON).unwrap(), usb);
        // Plugged in with a file on it: only what comes after is new.
        let made = d.path().join("made");
        std::fs::create_dir(&made).unwrap();
        std::fs::write(made.join("old.png"), b"old").unwrap();
        std::fs::rename(&made, &usb).unwrap();
        wait_for(&w, 2);
        std::fs::write(usb.join("b.png"), b"b").unwrap();
        assert_eq!(rx.recv_timeout(SOON).unwrap(), "b.png");
        assert!(rx.recv_timeout(QUIET).is_err());
        assert!(missing.try_recv().is_err(), "reported once");
    }

    #[test]
    fn a_name_is_new_again_on_a_folder_that_was_emptied_elsewhere() {
        let d = tempfile::tempdir().unwrap();
        let (usb, away) = (d.path().join("usb"), d.path().join("away"));
        std::fs::create_dir(&usb).unwrap();
        for n in ["emptied.jpg", "kept.jpg"] {
            std::fs::write(usb.join(n), b"1").unwrap();
        }
        // Not its subfolders: Windows keeps a folder watched with those from being renamed.
        let (w, rx, _) = watch(vec![WatchFolder { recursive: false, ..folder(&usb, "") }], 1);
        std::fs::rename(&usb, &away).unwrap();
        wait_for(&w, 0);
        std::fs::remove_file(away.join("emptied.jpg")).unwrap();
        std::fs::rename(&away, &usb).unwrap();
        wait_for(&w, 1);
        std::fs::write(usb.join("kept.jpg"), b"edited").unwrap();
        std::fs::write(usb.join("emptied.jpg"), b"2").unwrap();
        assert_eq!(rx.recv_timeout(SOON).unwrap(), "emptied.jpg");
        assert!(rx.recv_timeout(QUIET).is_err());
    }
}
