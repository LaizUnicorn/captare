//! Archiving old captures: the daily run, "Archive Now", and what the viewer needs.
//! The work itself is in [`captare_tools::archive`].

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use anyhow::{bail, Result};
use captare_core::config::{ArchiveEncryption, Config, Secrets};
use captare_core::history::{ArchivedFile, EntryKind, History};
use captare_tools::archive::{self, Group, KeyKind, Lock, Options, SecretString, Unlock};
use gpui::{App, AppContext as _};

use crate::i18n::tr;
use crate::state::AppState;
use crate::trail::{level, ms};

/// Secret key of the archive password.
pub const PASSWORD_KEY: &str = "archive.password";

/// One run at a time in this process; [`lock_file`] keeps other processes out.
static RUNNING: AtomicBool = AtomicBool::new(false);
/// Set to stop the running archive at the next file.
pub static CANCEL: AtomicBool = AtomicBool::new(false);

/// Something has been archived (kept so menus needn't ask the database on every frame).
static HAS_ARCHIVES: AtomicBool = AtomicBool::new(false);

pub fn has_archives() -> bool {
    HAS_ARCHIVES.load(Ordering::Relaxed)
}

pub fn set_has_archives() {
    HAS_ARCHIVES.store(true, Ordering::Relaxed);
}

pub fn is_running() -> bool {
    RUNNING.load(Ordering::Relaxed)
}

/// What a run did.
#[derive(Debug, Default, Clone)]
pub struct Summary {
    pub archives: usize,
    pub files: usize,
    /// Files changed after they were packed (left in place).
    pub kept: usize,
    /// Files that are in an archive but couldn't be deleted (tried again on the next run).
    pub not_deleted: usize,
    /// Files on destinations too large to be archived there.
    pub too_large: usize,
    pub bytes_in: u64,
    pub bytes_out: u64,
    pub errors: Vec<String>,
    /// Archives were locked to classic keys although post-quantum was chosen.
    pub classic_fallback: bool,
}

/// Folders that hold captures, per the settings.
pub fn roots(cfg: &Config) -> Vec<PathBuf> {
    let mut r = Vec::new();
    if cfg.archive.include_screenshots {
        r.push(cfg.output.screenshots_dir.clone());
        r.extend(cfg.output.second());
    }
    if cfg.archive.include_recordings {
        r.push(cfg.recording.output_dir.clone());
    }
    r
}

/// How archives are locked with these settings.
pub fn lock(cfg: &Config, secrets: &Secrets) -> Result<Lock> {
    let a = &cfg.archive;
    if !a.encrypt {
        return Ok(Lock::None);
    }
    Ok(match a.encryption {
        ArchiveEncryption::Password => match secrets.get(PASSWORD_KEY).filter(|p| !p.is_empty()) {
            Some(p) => Lock::Password(SecretString::from(p.to_string())),
            None => bail!("{}", tr("Archive encryption needs a password; set one in Settings → Archive")),
        },
        ArchiveEncryption::PostQuantum | ArchiveEncryption::Classic => {
            if a.public_keys.iter().all(|k| k.trim().is_empty()) {
                bail!("{}", tr("Archive encryption needs a public key; add or create one in Settings → Archive"));
            }
            let preferred = if a.encryption == ArchiveEncryption::Classic { KeyKind::Classic } else { KeyKind::PostQuantum };
            // With the private key file set, new archives are decrypted and checked in full.
            Lock::Keys { keys: a.public_keys.clone(), preferred, key_file: a.key_file.clone() }
        }
    })
}

/// The kind of a file, from its extension.
pub fn kind_of(name: &str) -> EntryKind {
    let ext = name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default();
    match ext.as_str() {
        // APNG too: animated recordings (GIF, APNG, WebP) are images in History.
        "png" | "apng" | "jpg" | "jpeg" | "webp" | "gif" | "bmp" | "tif" | "tiff" | "ico" | "avif" | "jxl" => EntryKind::Image,
        "mp4" | "webm" | "mkv" | "mov" | "avi" | "m4v" => EntryKind::Video,
        "txt" | "md" | "log" | "json" | "csv" => EntryKind::Text,
        _ => EntryKind::File,
    }
}

/// Archive everything old enough, here and on the chosen destinations (`remote`; `None`
/// skips them). Blocking; `history` gets a record of every packed file.
pub fn run_blocking(cfg: &Config, lock: Lock, history: &Mutex<History>, remote: Option<&crate::archiving_remote::Env>, progress: &dyn Fn(&str)) -> Summary {
    let mut s = Summary::default();
    let t = std::time::Instant::now();
    // Where files went must outlive this run, or nothing would find them again.
    if history.lock().map_or(true, |h| h.is_temporary()) {
        log::log!(level(log::Level::Error), "nothing is archived: the history database can't be opened, so nothing would know where the files went");
        s.errors.push(tr("Nothing was archived: the history database can't be opened, so there would be no record of where the files went").to_string());
        return s;
    }
    if RUNNING.swap(true, Ordering::SeqCst) {
        log::log!(level(log::Level::Error), "nothing is archived: archiving is already running");
        s.errors.push(tr("Archiving is already running").to_string());
        return s;
    }
    struct Done;
    impl Drop for Done {
        fn drop(&mut self) {
            RUNNING.store(false, Ordering::SeqCst);
            CANCEL.store(false, Ordering::SeqCst);
        }
    }
    let _done = Done;
    let Some(_lock) = lock_file() else {
        log::log!(level(log::Level::Error), "nothing is archived: archiving is running in another Captare");
        s.errors.push(tr("Archiving is running in another Captare").to_string());
        return s;
    };
    let roots = roots(cfg);
    archive::remove_leftovers(&roots);
    let groups = match plan(&roots, cfg.archive.older_than_days, history) {
        Ok(g) => g,
        Err(e) => {
            log::log!(level(log::Level::Error), "nothing is archived: the files in History can't be looked up: {e:#}");
            s.errors.push(format!("{e:#}"));
            return s;
        }
    };
    log::info!(
        "archiving captures older than {} days as {:?}, level {:?}, {}: {} archive(s) to make from {}; destinations: {}",
        cfg.archive.older_than_days,
        cfg.archive.format,
        cfg.archive.level,
        match &lock {
            Lock::None => "not encrypted".to_string(),
            Lock::Password(_) => "with a password".to_string(),
            Lock::Keys { keys, preferred, .. } => format!("locked to {} key(s), {preferred:?} preferred", keys.len()),
        },
        groups.len(),
        if roots.is_empty() { "no folder".to_string() } else { roots.iter().map(|r| r.display().to_string()).collect::<Vec<_>>().join(", ") },
        match remote {
            None => "left out".to_string(),
            Some(_) if cfg.archive.destinations.is_empty() => "none".to_string(),
            Some(_) => cfg.archive.destinations.join(", "),
        }
    );
    let opts = Options { format: cfg.archive.format, level: cfg.archive.level, lock };
    let password = match &opts.lock {
        Lock::Password(p) => Some(p.clone()),
        _ => remote.and_then(|e| e.secrets.get(PASSWORD_KEY)).map(|p| SecretString::from(p.to_string())),
    };
    let opener = Opener { unlock: Unlock { password, key_file: cfg.archive.key_file.clone() }, scratch: work_dir().join("check") };
    let known = match archived_before(history, None) {
        Ok(k) => k,
        Err(e) => {
            log::log!(level(log::Level::Error), "nothing is archived: earlier archives can't be looked up: {e:#}");
            s.errors.push(format!("{e:#}"));
            return s;
        }
    };
    for g in groups {
        if CANCEL.load(Ordering::Relaxed) {
            log::info!("archiving was cancelled before {}", g.stem);
            s.errors.push(tr("Cancelled").to_string());
            break;
        }
        progress(&g.stem);
        archive_group(g, &opts, &known, &opener, cfg.archive.encryption == ArchiveEncryption::PostQuantum, history, &cfg.integrity, &mut s);
    }
    let _ = std::fs::remove_dir_all(&opener.scratch);
    if let Some(env) = remote {
        for id in &cfg.archive.destinations {
            if CANCEL.load(Ordering::Relaxed) {
                break;
            }
            crate::archiving_remote::run_destination(env, id, &opts, history, &CANCEL, progress, &mut s);
        }
    }
    log::info!(
        "archiving ended after {} ms: {} files into {} archives, {} → {} bytes; {} changed and kept, {} not deleted, {} too large, {} error(s){}",
        ms(t),
        s.files,
        s.archives,
        s.bytes_in,
        s.bytes_out,
        s.kept,
        s.not_deleted,
        s.too_large,
        s.errors.len(),
        if s.classic_fallback { "; locked with classic keys, no post-quantum key is set" } else { "" }
    );
    s
}

/// How a path is compared with the paths History has: Windows paths ignore case and take
/// either slash.
fn path_key(p: &Path) -> String {
    let s = p.to_string_lossy();
    if cfg!(windows) { s.replace('/', "\\").to_lowercase() } else { s.into_owned() }
}

/// The archives to make on this computer: only of files in History. Anything else in the
/// capture folders (the Desktop, say) is never touched.
pub fn plan(roots: &[PathBuf], older_than_days: u32, history: &Mutex<History>) -> Result<Vec<Group>> {
    let known: HashSet<String> = history.lock().map_err(|_| anyhow::anyhow!("the history database is unavailable"))?.file_paths()?.iter().map(|p| path_key(p)).collect();
    log::debug!("{} files in History can be archived", known.len());
    Ok(archive::plan_known(roots, older_than_days, &|p| known.contains(&path_key(p))))
}

/// Files already in archives by name, size and date (ms), with their archives.
pub type ArchivedBefore = HashMap<(String, u64, i64), Vec<ArchivedFile>>;

/// What earlier runs archived on this computer, or on the destination `dest`.
pub fn archived_before(history: &Mutex<History>, dest: Option<&str>) -> Result<ArchivedBefore> {
    let files = history.lock().map_err(|_| anyhow::anyhow!("the history database is unavailable"))?.archived_files(None)?;
    let mut out = ArchivedBefore::new();
    for f in files.into_iter().filter(|f| f.remote.as_ref().map(|r| r.dest.as_str()) == dest) {
        out.entry((f.member.clone(), f.size, f.modified.timestamp_millis())).or_default().push(f);
    }
    Ok(out)
}

/// Opens earlier archives, to see whether they really hold a file.
struct Opener {
    unlock: Unlock,
    /// For decrypted copies.
    scratch: PathBuf,
}

/// Whether an earlier archive has a file.
#[derive(Clone, Copy, PartialEq)]
enum Before {
    /// Not, or in a damaged one.
    No,
    Yes,
    /// It should, but the archive can't be opened here to make sure.
    Locked,
}

/// Look for a group's files in the archives made for it before, and compare them.
fn archived_already(g: &Group, known: &ArchivedBefore, opener: &Opener) -> (Vec<Before>, HashMap<usize, archive::Hashed>) {
    let mut archives: BTreeMap<&Path, Vec<usize>> = BTreeMap::new();
    let mut verified = HashMap::new();
    for (i, m) in g.members.iter().enumerate() {
        let date = chrono::DateTime::<chrono::Local>::from(m.modified).timestamp_millis();
        for f in known.get(&(m.name.clone(), m.size, date)).into_iter().flatten() {
            let name = f.archive.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            if f.archive.parent() == Some(g.dir.as_path()) && archive::is_named_for(&name, &g.stem) && f.archive.is_file() {
                archives.entry(&f.archive).or_default().push(i);
            }
        }
    }
    let mut out = vec![Before::No; g.members.len()];
    for (path, mut files) in archives {
        // One file can be recorded for several History entries.
        files.dedup();
        let members: Vec<_> = files.iter().map(|&i| &g.members[i]).collect();
        match archive::holds_with_hashes(path, &members, &opener.unlock, &opener.scratch) {
            Ok(held) => files.iter().zip(held).for_each(|(&i, h)| {
                if let Some(h) = h {
                    out[i] = Before::Yes;
                    verified.insert(i, h);
                }
            }),
            Err(e) if archive::locked_out(&e).is_some() => {
                log::warn!("{} files stay beside {}, which can't be opened to check them: {e:#}", files.len(), path.display());
                files.iter().for_each(|&i| {
                    if out[i] == Before::No {
                        out[i] = Before::Locked;
                    }
                });
            }
            Err(e) => log::warn!("{} can't be read; its files that are still here are packed again: {e:#}", path.display()),
        }
    }
    (out, verified)
}

/// Archive one group on this computer. Files an earlier run archived but couldn't delete
/// are only deleted, not packed again.
#[allow(clippy::too_many_arguments)]
fn archive_group(mut g: Group, opts: &Options, known: &ArchivedBefore, opener: &Opener, want_pq: bool, history: &Mutex<History>, integrity: &captare_core::integrity::Integrity, s: &mut Summary) {
    let (before, verified) = archived_already(&g, known, opener);
    let (mut again, mut again_hashes, mut new) = (Vec::new(), Vec::new(), Vec::new());
    for ((i, m), b) in std::mem::take(&mut g.members).into_iter().enumerate().zip(before) {
        match b {
            Before::Yes => {
                again.push(m);
                if let Some(h) = verified.get(&i) {
                    again_hashes.push(h.clone());
                }
            }
            Before::No => new.push(m),
            Before::Locked => s.not_deleted += 1,
        }
    }
    let count = |s: &mut Summary, r: archive::Removed| {
        s.files += r.files;
        s.kept += r.kept;
        s.not_deleted += r.failed;
    };
    if !again.is_empty() {
        log::info!("{}: {} files are in an archive already; only deleting them", g.stem, again.len());
        count(s, archive::remove_originals(&Group { members: again, ..g.clone() }, &again_hashes));
    }
    if new.is_empty() {
        return;
    }
    g.members = new;
    let t = std::time::Instant::now();
    let made = match archive::make(&g, opts, &CANCEL) {
        Ok(a) => a,
        Err(e) => {
            log::error!("archiving {}: {e:#}", g.dir.join(&g.stem).display());
            s.errors.push(format!("{}: {e:#}", g.stem));
            return;
        }
    };
    if want_pq && made.key_kind == Some(KeyKind::Classic) {
        s.classic_fallback = true;
    }
    // Record where every file went before the originals go.
    let recorded = (|| -> anyhow::Result<()> {
        let h = history.lock().map_err(|_| anyhow::anyhow!("the history database is unavailable"))?;
        let mut rows = Vec::with_capacity(g.members.len());
        for m in &g.members {
            let ids = h.ids_for_file(&m.path)?;
            let base = ArchivedFile {
                id: 0,
                archive: made.path.clone(),
                member: m.name.clone(),
                kind: kind_of(&m.name),
                size: m.size,
                modified: m.modified.into(),
                history_id: None,
                remote: None,
            };
            if ids.is_empty() {
                rows.push(base);
            } else {
                rows.extend(ids.into_iter().map(|id| ArchivedFile { history_id: Some(id), ..base.clone() }));
            }
        }
        h.add_archived(&rows)?;
        Ok(())
    })();
    if let Err(e) = recorded {
        // Nothing would find the files in it: keep the originals, and not the archive
        // (the next run makes it again).
        log::error!("recording {}: {e:#}", made.path.display());
        s.errors.push(format!("{}: {e:#}", g.stem));
        if let Err(e) = std::fs::remove_file(&made.path) {
            log::log!(level(log::Level::Warn), "the unrecorded archive {} is still there: {e}", made.path.display());
        }
        return;
    }
    HAS_ARCHIVES.store(true, Ordering::Relaxed);
    // Its hash, while it's fresh in the disk cache: tells later whether it's still whole.
    crate::integrity::record_file(history, integrity, &made.path);
    count(s, archive::remove_originals(&g, &made.hashes));
    s.archives += 1;
    s.bytes_in += g.bytes();
    s.bytes_out += made.size;
    log::info!("archived {} files into {}: {} → {} bytes in {} ms", g.members.len(), made.path.display(), g.bytes(), made.size, ms(t));
}

/// An exclusive lock shared by the app, `captare archive` and backups, held while it lives.
pub(crate) fn lock_file() -> Option<std::fs::File> {
    let file = captare_core::paths::data_dir().join("archive.lock");
    let failed = |e: &dyn std::fmt::Display| log::debug!("cannot lock {}: {e}", file.display());
    captare_core::fsutil::ensure_private_dir(&captare_core::paths::data_dir()).map_err(|e| failed(&e)).ok()?;
    let f = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(&file).map_err(|e| failed(&e)).ok()?;
    f.try_lock().map_err(|e| failed(&e)).ok()?;
    Some(f)
}

/// Run in the background and report in a notification. `manual` runs report even when
/// there was nothing to do.
pub fn run(manual: bool, cx: &mut App) {
    if crate::backup::is_running() {
        log::info!("archiving not started: a backup is running; tried again later");
        if manual {
            crate::pipeline::notify_text(tr("Archive"), tr("A backup is running; archive when it is done"), cx);
        }
        return;
    }
    if is_running() {
        log::info!("archiving not started: it is already running");
        if manual {
            crate::pipeline::notify_text(tr("Archive"), tr("Archiving is already running"), cx);
        }
        return;
    }
    let cfg = AppState::config(cx).clone();
    let lock = match lock(&cfg, &AppState::get(cx).secrets) {
        Ok(l) => l,
        Err(e) => {
            crate::pipeline::error(tr("Archive"), &e, cx);
            return;
        }
    };
    let history = AppState::get(cx).history.clone();
    let env = crate::archiving_remote::Env { registry: AppState::get(cx).registry.clone(), config: cfg.clone(), secrets: AppState::get(cx).secrets.clone() };
    // The run marks itself as running once it starts: then show its Cancel button.
    cx.spawn(async move |cx| {
        cx.background_executor().timer(Duration::from_millis(300)).await;
        cx.update(|cx| cx.refresh_windows());
    })
    .detach();
    cx.spawn(async move |cx| {
        let s = cx.background_spawn(async move { run_blocking(&cfg, lock, &history, Some(&env), &|_| {}) }).await;
        cx.update(|cx| {
            cx.refresh_windows();
            crate::ui::tools_remote::save_secrets(captare_upload::browse::take_updated_secrets(), cx);
            report(&s, manual, cx);
            crate::ui::history_window::refresh(cx);
            crate::ui::archive_window::refresh(cx);
        });
    })
    .detach();
}

fn report(s: &Summary, manual: bool, cx: &App) {
    use crate::ui::widgets::human_size;
    let mut notes = Vec::new();
    if s.kept > 0 {
        notes.push(trn!("{n} file changed since it was packed and was kept", "{n} files changed since they were packed and were kept", s.kept));
    }
    if s.not_deleted > 0 {
        notes.push(trf!("{count} archived files couldn't be deleted; Captare tries again on the next run", count = s.not_deleted));
    }
    if s.too_large > 0 {
        notes.push(trn!("{n} file is too large to archive on its destination", "{n} files are too large to archive on their destination", s.too_large));
    }
    if s.classic_fallback {
        notes.push(tr("Locked with classic keys: no post-quantum key is set").to_string());
    }
    notes.extend(s.errors.iter().cloned());
    if s.archives > 0 {
        let body = trf!(
            "Files: {files}, archives: {archives}, {before} → {after}",
            files = s.files,
            archives = s.archives,
            before = human_size(s.bytes_in),
            after = human_size(s.bytes_out)
        );
        notes.insert(0, body);
        crate::pipeline::notify_text(tr("Old captures archived"), notes.join("\n"), cx);
    } else if !s.errors.is_empty() {
        // Each is in the log already.
        crate::pipeline::show_error(tr("Archive"), &anyhow::anyhow!("{}", notes.join("\n")), cx);
    } else if manual {
        if notes.is_empty() {
            notes.push(tr("Nothing is old enough to archive").to_string());
        }
        crate::pipeline::notify_text(tr("Archive"), notes.join("\n"), cx);
    }
}

/// The daily run: once a day while archiving is on, a few minutes after start.
pub fn start(cx: &mut App) {
    let history = AppState::get(cx).history.clone();
    let roots = roots(AppState::config(cx));
    // Runs once the windows are closed, so no player has a file open any more.
    cx.on_app_quit(|cx| {
        let places = crate::opened_copies::places(AppState::config(cx));
        async move { clean_scratch(&places) }
    })
    .detach();
    let places = crate::opened_copies::places(AppState::config(cx));
    cx.spawn(async move |cx| {
        let (any, edited) = cx
            .background_spawn(async move {
                clean_scratch(&places);
                let edited = crate::opened_copies::take_moved();
                // Left when Captare was closed while archiving: what it worked with, and plain
                // archives it was locking. Not while `captare archive` runs.
                if let Some(_lock) = lock_file() {
                    let _ = std::fs::remove_dir_all(work_dir());
                    archive::remove_leftovers(&roots);
                }
                let files = history.lock().map_err(|_| anyhow::anyhow!("the history database is unavailable")).and_then(|h| Ok(h.archived_files(None)?));
                let any = match files {
                    Ok(f) => !f.is_empty(),
                    Err(e) => {
                        log::warn!("cannot tell whether there are archives: {e:#}");
                        false
                    }
                };
                (any, edited)
            })
            .await;
        cx.update(|cx| crate::opened_copies::tell(edited, cx));
        HAS_ARCHIVES.store(any, Ordering::Relaxed);
        if any {
            cx.update(|cx| cx.refresh_windows());
        }
        cx.background_executor().timer(Duration::from_secs(5 * 60)).await;
        loop {
            let due = cx.update(|cx| {
                let a = &AppState::config(cx).archive;
                let today = chrono::Local::now().format("%Y-%m-%d").to_string();
                (a.enabled && a.last_run != today && !is_running() && !crate::backup::is_running()).then_some(today)
            });
            if let Some(today) = due {
                log::debug!("the daily archiving is due");
                cx.update(|cx| {
                    AppState::update_config(cx, |c| c.archive.last_run = today);
                    run(false, cx);
                });
            }
            cx.background_executor().timer(Duration::from_secs(30 * 60)).await;
        }
    })
    .detach();
}

/// Private folder for files taken out of archives to open, and decrypted copies. Not in the
/// runtime folder: on Linux that is kept in memory, and videos and archives are large.
pub fn scratch_dir() -> PathBuf {
    captare_core::paths::cache_dir().join("run").join("archive-view")
}

/// The start of the name of a `captare archive extract` folder in [`scratch_dir`].
pub const CLI_SCRATCH: &str = "cli-";

/// What a run works with; only for the one holding [`lock_file`].
pub fn work_dir() -> PathBuf {
    scratch_dir().join("work")
}

/// Remove what the viewers took out, at the start and the end of the app. Copies that were
/// changed in another program are moved to one of the folders `edited_to` first.
fn clean_scratch(edited_to: &[PathBuf]) {
    let stay = crate::opened_copies::keep_edited(edited_to);
    clean(&scratch_dir(), &|p| p == work_dir() || stay.contains(p));
}

/// The archive viewer was closed: remove what it took out, but not the files `opened` in other
/// programs (by id) and the archives downloaded from destinations.
pub fn clean_viewed(opened: &HashSet<i64>) {
    let dir = scratch_dir();
    let files = dir.join("open");
    let keep = opened
        .iter()
        .map(|id| files.join(id.to_string()))
        .chain(["remote", "links", "thumbs"].map(|d| dir.join(d)))
        .chain([work_dir()])
        .collect::<HashSet<_>>();
    // Preserve folders extracted by History (`open/a-*`, `open/bk-*`), running scans (`list-*`),
    // backup planning (`backup-plan`), and CLI runs (`cli-*`).
    let is_history = |p: &Path| {
        p.parent() == Some(files.as_path())
            && p.file_name().is_some_and(|n| {
                let s = n.to_string_lossy();
                s.starts_with("a-") || s.starts_with("bk-")
            })
    };
    let active_scratch = |p: &Path| {
        p.parent() == Some(dir.as_path())
            && p.file_name().is_some_and(|n| {
                let s = n.to_string_lossy();
                s.starts_with(CLI_SCRATCH) || s.starts_with("list-") || s == "backup-plan"
            })
    };
    clean(&dir, &|p| keep.contains(p) || is_history(p) || active_scratch(p));
}

fn clean(dir: &Path, keep: &dyn Fn(&Path) -> bool) {
    match empty(dir, keep) {
        0 => {}
        n => log::warn!("{n} files taken out of archives are still in {}: another program uses them", dir.display()),
    }
}

/// Remove everything in `dir` that can be, except what to `keep`; how many files are left.
fn empty(dir: &Path, keep: &dyn Fn(&Path) -> bool) -> usize {
    let mut left = 0;
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = e.path();
        if keep(&path) {
            continue;
        }
        if e.file_type().is_ok_and(|t| t.is_dir()) {
            left += empty(&path, keep);
            // Stays when something in it does.
            let _ = std::fs::remove_dir(&path);
        } else if std::fs::remove_file(&path).is_err() {
            left += 1;
        }
    }
    left
}

/// The archives in numbers: those on this computer and on destinations, encrypted or not.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct ArchiveStats {
    pub archives: u64,
    pub files: u64,
    /// What the files took before packing.
    pub bytes: u64,
    /// What the archives take, where it is known.
    pub packed: u64,
    pub encrypted: u64,
    pub on_destinations: u64,
    /// Archives on this computer that are gone (moved or deleted).
    pub missing: u64,
}

impl ArchiveStats {
    /// `None` when nothing was archived. Reads the headers of the archives on this computer
    /// to tell which are encrypted; those on destinations by their name (`.age`).
    pub fn of(list: &[captare_core::history::ArchiveSummary]) -> Option<ArchiveStats> {
        if list.is_empty() {
            return None;
        }
        let t = std::time::Instant::now();
        let mut s = ArchiveStats::default();
        for a in list {
            s.archives += 1;
            s.files += a.files;
            s.bytes += a.bytes;
            match &a.remote {
                Some(r) => {
                    s.on_destinations += 1;
                    s.packed += r.size.unwrap_or(0);
                    if r.path.to_ascii_lowercase().ends_with(".age") || a.archive.to_string_lossy().to_ascii_lowercase().ends_with(".age") {
                        s.encrypted += 1;
                    }
                }
                None => match std::fs::metadata(&a.archive) {
                    Ok(m) => {
                        s.packed += m.len();
                        match captare_tools::archive::locked(&a.archive) {
                            Ok(captare_tools::archive::Locked::No) => {}
                            Ok(_) => s.encrypted += 1,
                            Err(e) => log::debug!("cannot tell whether {} is encrypted: {e:#}", a.archive.display()),
                        }
                    }
                    Err(_) => s.missing += 1,
                },
            }
        }
        log::debug!("archive statistics: {s:?} ({} ms)", t.elapsed().as_millis());
        Some(s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use captare_core::config::{ArchiveFormat, ArchiveLevel};
    use std::time::SystemTime;

    fn old_file(path: &Path, data: &[u8], modified: SystemTime) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, data).unwrap();
        std::fs::File::options().write(true).open(path).unwrap().set_modified(modified).unwrap();
    }

    /// Put `path` in History, as if Captare had saved it.
    fn remember(path: &Path, history: &Mutex<History>) {
        let h = history.lock().unwrap();
        if h.ids_for_file(path).unwrap().is_empty() {
            let mut e = captare_core::history::HistoryEntry::new(EntryKind::Image, path.file_name().unwrap().to_string_lossy());
            e.file_path = Some(path.to_path_buf());
            h.add(&e).unwrap();
        }
    }

    /// Every file under `dir` in History.
    fn remember_all(dir: &Path, history: &Mutex<History>) {
        for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            if e.file_type().unwrap().is_dir() {
                remember_all(&e.path(), history);
            } else {
                remember(&e.path(), history);
            }
        }
    }

    fn opts() -> Options {
        Options { format: ArchiveFormat::Zip, level: ArchiveLevel::Fast, lock: Lock::None }
    }

    /// Archive everything old under `root`, as a run does.
    fn run_in(root: &Path, history: &Mutex<History>) -> Summary {
        run_with(root, &opts(), &Unlock::default(), history)
    }

    fn run_with(root: &Path, opts: &Options, unlock: &Unlock, history: &Mutex<History>) -> Summary {
        let mut s = Summary::default();
        let known = archived_before(history, None).unwrap();
        remember_all(root, history);
        for g in plan(&[root.to_path_buf()], 90, history).unwrap() {
            let opener = Opener { unlock: unlock.clone(), scratch: root.join(".scratch") };
            archive_group(g, opts, &known, &opener, false, history, &Default::default(), &mut s);
        }
        s
    }

    fn archives(root: &Path) -> Vec<String> {
        let mut v: Vec<_> = std::fs::read_dir(root).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).filter(|n| n.ends_with(".zip")).collect();
        v.sort();
        v
    }

    #[test]
    fn only_files_in_history_are_archived() {
        let dir = tempfile::tempdir().unwrap();
        let history = Mutex::new(History::open_in_memory().unwrap());
        let old = SystemTime::now() - Duration::from_secs(400 * 86_400);
        let (shot, other, alone) = (dir.path().join("2020-01/shot.png"), dir.path().join("2020-01/notes.txt"), dir.path().join("Stuff/photo.jpg"));
        for p in [&shot, &other, &alone] {
            old_file(p, b"old", old);
        }
        remember(&shot, &history);
        let groups = plan(&[dir.path().to_path_buf()], 90, &history).unwrap();
        // The folder isn't packed whole: it holds a file that isn't Captare's.
        assert_eq!(groups.len(), 1);
        assert!(groups[0].folder.is_none() && groups[0].dir == dir.path().join("2020-01"));
        let mut s = Summary::default();
        let opener = Opener { unlock: Unlock::default(), scratch: dir.path().join(".scratch") };
        for g in groups {
            archive_group(g, &opts(), &ArchivedBefore::new(), &opener, false, &history, &Default::default(), &mut s);
        }
        assert_eq!((s.archives, s.files), (1, 1));
        assert!(!shot.exists() && other.exists() && alone.exists());
        assert!(!dir.path().join("Stuff").read_dir().unwrap().any(|e| e.unwrap().file_name().to_string_lossy().ends_with(".zip")));
    }

    #[test]
    fn a_temporary_history_keeps_the_originals() {
        let dir = tempfile::tempdir().unwrap();
        let shot = dir.path().join("2020-01/a.png");
        old_file(&shot, b"a", SystemTime::now() - Duration::from_secs(400 * 86_400));
        let mut cfg = Config::default();
        cfg.output.screenshots_dir = dir.path().to_path_buf();
        cfg.archive.include_recordings = false;
        let s = run_blocking(&cfg, Lock::None, &Mutex::new(History::open_in_memory().unwrap()), None, &|_| {});
        assert_eq!((s.archives, s.errors.len()), (0, 1));
        assert!(shot.exists());
    }

    #[test]
    fn files_that_could_not_be_deleted_are_not_packed_again() {
        let dir = tempfile::tempdir().unwrap();
        let history = Mutex::new(History::open_in_memory().unwrap());
        let old = SystemTime::now() - Duration::from_secs(400 * 86_400);
        let (a, b) = (dir.path().join("2020-01/a.png"), dir.path().join("2020-01/b.png"));
        old_file(&a, b"first", old);
        old_file(&b, b"second", old);
        let s = run_in(dir.path(), &history);
        assert_eq!((s.archives, s.files), (1, 2));
        // As if a.png had stayed: only the delete is done again.
        old_file(&a, b"first", old);
        let s = run_in(dir.path(), &history);
        assert_eq!((s.archives, s.files), (0, 1));
        assert!(!a.exists() && !a.parent().unwrap().exists());
        assert_eq!(archives(dir.path()), ["2020-01.zip"]);
        // Another file of that name is packed.
        old_file(&a, b"other", old - Duration::from_secs(60));
        let s = run_in(dir.path(), &history);
        assert_eq!((s.archives, s.files), (1, 1));
        assert_eq!(archives(dir.path()), ["2020-01 (2).zip", "2020-01.zip"]);
        // The archive is gone or damaged: packed again rather than deleted.
        old_file(&b, b"second", old);
        std::fs::write(dir.path().join("2020-01.zip"), b"damaged").unwrap();
        let s = run_in(dir.path(), &history);
        assert_eq!((s.archives, s.files), (1, 1));
        assert_eq!(archives(dir.path()).len(), 3);
    }

    #[test]
    fn originals_are_not_deleted_for_a_damaged_archive() {
        let old = SystemTime::now() - Duration::from_secs(400 * 86_400);
        for format in ArchiveFormat::ALL {
            let dir = tempfile::tempdir().unwrap();
            let history = Mutex::new(History::open_in_memory().unwrap());
            let opts = Options { format, ..opts() };
            let a = dir.path().join("2020-01/a.png");
            // Doesn't get smaller, so that half of the archive isn't the whole file.
            let mut n = 1u32;
            let data: Vec<u8> = std::iter::repeat_with(|| { n = n.wrapping_mul(1_664_525).wrapping_add(1_013_904_223); (n >> 24) as u8 }).take(100_000).collect();
            old_file(&a, &data, old);
            let run = || run_with(dir.path(), &opts, &Unlock::default(), &history);
            assert_eq!(run().archives, 1);
            let archive = dir.path().join(format!("2020-01.{}", format.extension()));
            let len = std::fs::metadata(&archive).unwrap().len();
            std::fs::File::options().write(true).open(&archive).unwrap().set_len(len / 2).unwrap();
            // Put back from a backup.
            old_file(&a, &data, old);
            let s = run();
            assert_eq!((s.archives, s.files), (1, 1), "{format:?}");
            // Another file that only looks the same isn't in the archive.
            old_file(&a, &vec![7; data.len()], old);
            assert_eq!(run().archives, 1, "{format:?}");
        }
    }

    #[test]
    fn originals_stay_while_their_archive_cannot_be_opened() {
        let dir = tempfile::tempdir().unwrap();
        let history = Mutex::new(History::open_in_memory().unwrap());
        let old = SystemTime::now() - Duration::from_secs(400 * 86_400);
        let pair = archive::keys::KeyPair::generate(KeyKind::PostQuantum);
        let a = dir.path().join("2020-01/a.png");
        for format in [ArchiveFormat::SevenZ, ArchiveFormat::TarZst] {
            let opts = Options { format, level: ArchiveLevel::Fast, lock: Lock::Keys { keys: vec![pair.public.clone()], preferred: KeyKind::PostQuantum, key_file: None } };
            old_file(&a, format.extension().as_bytes(), old);
            assert_eq!(run_with(dir.path(), &opts, &Unlock::default(), &history).archives, 1);
            old_file(&a, format.extension().as_bytes(), old);
            // Neither deleted unseen nor packed again on every run.
            let s = run_with(dir.path(), &opts, &Unlock::default(), &history);
            assert_eq!((s.archives, s.files, s.not_deleted), (0, 0, 1), "{format:?}");
            assert!(a.exists());
            let key_file = dir.path().join(".key");
            std::fs::write(&key_file, pair.identity_file_text()).unwrap();
            let s = run_with(dir.path(), &opts, &Unlock { password: None, key_file: Some(key_file) }, &history);
            assert_eq!((s.archives, s.files, s.not_deleted), (0, 1, 0), "{format:?}");
        }
    }

    #[test]
    fn files_taken_out_are_removed_but_not_those_in_use() {
        assert!(scratch_dir().starts_with(captare_core::paths::cache_dir()));
        let t = tempfile::tempdir().unwrap();
        let p = |n: &str| t.path().join(n);
        for n in ["work/files/a.png", "open/1/a.png", "open/2/b.png", "copy.7z"] {
            std::fs::create_dir_all(p(n).parent().unwrap()).unwrap();
            std::fs::write(p(n), b"x").unwrap();
        }
        assert_eq!(empty(t.path(), &|d| d == p("work") || d == p("open/2")), 0);
        assert!(p("work/files/a.png").exists() && p("open/2/b.png").exists());
        assert!(!p("open/1").exists() && !p("copy.7z").exists());
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt as _;
            std::fs::write(p("later.png"), b"x").unwrap();
            let _held = std::fs::OpenOptions::new().read(true).share_mode(1).open(p("open/2/b.png")).unwrap();
            assert_eq!(empty(t.path(), &|_| false), 1);
            assert!(p("open/2/b.png").exists() && !p("work").exists() && !p("later.png").exists());
        }
    }

    #[cfg(windows)]
    #[test]
    fn a_file_in_use_is_counted_as_not_deleted() {
        use std::os::windows::fs::OpenOptionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let history = Mutex::new(History::open_in_memory().unwrap());
        let a = dir.path().join("2020-01/a.png");
        old_file(&a, b"first", SystemTime::now() - Duration::from_secs(400 * 86_400));
        // Others may read it, not delete it.
        let held = std::fs::OpenOptions::new().read(true).share_mode(1).open(&a).unwrap();
        for archives in [1, 0, 0] {
            let s = run_in(dir.path(), &history);
            assert_eq!((s.archives, s.not_deleted, s.kept), (archives, 1, 0));
        }
        drop(held);
        assert_eq!(run_in(dir.path(), &history).files, 1);
        assert!(!a.exists());
    }
}
