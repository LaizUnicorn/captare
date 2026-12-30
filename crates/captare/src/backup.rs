//! Backups, as set in Settings → Backup (off until turned on).
//!
//! Two ways to keep them: archives (below), or a mirror of each file as rsync and rclone
//! keep one ([`crate::backup_mirror`]). They go to a folder or to any destination that takes
//! files. Where Captare can list and delete (S3, FTP, WebDAV…) it checks what arrived and
//! removes old backups; elsewhere it only uploads and keeps the link. Public hosts take
//! only encrypted backups.
//!
//! Each run packs what is chosen (screenshots, recordings, archives, the history and the
//! settings) into one archive, made and checked like the archives of old captures (same
//! format, compression and encryption), and keeps it in a folder or on a destination. Every
//! few runs it is a full backup; in between only the files changed since the last full one
//! go in ("Changes"), with the history and settings whole each time. Restoring needs the
//! last full backup and the newest one after it; both open in 7-Zip, tar or age outside
//! Captare too. Older backups beyond the number to keep are deleted, never one that a newer
//! backup still needs.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, SystemTime};

use anyhow::{anyhow, bail, Context as _, Result};
use captare_core::config::{ArchiveFormat, BackupMode, Config, Secrets};
use captare_core::history::History;
use captare_tools::archive::{self, Group, Lock, Member, Options};
use captare_upload::browse;
use captare_upload::UploadData;
use gpui::{App, AppContext as _};

use crate::i18n::tr;
use crate::state::AppState;
use crate::trail::{level, ms};

/// The start of every backup's name; the date and kind follow.
pub const PREFIX: &str = "Captare Backup ";
const FULL: &str = "Full";
const CHANGES: &str = "Changes";

static RUNNING: AtomicBool = AtomicBool::new(false);
/// Set to stop the running backup at the next file.
pub static CANCEL: AtomicBool = AtomicBool::new(false);

pub fn is_running() -> bool {
    RUNNING.load(Ordering::Relaxed)
}

/// What a run did.
#[derive(Debug, Default, Clone)]
pub struct Summary {
    pub name: String,
    /// Where it went, for display: the folder or the destination's name.
    pub place: String,
    pub full: bool,
    pub files: usize,
    pub bytes_in: u64,
    pub bytes_out: u64,
    /// Older backups deleted.
    pub removed: usize,
    /// The backup's link, on a destination that gives one and can't be browsed.
    pub link: Option<String>,
    /// A mirror run: `files` were new or changed; this many were already there.
    pub mirror: bool,
    pub unchanged: usize,
    /// When it was made (Unix seconds).
    pub at: i64,
}

/// How backups are locked: as archives are, when backups are to be encrypted.
pub fn lock(cfg: &Config, secrets: &Secrets) -> Result<Lock> {
    if !cfg.backup.encrypt {
        return Ok(Lock::None);
    }
    let mut c = cfg.clone();
    c.archive.encrypt = true;
    crate::archiving::lock(&c, secrets)
}

/// Note a backup made in the settings: when, and how many runs since the last full one.
pub fn record(c: &mut Config, s: &Summary) {
    c.backup.last_run = s.at;
    c.backup.last_failed = 0;
    if s.mirror {
        return;
    }
    if s.full {
        c.backup.last_full = s.at;
        c.backup.since_full = 0;
    } else {
        c.backup.since_full += 1;
    }
}

/// What a destination can do with backups.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reach {
    /// Lists, uploads into folders and deletes: what arrived is checked, old backups go.
    Browse,
    /// Only uploads: each backup's link is kept; old ones stay.
    UploadOnly,
}

/// A destination for backups: its id, name, what it can do, whether anyone with a link can
/// download from it, and whether it is set up.
#[derive(Debug, Clone)]
pub struct Target {
    pub id: String,
    pub name: String,
    pub reach: Reach,
    pub public: bool,
    pub configured: bool,
}

/// The service of an extra account (`ftp@Work` → `ftp`).
fn base(id: &str) -> &str {
    id.split_once('@').map_or(id, |(b, _)| b)
}

/// Destinations whose files only their owner reaches: storage, servers, cloud drives
/// (by their category), and a few more by name. Others, custom uploaders included (Captare
/// can't tell where they send files), count as public.
fn is_private(u: &dyn captare_upload::Uploader) -> bool {
    use captare_upload::Category::*;
    let id = u.id();
    if browse::supports_browse(&id) {
        return true;
    }
    let b = base(&id);
    if ["transfersh", "mediafire", "sendspace", "pomf"].contains(&b) {
        return false;
    }
    ["smb", "email", "box", "mega"].contains(&b) || matches!(u.category(), Storage | SelfHosted)
}

/// Destinations that take only pictures or videos, or push to devices: no place for backups.
const MEDIA_ONLY: &[&str] = &["youtube", "streamable", "immich", "imgfish", "pushbullet"];

/// Every destination that takes files, those that can browse first.
pub fn targets(registry: &captare_upload::Registry, config: &Config, secrets: &Secrets) -> Vec<Target> {
    let mut out: Vec<Target> = registry
        .all()
        .into_iter()
        .filter(|u| u.kinds().contains(&captare_upload::DataKind::File) && !u.is_url_sharing() && !MEDIA_ONLY.contains(&base(&u.id())))
        .map(|u| {
            let id = u.id();
            Target {
                reach: if browse::supports_browse(&id) { Reach::Browse } else { Reach::UploadOnly },
                public: !is_private(u.as_ref()),
                configured: u.is_configured(&config.uploader_options(&id), secrets),
                name: u.name(),
                id,
            }
        })
        .collect();
    out.sort_by_key(|t| (t.reach != Reach::Browse, t.public, t.name.to_lowercase()));
    out
}

/// The backup destination in the settings, if any.
pub fn target(cfg: &Config, env: &crate::archiving_remote::Env) -> Option<Target> {
    target_in(cfg, &env.registry, &env.secrets)
}

/// [`target`] from borrowed parts, for the Settings page (no copy of the settings per render).
pub fn target_in(cfg: &Config, registry: &captare_upload::Registry, secrets: &Secrets) -> Option<Target> {
    let id = cfg.backup.destination.as_deref()?;
    let found = targets(registry, cfg, secrets).into_iter().find(|t| t.id == id);
    // A destination that is gone (a removed custom uploader) is reported when used.
    Some(found.unwrap_or_else(|| Target { id: id.to_string(), name: id.to_string(), reach: Reach::UploadOnly, public: true, configured: false }))
}

/// Refuse what the settings can't do: a public host without encryption, a destination
/// that isn't set up.
pub fn check(cfg: &Config, env: &crate::archiving_remote::Env) -> Result<Option<Target>> {
    let Some(t) = target(cfg, env) else { return Ok(None) };
    if env.registry.get(&t.id).is_none() {
        bail!("{}", trf!("The backup destination {name} no longer exists; choose another in Settings → Backup", name = t.id));
    }
    if !t.configured {
        bail!("{}", trf!("Set up {name} in Destinations before backing up to it", name = t.name));
    }
    if t.public && !cfg.backup.encrypt {
        bail!("{}", trf!("Anyone with a link can download from {name}: turn on Encrypt Backups to back up there", name = t.name));
    }
    Ok(Some(t))
}

/// Whether the next backup is a full one.
pub fn next_is_full(b: &captare_core::config::BackupSettings) -> bool {
    b.last_full == 0 || b.full_every <= 1 || b.since_full + 1 >= b.full_every
}

/// What a chain of backups is of: the place, what is chosen and where it is, and whether it
/// is encrypted. Changes-only backups make sense only on top of a full backup of the same;
/// after any of this changes, the next backup is a full one.
pub fn chain_key(cfg: &Config) -> String {
    let b = &cfg.backup;
    let place = match &b.destination {
        None => format!("folder:{}", b.folder.display()),
        Some(id) => format!("{id}:{}", crate::archiving_remote::start_folder(id, &cfg.uploader_options(id))),
    };
    format!(
        "{place}|screenshots={}:{}|recordings={}:{}|archives={}|history={}|settings={}|encrypted={}",
        b.include_screenshots,
        cfg.output.screenshots_dir.display(),
        b.include_recordings,
        cfg.recording.output_dir.display(),
        b.include_archives,
        b.include_history,
        b.include_settings,
        b.encrypt
    ) + &cfg.output.second().map(|d| format!("|second={}", d.display())).unwrap_or_default()
}

/// Whether the next backup must be a full one: by the count, because the chain changed since
/// the last full one (`last_chain`, empty when none is known), or because no full backup is at
/// the place (`full_there`; `None` where that can't be seen).
fn must_be_full(b: &captare_core::config::BackupSettings, last_chain: &str, chain: &str, full_there: Option<bool>) -> bool {
    next_is_full(b) || last_chain != chain || full_there == Some(false)
}

/// A full backup's name.
fn is_full_name(name: &str) -> bool {
    name.starts_with(PREFIX) && is_archive_name(name) && name[PREFIX.len()..].contains(FULL)
}

/// Whether the backup folder holds a full backup; `None` when backups go to a destination.
fn full_in_folder(cfg: &Config) -> Option<bool> {
    if cfg.backup.destination.is_some() {
        return None;
    }
    Some(std::fs::read_dir(&cfg.backup.folder).is_ok_and(|rd| rd.flatten().any(|e| is_full_name(&e.file_name().to_string_lossy()))))
}

/// Whether the next archive backup is a full one, as far as can be told without a
/// destination: [`next_is_full`], or the place or what is chosen changed since the last full one.
pub fn needs_full(cfg: &Config) -> bool {
    must_be_full(&cfg.backup, &crate::backup_mirror::last_full_chain(), &chain_key(cfg), full_in_folder(cfg))
}

/// Whether a backup is due at `now` (Unix seconds): an hour after one that failed at the earliest.
pub fn is_due(b: &captare_core::config::BackupSettings, now: i64) -> bool {
    b.enabled && now - b.last_run >= b.interval.hours() * 3600 && !(0..3600).contains(&(now - b.last_failed))
}

/// An archive Captare made or a file it is making.
/// A backup Captare made, by its name.
pub fn is_backup_name(name: &str) -> bool {
    name.starts_with(PREFIX) && is_archive_name(name)
}

fn is_archive_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.ends_with(".age") || ArchiveFormat::from_file_name(&lower).is_some()
}

/// Not worth keeping: hidden, system clutter, unfinished.
fn is_junk(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    name.starts_with('.') || ["desktop.ini", "thumbs.db"].contains(&lower.as_str()) || lower.ends_with(".partial") || lower.ends_with(".tmp")
}

fn path_starts_with(path: &Path, prefix: &Path) -> bool {
    if prefix.as_os_str().is_empty() {
        return false;
    }
    #[cfg(windows)]
    {
        let mut p = path.components();
        for b in prefix.components() {
            let Some(a) = p.next() else { return false };
            if !a.as_os_str().to_string_lossy().eq_ignore_ascii_case(&b.as_os_str().to_string_lossy()) {
                return false;
            }
        }
        true
    }
    #[cfg(not(windows))]
    {
        path.starts_with(prefix)
    }
}

/// Add the files under `dir` to `out`, named `prefix/…` with `/` separators. `keep` says
/// which files go in; `skip` folders are left out (the backups themselves). When `skip_backups`
/// is true (the backup folder is an ancestor of `dir`), only backup archives and the mirror
/// subfolder are skipped instead of the entire capture folder.
fn walk(dir: &Path, prefix: &str, keep: &dyn Fn(&str, &std::fs::Metadata) -> bool, skip: (&[PathBuf], Option<&Path>), seen: &mut HashSet<PathBuf>, out: &mut Vec<Member>) {
    fn visit(dir: &Path, rel: &str, keep: &dyn Fn(&str, &std::fs::Metadata) -> bool, skip: (&[PathBuf], Option<&Path>), seen: &mut HashSet<PathBuf>, out: &mut Vec<Member>, depth: usize) {
        let (skip_dirs, skip_mirror) = skip;
        if depth > 16 || skip_dirs.iter().any(|s| path_starts_with(dir, s)) {
            return;
        }
        if skip_mirror.is_some_and(|m| path_starts_with(dir, m)) {
            return;
        }
        let Ok(rd) = std::fs::read_dir(dir) else {
            log::debug!("cannot read {} for the backup", dir.display());
            return;
        };
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            let Ok(meta) = e.metadata() else { continue };
            if is_junk(&name) || meta.file_type().is_symlink() {
                continue;
            }
            if skip_mirror.is_some() && meta.is_file() && is_backup_name(&name) {
                continue;
            }
            let path = e.path();
            let inner = format!("{rel}/{name}");
            if meta.is_dir() {
                visit(&path, &inner, keep, skip, seen, out, depth + 1);
            } else if meta.is_file() && keep(&name, &meta) && seen.insert(path.clone()) {
                out.push(Member { path, name: inner, size: meta.len(), modified: meta.modified().unwrap_or(SystemTime::UNIX_EPOCH), may_go: false });
            }
        }
    }
    visit(dir, prefix, keep, skip, seen, out, 0);
}

/// The files of a backup: changed since `since` (all when `None`) for captures and
/// thumbnails, and the history (copied into `work`) and settings whole.
pub(crate) fn collect(cfg: &Config, since: Option<SystemTime>, history: &Mutex<History>, work: &Path) -> Result<Vec<Member>> {
    let b = &cfg.backup;
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    // Never the backups themselves, nor what a run works with.
    let mirror_dir = if b.folder.as_os_str().is_empty() { None } else { Some(b.folder.join(crate::backup_mirror::FOLDER)) };
    let base_skip = vec![b.folder.clone(), work.to_path_buf(), crate::archiving::scratch_dir()];
    let work_skip = vec![work.to_path_buf(), crate::archiving::scratch_dir()];
    let skip_for = |dir: &Path| {
        if !b.folder.as_os_str().is_empty() && path_starts_with(dir, &b.folder) {
            (work_skip.as_slice(), mirror_dir.as_deref())
        } else {
            (base_skip.as_slice(), None)
        }
    };
    let newer = |m: &std::fs::Metadata| since.is_none_or(|s| m.modified().is_ok_and(|t| t > s));
    let second = cfg.output.second_dir.clone();
    for (on, dir, prefix) in [(b.include_screenshots, &cfg.output.screenshots_dir, "Screenshots"), (b.include_screenshots, &second, "Second Folder"), (b.include_recordings, &cfg.recording.output_dir, "Recordings")] {
        if (!on && !b.include_archives) || dir.as_os_str().is_empty() {
            continue;
        }
        // Archives go in when chosen; other files when their folder is.
        let keep = |name: &str, m: &std::fs::Metadata| if is_archive_name(name) { b.include_archives } else { on } && newer(m);
        let before = out.len();
        walk(dir, prefix, &keep, skip_for(dir), &mut seen, &mut out);
        log::debug!("backup: {} files from {} ({prefix})", out.len() - before, dir.display());
    }
    if b.include_history {
        let copy = work.join("history.sqlite3");
        let _ = std::fs::remove_file(&copy);
        history.lock().map_err(|_| anyhow!("the history database is unavailable"))?.copy_to(&copy).context("copying the history database")?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&copy, std::fs::Permissions::from_mode(0o600));
        }
        let meta = std::fs::metadata(&copy)?;
        out.push(Member { path: copy, name: "History/history.sqlite3".into(), size: meta.len(), modified: meta.modified().unwrap_or_else(|_| SystemTime::now()), may_go: false });
        let before = out.len();
        let thumbs = captare_core::paths::thumbnails_dir();
        walk(&thumbs, "History/thumbnails", &|_, m| newer(m), skip_for(&thumbs), &mut seen, &mut out);
        // Thumbnails come and go with the entries of the history while a backup runs.
        out[before..].iter_mut().for_each(|m| m.may_go = true);
    }
    if b.include_settings {
        let before = out.len();
        // On non-Windows, secrets.toml (and any secrets.toml.unreadable* copies) is plaintext:
        // leave it out unless the backup is encrypted.
        let keep_setting = |name: &str, _: &std::fs::Metadata| {
            let is_secrets = name.to_ascii_lowercase().starts_with("secrets.toml");
            !(is_secrets && !cfg!(windows) && !b.encrypt)
        };
        let cfg_dir = captare_core::paths::config_dir();
        walk(&cfg_dir, "Settings", &keep_setting, skip_for(&cfg_dir), &mut seen, &mut out);
        log::debug!("backup: {} settings files", out.len() - before);
    }
    Ok(out)
}

/// Why a backup has no files: nothing is chosen, or nothing changed since the last full one.
pub fn nothing_to_back_up(b: &captare_core::config::BackupSettings, full: bool) -> &'static str {
    let chosen = b.include_screenshots || b.include_recordings || b.include_archives || b.include_history || b.include_settings;
    if chosen && !full { tr("Nothing has changed since the last full backup") } else { tr("Nothing to back up: choose what to back up in Settings → Backup") }
}

/// Which backups to delete so that `keep` remain: never the newest full backup and those
/// after it (they need it). `names` are the backups there, in any order.
pub fn to_remove(names: &[String], keep: usize) -> Vec<String> {
    let mut all: Vec<&String> = names.iter().filter(|n| n.starts_with(PREFIX)).collect();
    // The date in the name sorts them oldest first.
    all.sort();
    let last_full = all.iter().rposition(|n| n[PREFIX.len()..].contains(FULL));
    let keep_from = all.len().saturating_sub(keep.max(1));
    let keep_from = last_full.map_or(keep_from, |f| keep_from.min(f));
    // The changes after an older full backup that stays need it: keep it too.
    let mut out: Vec<String> = all[..keep_from].iter().map(|s| (*s).clone()).collect();
    if let Some(first_kept) = all.get(keep_from)
        && !first_kept[PREFIX.len()..].contains(FULL)
        && let Some(base) = all[..keep_from].iter().rposition(|n| n[PREFIX.len()..].contains(FULL))
    {
        out.retain(|n| n != all[base]);
    }
    out
}

/// What the next backup would hold: whether it is a full one, and its files (name inside
/// the backup, size). Nothing is written but a copy of the history, removed again.
pub fn plan(cfg: &Config, history: &Mutex<History>) -> Result<(bool, Vec<(String, u64)>)> {
    let b = &cfg.backup;
    let full = needs_full(cfg);
    let since = (!full).then(|| SystemTime::UNIX_EPOCH + Duration::from_secs(b.last_full.max(0) as u64));
    let work = crate::archiving::scratch_dir().join("backup-plan");
    let _ = std::fs::remove_dir_all(&work);
    captare_core::fsutil::ensure_private_dir(&work)?;
    let members = collect(cfg, since, history, &work);
    let _ = std::fs::remove_dir_all(&work);
    Ok((full, members?.into_iter().map(|m| (m.name, m.size)).collect()))
}

/// A backup kept in the backup folder or on the destination.
#[derive(Debug, Clone, serde::Serialize)]
pub struct Kept {
    pub name: String,
    pub size: Option<u64>,
    /// When it was made (Unix seconds), from its name.
    pub made: Option<i64>,
    pub full: bool,
}

/// The backups in the backup folder or on the destination, oldest first, and where they are.
pub fn list(cfg: &Config, env: &crate::archiving_remote::Env) -> Result<(String, Vec<Kept>)> {
    let b = &cfg.backup;
    let (place, found): (String, Vec<(String, Option<u64>)>) = match &b.destination {
        None => {
            let names = match std::fs::read_dir(&b.folder) {
                Ok(rd) => rd.flatten().filter(|e| e.file_type().is_ok_and(|t| t.is_file())).map(|e| (e.file_name().to_string_lossy().to_string(), e.metadata().ok().map(|m| m.len()))).collect(),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
                Err(e) => return Err(e).with_context(|| format!("reading {}", b.folder.display())),
            };
            (b.folder.display().to_string(), names)
        }
        Some(id) => {
            let options = env.config.uploader_options(id);
            let folder = crate::archiving_remote::start_folder(id, &options);
            let listed = env.with(id, None, &CANCEL, |reg, ctx| browse::list(reg, id, ctx, &folder))?;
            (env.name(id), listed.into_iter().filter(|e| !e.is_dir).map(|e| (e.name, e.size)).collect())
        }
    };
    let mut out: Vec<Kept> = found
        .into_iter()
        .filter(|(n, _)| n.starts_with(PREFIX) && is_archive_name(n))
        .map(|(name, size)| {
            let rest = &name[PREFIX.len()..];
            let made = rest.get(..15).and_then(|d| chrono::NaiveDateTime::parse_from_str(d, "%Y-%m-%d %H%M").ok()).and_then(|d| d.and_local_timezone(chrono::Local).earliest()).map(|d| d.timestamp());
            Kept { full: rest.contains(FULL), name, size, made }
        })
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    log::debug!("{} backups in {place}", out.len());
    Ok((place, out))
}

/// Make a backup now. Blocking.
pub fn run_blocking(cfg: &Config, lock: Lock, history: &Mutex<History>, env: &crate::archiving_remote::Env, now: chrono::DateTime<chrono::Local>) -> Result<Summary> {
    run_blocking_with(cfg, lock, history, env, now, false)
}

/// The same; `resend_all` sends every file of a mirror backup again.
pub fn run_blocking_with(cfg: &Config, lock: Lock, history: &Mutex<History>, env: &crate::archiving_remote::Env, now: chrono::DateTime<chrono::Local>, resend_all: bool) -> Result<Summary> {
    let t = std::time::Instant::now();
    // Not while archiving or another backup runs in another Captare (the app or `captare backup`).
    let _lock = crate::archiving::lock_file().ok_or_else(|| anyhow!("{}", tr("Archiving or a backup is running in another Captare")))?;
    let target = check(cfg, env)?;
    if cfg.backup.mode == BackupMode::Mirror {
        return crate::backup_mirror::run(cfg, lock, history, env, target.as_ref(), now, resend_all);
    }
    let b = &cfg.backup;
    // Where a full backup can be seen, one must be there for changes to build on.
    let full_there = match (&b.destination, target.as_ref().map(|t| t.reach)) {
        (None, _) => full_in_folder(cfg),
        (Some(id), Some(Reach::Browse)) => {
            let folder = crate::archiving_remote::start_folder(id, &env.config.uploader_options(id));
            env.with(id, None, &CANCEL, |reg, ctx| browse::list(reg, id, ctx, &folder)).ok().map(|l| l.iter().any(|e| !e.is_dir && is_full_name(&e.name)))
        }
        _ => None,
    };
    let chain = chain_key(cfg);
    let full = must_be_full(b, &crate::backup_mirror::last_full_chain(), &chain, full_there);
    if full && !next_is_full(b) {
        log::info!("this backup is a full one: the place or what is backed up changed since the last full one, or that one isn't there");
    }
    let since = (!full).then(|| SystemTime::UNIX_EPOCH + Duration::from_secs(b.last_full.max(0) as u64));
    // In the folder only the holder of the lock uses: closing the Archive window or
    // starting the app removes everything else in the scratch folder.
    let work = crate::archiving::work_dir().join("backup");
    let _ = std::fs::remove_dir_all(&work);
    captare_core::fsutil::ensure_private_dir(&work)?;
    // The copy of the history and the packed backup go also when the run fails.
    struct Remove(PathBuf);
    impl Drop for Remove {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let _remove = Remove(work.clone());
    let members = collect(cfg, since, history, &work)?;
    if members.is_empty() {
        bail!("{}", nothing_to_back_up(b, full));
    }
    let backup_rows = backup_file_rows(history, &members);
    let stem = format!("{PREFIX}{} {}", now.format("%Y-%m-%d %H%M"), if full { FULL } else { CHANGES });
    let opts = Options { format: cfg.archive.format, level: cfg.archive.level, lock };
    let mut s = Summary { full, at: now.timestamp(), files: members.len(), bytes_in: members.iter().map(|m| m.size).sum(), ..Default::default() };
    log::info!("backing up {} files ({} bytes), {}, to {}", s.files, s.bytes_in, if full { "full" } else { "changes since the last full backup" }, b.destination.as_deref().unwrap_or(&b.folder.display().to_string()));
    match (&b.destination, target.as_ref().map(|t| t.reach)) {
        (Some(id), Some(Reach::UploadOnly)) => {
            let out = work.join("out");
            captare_core::fsutil::ensure_private_dir(&out)?;
            let made = archive::make(&Group { dir: out, stem: stem.clone(), members, folder: None }, &opts, &CANCEL)?;
            let name = made.path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
            let data = UploadData::File { path: made.path.clone(), name: name.clone(), mime: "application/octet-stream".into() };
            let r = env.with(id, None, &CANCEL, |reg, ctx| captare_upload::upload(reg, id, ctx, &data)).context("uploading the backup")?;
            browse::queue_updated_secrets(r.updated_secrets.clone());
            // The link is how to find it again: kept in the history.
            let mut e = captare_core::history::HistoryEntry::new(captare_core::history::EntryKind::File, name.clone());
            e.url = r.url.clone();
            e.deletion_url = r.deletion_url.clone();
            e.host = Some(r.host.clone());
            e.size = Some(made.size);
            e.remote_name = r.remote_name.clone();
            e.uploader = Some(r.uploader.clone()).filter(|u| !u.is_empty());
            e.handle = captare_upload::remote::Remote::handle_json(&r.handle);
            e.tags = Some("backup".into());
            match history.lock() {
                Ok(h) => {
                    if let Err(e) = h.add(&e) {
                        log::log!(level(log::Level::Warn), "the backup {name} is on {id} but not in the history: {e:#}");
                    }
                }
                Err(_) => log::log!(level(log::Level::Warn), "the backup {name} is on {id} but the history is unavailable"),
            }
            let _ = std::fs::remove_file(&made.path);
            log::debug!("{name} uploaded to {id}, which keeps every backup ({} ms)", ms(t));
            s.name = name;
            s.bytes_out = made.size;
            s.place = env.name(id);
            s.link = r.url;
        }
        (None, _) => {
            std::fs::create_dir_all(&b.folder).with_context(|| format!("creating {}", b.folder.display()))?;
            let made = archive::make(&Group { dir: b.folder.clone(), stem, members, folder: None }, &opts, &CANCEL)?;
            crate::integrity::record_file(history, &cfg.integrity, &made.path);
            record_backup_rows(history, &backup_rows, &made.path, None);
            s.name = made.path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
            s.bytes_out = made.size;
            s.place = b.folder.display().to_string();
            let names: Vec<String> = std::fs::read_dir(&b.folder)?.flatten().map(|e| e.file_name().to_string_lossy().to_string()).filter(|n| is_archive_name(n)).collect();
            for old in to_remove(&names, b.keep as usize) {
                let old_path = b.folder.join(&old);
                match std::fs::remove_file(&old_path) {
                    Ok(()) => {
                        if let Ok(h) = history.lock() {
                            let _ = h.forget_backup_source(&old_path);
                        }
                        log::info!("removed the old backup {old}");
                        s.removed += 1;
                    }
                    Err(e) => log::log!(level(log::Level::Warn), "cannot remove the old backup {old}: {e}"),
                }
            }
            crate::history_sources::invalidate();
        }
        (Some(id), _) => {
            let out = work.join("out");
            captare_core::fsutil::ensure_private_dir(&out)?;
            let made = archive::make(&Group { dir: out, stem: stem.clone(), members, folder: None }, &opts, &CANCEL)?;
            let options = env.config.uploader_options(id);
            let folder = crate::archiving_remote::start_folder(id, &options);
            let listed = env.with(id, None, &CANCEL, |reg, ctx| browse::list(reg, id, ctx, &folder))?;
            let taken: HashSet<String> = listed.iter().map(|e| e.name.to_lowercase()).collect();
            let name = archive::free_file_name(&stem, &archive::extension(&opts), |n| taken.contains(&n.to_lowercase()));
            let up_opts = browse::upload_options(id, &options, &folder).ok_or_else(|| anyhow!("this destination can't upload into a chosen folder"))?;
            let data = UploadData::File { path: made.path.clone(), name: name.clone(), mime: "application/octet-stream".into() };
            env.with(id, Some(&up_opts), &CANCEL, |reg, ctx| captare_upload::upload(reg, id, ctx, &data)).context("uploading the backup")?;
            let listed = env.with(id, None, &CANCEL, |reg, ctx| browse::list(reg, id, ctx, &folder))?;
            let up = listed.iter().find(|e| !e.is_dir && e.name == name).ok_or_else(|| anyhow!("the uploaded backup {name} isn't on the destination"))?;
            if up.size.is_some_and(|n| n != made.size) {
                bail!("the uploaded backup {name} has the wrong size");
            }
            // Older backups go below: without a size to compare, it is read back first.
            if up.size.is_none() {
                crate::archiving_remote::same_there(env, id, up, &made.path, &work, &CANCEL).context("checking the uploaded backup")?;
            }
            log::debug!("{name} is on {id} ({} ms)", ms(t));
            let remote_info = captare_core::history::RemoteArchive { dest: id.clone(), path: up.path.clone(), size: Some(made.size) };
            let display_path = PathBuf::from(format!("{}/{}", env.name(id), name));
            record_backup_rows(history, &backup_rows, &display_path, Some(remote_info));
            let _ = std::fs::remove_file(&made.path);
            s.name = name;
            s.bytes_out = made.size;
            s.place = env.name(id);
            let names: Vec<String> = listed.iter().filter(|e| !e.is_dir && is_archive_name(&e.name)).map(|e| e.name.clone()).collect();
            for old in to_remove(&names, b.keep as usize) {
                let Some(e) = listed.iter().find(|e| e.name == old) else { continue };
                match env.with(id, None, &CANCEL, |reg, ctx| browse::delete(reg, id, ctx, &e.path)) {
                    Ok(()) => {
                        if let Ok(h) = history.lock() {
                            let _ = h.forget_backup_source(&PathBuf::from(format!("{}/{old}", env.name(id))));
                        }
                        log::info!("removed the old backup {old} from {id}");
                        s.removed += 1;
                    }
                    Err(e) => log::log!(level(log::Level::Warn), "cannot remove the old backup {old} from {id}: {e:#}"),
                }
            }
            crate::history_sources::invalidate();
        }
    }
    if full && let Err(e) = crate::backup_mirror::set_last_full_chain(chain) {
        // The next backup is then a full one again: more to send, nothing lost.
        log::log!(level(log::Level::Warn), "cannot note what the full backup {} holds: {e:#}", s.name);
    }
    log::info!("backup {} made in {}: {} files, {} → {} bytes, {} old backups removed ({} ms)", s.name, s.place, s.files, s.bytes_in, s.bytes_out, s.removed, ms(t));
    Ok(s)
}

/// Snapshot capture-folder members and their matching History ids before packing a backup.
fn backup_file_rows(history: &Mutex<History>, members: &[Member]) -> Vec<captare_core::history::BackupFile> {
    let Ok(h) = history.lock() else { return Vec::new() };
    let mut rows = Vec::new();
    for m in members {
        if !crate::history_sources::is_backup_capture_member(&m.name) {
            continue;
        }
        let ids = h.ids_for_file(&m.path).unwrap_or_default();
        if ids.is_empty() {
            continue;
        }
        let base = captare_core::history::BackupFile {
            id: 0,
            source: PathBuf::new(),
            member: m.name.clone(),
            kind: crate::archiving::kind_of(&m.name),
            size: m.size,
            modified: m.modified.into(),
            history_id: None,
            remote: None,
            mirror: false,
        };
        for id in ids {
            rows.push(captare_core::history::BackupFile { history_id: Some(id), ..base.clone() });
        }
    }
    rows
}

fn record_backup_rows(history: &Mutex<History>, rows: &[captare_core::history::BackupFile], source: &Path, remote: Option<captare_core::history::RemoteArchive>) {
    if rows.is_empty() {
        return;
    }
    let stamped: Vec<_> = rows
        .iter()
        .map(|r| captare_core::history::BackupFile { source: source.to_path_buf(), remote: remote.clone(), ..r.clone() })
        .collect();
    if let Ok(h) = history.lock()
        && let Err(e) = h.add_backup_files(&stamped)
    {
        log::warn!("cannot index backup {}: {e:#}", source.display());
    }
}

/// Back up in the background. `manual` runs report success too; automatic ones only problems.
pub fn run(manual: bool, cx: &mut App) {
    if is_running() || crate::archiving::is_running() {
        log::info!("backup not started: {}", if is_running() { "one is running" } else { "archiving is running; tried again later" });
        if manual {
            crate::pipeline::notify_text(tr("Backup"), if is_running() { tr("A backup is already running") } else { tr("Archiving is running; back up when it is done") }, cx);
        }
        return;
    }
    let cfg = AppState::config(cx).clone();
    let lock = match lock(&cfg, &AppState::get(cx).secrets) {
        Ok(l) => l,
        Err(e) => {
            if !manual {
                let now = chrono::Local::now().timestamp();
                AppState::update_config(cx, |c| c.backup.last_failed = now);
            }
            crate::pipeline::error(tr("Backup"), &e, cx);
            return;
        }
    };
    struct RunningGuard;
    impl Drop for RunningGuard {
        fn drop(&mut self) {
            if std::thread::panicking() {
                RUNNING.store(false, Ordering::SeqCst);
            }
        }
    }
    RUNNING.store(true, Ordering::SeqCst);
    CANCEL.store(false, Ordering::SeqCst);
    cx.refresh_windows();
    let history = AppState::get(cx).history.clone();
    let env = crate::archiving_remote::Env { registry: AppState::get(cx).registry.clone(), config: cfg.clone(), secrets: AppState::get(cx).secrets.clone() };
    log::info!("{} backup started", if manual { "a" } else { "the scheduled" });
    cx.spawn(async move |cx| {
        let r = cx
            .background_spawn(async move {
                let _guard = RunningGuard;
                run_blocking(&cfg, lock, &history, &env, chrono::Local::now())
            })
            .await;
        cx.update(|cx| {
            RUNNING.store(false, Ordering::SeqCst);
            crate::ui::tools_remote::save_secrets(captare_upload::browse::take_updated_secrets(), cx);
            match r {
                Ok(s) => {
                    AppState::update_config(cx, |c| record(c, &s));
                    if manual {
                        use crate::ui::widgets::human_size;
                        let body = if s.mirror {
                            trf!("{files} new or changed files copied to {place}, {unchanged} already there", files = s.files, place = s.place, unchanged = s.unchanged)
                        } else {
                            trf!("{name} in {place}: {files} files, {before} → {after}", name = s.name, place = s.place, files = s.files, before = human_size(s.bytes_in), after = human_size(s.bytes_out))
                        };
                        crate::pipeline::notify_text(tr("Backup Made"), body, cx);
                    }
                }
                Err(e) => {
                    // Tried again at the next check, not at once.
                    let now = chrono::Local::now().timestamp();
                    AppState::update_config(cx, |c| c.backup.last_failed = now);
                    log::error!("the backup failed: {e:#}");
                    crate::pipeline::error(tr("Backup"), &e, cx);
                }
            }
            cx.refresh_windows();
        });
    })
    .detach();
}

/// The schedule: checks every ten minutes, a few minutes after start, whether a backup is
/// due while backups are on.
pub fn start(cx: &mut App) {
    cx.spawn(async move |cx| {
        cx.background_executor().timer(Duration::from_secs(3 * 60)).await;
        loop {
            let due = cx.update(|cx| is_due(&AppState::config(cx).backup, chrono::Local::now().timestamp()) && !is_running());
            if due {
                log::debug!("a scheduled backup is due");
                cx.update(|cx| run(false, cx));
            }
            cx.background_executor().timer(Duration::from_secs(10 * 60)).await;
        }
    })
    .detach();
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn n(s: &str) -> String {
        format!("{PREFIX}{s}.7z")
    }

    #[test]
    fn old_backups_go_but_not_one_still_needed() {
        let names = vec![n("2026-01-01 1200 Full"), n("2026-01-02 1200 Changes"), n("2026-01-03 1200 Changes"), n("2026-01-04 1200 Full"), n("2026-01-05 1200 Changes"), "notes.txt".into()];
        assert_eq!(to_remove(&names, 2), vec![n("2026-01-01 1200 Full"), n("2026-01-02 1200 Changes"), n("2026-01-03 1200 Changes")]);
        // Keeping three would leave changes without their full backup: it stays.
        assert_eq!(to_remove(&names, 3), vec![n("2026-01-02 1200 Changes")]);
        // The newest full backup is never removed, even with "keep 1".
        assert_eq!(to_remove(&names, 1), vec![n("2026-01-01 1200 Full"), n("2026-01-02 1200 Changes"), n("2026-01-03 1200 Changes")]);
        assert!(to_remove(&names, 10).is_empty());
    }

    #[test]
    fn a_new_place_or_choice_starts_a_full_backup() {
        let mut cfg = Config::default();
        (cfg.backup.last_full, cfg.backup.since_full, cfg.backup.full_every) = (1, 1, 7);
        let chain = chain_key(&cfg);
        assert!(!must_be_full(&cfg.backup, &chain, &chain, None) && !must_be_full(&cfg.backup, &chain, &chain, Some(true)));
        // The full backup is gone from the place, or none is known.
        assert!(must_be_full(&cfg.backup, &chain, &chain, Some(false)));
        assert!(must_be_full(&cfg.backup, "", &chain, None));
        let changed = |f: &dyn Fn(&mut Config)| {
            let mut c = cfg.clone();
            f(&mut c);
            must_be_full(&c.backup, &chain, &chain_key(&c), None)
        };
        assert!(changed(&|c| c.backup.folder = c.backup.folder.join("elsewhere")));
        assert!(changed(&|c| c.backup.destination = Some("shared_folder".into())));
        assert!(changed(&|c| c.backup.include_recordings = !c.backup.include_recordings));
        assert!(changed(&|c| c.output.screenshots_dir = c.output.screenshots_dir.join("other")));
        assert!(changed(&|c| c.backup.encrypt = !c.backup.encrypt));
        // How often, or how many to keep, doesn't.
        assert!(!changed(&|c| c.backup.keep += 1));
        assert!(is_full_name(&n("2026-01-01 1200 Full")) && !is_full_name(&n("2026-01-01 1200 Changes")) && !is_full_name("Full.7z"));
    }

    #[test]
    fn an_empty_backup_says_why() {
        let mut b = captare_core::config::BackupSettings::default();
        (b.include_history, b.include_settings) = (false, false);
        assert_eq!(nothing_to_back_up(&b, false), "Nothing has changed since the last full backup");
        assert!(nothing_to_back_up(&b, true).starts_with("Nothing to back up"));
        (b.include_screenshots, b.include_recordings, b.include_archives) = (false, false, false);
        assert!(nothing_to_back_up(&b, false).starts_with("Nothing to back up"));
    }

    #[test]
    fn schedule() {
        let mut b = captare_core::config::BackupSettings::default();
        assert!(!is_due(&b, 1_000_000) && next_is_full(&b));
        b.enabled = true;
        b.last_run = 1_000_000;
        assert!(!is_due(&b, 1_000_000 + 23 * 3600) && is_due(&b, 1_000_000 + 24 * 3600));
        // That one failed: tried again in an hour, and the last backup is still the one made.
        b.last_failed = 1_000_000 + 24 * 3600;
        assert!(!is_due(&b, b.last_failed) && !is_due(&b, b.last_failed + 3599) && is_due(&b, b.last_failed + 3600));
        let mut c = Config { backup: b.clone(), ..Config::default() };
        record(&mut c, &Summary { at: 1_000_000 + 25 * 3600, ..Summary::default() });
        assert_eq!((c.backup.last_run, c.backup.last_failed), (1_000_000 + 25 * 3600, 0));
        (b.last_full, b.since_full, b.full_every) = (1, 5, 7);
        assert!(!next_is_full(&b));
        b.since_full = 6;
        assert!(next_is_full(&b));
    }

    /// Full, then changes only, to a folder and to a shared-folder destination; the old
    /// ones go as set.
    /// Backups take one lock per computer: tests that make them take turns.
    pub(crate) static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

    #[test]
    fn backs_up_to_a_folder_and_a_destination() {
        let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
        let t = tempfile::tempdir().unwrap();
        let shots = t.path().join("shots");
        std::fs::create_dir_all(&shots).unwrap();
        std::fs::write(shots.join("a.png"), "first").unwrap();
        let old = SystemTime::now() - Duration::from_secs(3600);
        std::fs::File::options().write(true).open(shots.join("a.png")).unwrap().set_modified(old).unwrap();
        let mut cfg = Config::default();
        cfg.output.screenshots_dir = shots.clone();
        cfg.recording.output_dir = shots.clone();
        cfg.archive.format = ArchiveFormat::Zip;
        (cfg.backup.include_settings, cfg.backup.keep, cfg.backup.full_every) = (false, 2, 3);
        cfg.backup.folder = t.path().join("backups");
        std::fs::create_dir_all(t.path().join("share")).unwrap();
        let mut o = toml::Table::new();
        o.insert("directory".into(), toml::Value::String(t.path().join("share").to_str().unwrap().into()));
        cfg.uploaders.insert("shared_folder".into(), o);
        let h = Mutex::new(History::open_in_memory().unwrap());
        let members = |p: &Path| {
            let mut v = Vec::new();
            archive::read(p, &mut |name, _| {
                // Not the thumbnails the computer running the test happens to have.
                if !name.starts_with("History/thumbnails/") {
                    v.push(name.to_string());
                }
                Ok(true)
            })
            .unwrap();
            v.sort();
            v
        };
        for dest in [None, Some("shared_folder".to_string())] {
            cfg.backup.destination = dest.clone();
            (cfg.backup.last_full, cfg.backup.since_full) = (0, 0);
            let place = if dest.is_some() { t.path().join("share") } else { cfg.backup.folder.clone() };
            let mut made = Vec::new();
            for minute in 0..4i64 {
                let env = crate::archiving_remote::Env { registry: std::sync::Arc::new(captare_upload::Registry::new(vec![])), config: cfg.clone(), secrets: Secrets::default() };
                let at = chrono::Local::now() - chrono::Duration::minutes(30 - minute);
                if minute == 1 {
                    std::fs::write(shots.join("b.png"), "second").unwrap();
                }
                let s = run_blocking(&cfg, Lock::None, &h, &env, at).unwrap();
                assert!(place.join(&s.name).exists(), "{dest:?} {}", s.name);
                made.push((s.name.clone(), members(&place.join(&s.name))));
                cfg.backup.last_run = s.at;
                if s.full {
                    (cfg.backup.last_full, cfg.backup.since_full) = (s.at, 0);
                } else {
                    cfg.backup.since_full += 1;
                }
            }
            assert!(made[0].0.ends_with("Full.zip") && made[1].0.ends_with("Changes.zip") && made[3].0.ends_with("Full.zip"), "{made:?}");
            assert_eq!(made[0].1, ["History/history.sqlite3", "Screenshots/a.png"]);
            // Only the new file and the history.
            assert_eq!(made[1].1, ["History/history.sqlite3", "Screenshots/b.png"]);
            // Keep 2: the newest two, and the full backup the older of them needs.
            let mut left: Vec<String> = std::fs::read_dir(&place).unwrap().flatten().map(|e| e.file_name().to_string_lossy().to_string()).filter(|n| n.starts_with(PREFIX)).collect();
            left.sort();
            assert_eq!(left, [made[0].0.clone(), made[2].0.clone(), made[3].0.clone()]);
            let _ = std::fs::remove_file(shots.join("b.png"));
        }
    }

    #[test]
    fn collects_what_is_chosen() {
        let t = tempfile::tempdir().unwrap();
        let shots = t.path().join("shots");
        std::fs::create_dir_all(shots.join("2026-01")).unwrap();
        for f in ["2026-01/a.png", "b.png", "2025-12.7z", ".hidden", "c.png.partial"] {
            std::fs::write(shots.join(f), "x").unwrap();
        }
        let mut cfg = Config::default();
        cfg.output.screenshots_dir = shots.clone();
        cfg.recording.output_dir = shots.clone();
        cfg.backup.folder = shots.join("backups");
        (cfg.backup.include_history, cfg.backup.include_settings) = (false, false);
        std::fs::create_dir_all(&cfg.backup.folder).unwrap();
        std::fs::write(cfg.backup.folder.join(n("2026-01-01 1200 Full")), "x").unwrap();
        let h = Mutex::new(History::open_in_memory().unwrap());
        let work = t.path().join("work");
        std::fs::create_dir_all(&work).unwrap();
        let names = |cfg: &Config| {
            let mut v: Vec<String> = collect(cfg, None, &h, &work).unwrap().into_iter().map(|m| m.name).collect();
            v.sort();
            v
        };
        // The same folder twice counts once; no backups, hidden or unfinished files.
        assert_eq!(names(&cfg), ["Screenshots/2025-12.7z", "Screenshots/2026-01/a.png", "Screenshots/b.png"]);
        cfg.backup.include_archives = false;
        assert_eq!(names(&cfg), ["Screenshots/2026-01/a.png", "Screenshots/b.png"]);
        (cfg.backup.include_archives, cfg.backup.include_screenshots, cfg.backup.include_recordings) = (true, false, false);
        assert_eq!(names(&cfg), ["Screenshots/2025-12.7z"]);
        cfg.backup.include_history = true;
        assert!(names(&cfg).contains(&"History/history.sqlite3".to_string()));
        // Only thumbnails may be missing by the time they are packed.
        assert!(collect(&cfg, None, &h, &work).unwrap().iter().all(|m| m.may_go == m.name.starts_with("History/thumbnails/")));
        // Changes only: nothing is newer than now.
        assert!(collect(&cfg, Some(SystemTime::now() + Duration::from_secs(60)), &h, &work).unwrap().iter().all(|m| m.name.starts_with("History/")));
    }

    #[test]
    fn backup_folder_as_ancestor_still_collects_captures() {
        let t = tempfile::tempdir().unwrap();
        let backups = t.path().join("Captare");
        let shots = backups.join("Screenshots");
        let mirror = backups.join(crate::backup_mirror::FOLDER);
        std::fs::create_dir_all(&shots).unwrap();
        std::fs::create_dir_all(&mirror).unwrap();
        std::fs::write(shots.join("keep.png"), "k").unwrap();
        std::fs::write(shots.join(n("2026-01-01 1200 Full")), "skip").unwrap();
        std::fs::write(mirror.join("mirrored.png"), "skip").unwrap();
        let mut cfg = Config::default();
        cfg.output.screenshots_dir = shots;
        cfg.recording.output_dir = PathBuf::new();
        cfg.backup.folder = backups;
        (cfg.backup.include_history, cfg.backup.include_settings, cfg.backup.include_archives) = (false, false, false);
        let h = Mutex::new(History::open_in_memory().unwrap());
        let work = t.path().join("work");
        std::fs::create_dir_all(&work).unwrap();
        let names: Vec<String> = collect(&cfg, None, &h, &work).unwrap().into_iter().map(|m| m.name).collect();
        assert_eq!(names, ["Screenshots/keep.png"]);
    }
}
