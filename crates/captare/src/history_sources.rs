//! Shared resolution, extraction, thumbnails, and scanning for History entries backed by
//! archives or backups (Full/Changes archives and mirror copies).
//!
//! Live files in Captare's directories always win. When an entry's original file isn't on
//! disk, History looks it up here (first `archive_files`, then `backup_files`), extracts or
//! decrypts it on demand into Captare's private scratch folder, and caches thumbnails so
//! previews, lightbox viewing, Open, Edit, Pin, and Reupload work normally.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

use anyhow::Result;
use captare_core::config::{ArchiveFormat, Config};
use captare_core::history::{ArchivedFile, BackupFile, EntryKind, History, HistoryEntry, RemoteArchive};
use captare_tools::archive::{self, SecretString, Unlock};
use chrono::{DateTime, Local};
use gpui::{App, AppContext as _};

use crate::i18n::tr;
use crate::state::AppState;

/// Maximum directory recursion depth when scanning archives and backups.
const MAX_DEPTH: usize = 16;
/// Capture prefixes inside backups (matches [`crate::backup::collect`]).
const BACKUP_CAPTURE_PREFIXES: [&str; 3] = ["Screenshots/", "Second Folder/", "Recordings/"];

/// What kind of stored source backs a History entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoredKind {
    Archive,
    Backup,
    BackupMirror,
}

impl StoredKind {
    pub fn badge(self) -> &'static str {
        match self {
            StoredKind::Archive => tr("Archived"),
            StoredKind::Backup => tr("In Backup"),
            StoredKind::BackupMirror => tr("Backup Mirror"),
        }
    }
}

/// Where a History entry's file lives when it isn't at its original `file_path`.
#[derive(Debug, Clone, PartialEq)]
pub enum StoredSource {
    Archive(ArchivedFile),
    Backup(BackupFile),
}

impl StoredSource {
    pub fn stored_kind(&self) -> StoredKind {
        match self {
            StoredSource::Archive(_) => StoredKind::Archive,
            StoredSource::Backup(b) if b.mirror => StoredKind::BackupMirror,
            StoredSource::Backup(_) => StoredKind::Backup,
        }
    }

    pub fn entry_kind(&self) -> EntryKind {
        match self {
            StoredSource::Archive(a) => a.kind,
            StoredSource::Backup(b) => b.kind,
        }
    }

    /// Path of the archive file (or mirror file) on disk, or its display name when remote.
    pub fn container_path(&self) -> &Path {
        match self {
            StoredSource::Archive(a) => &a.archive,
            StoredSource::Backup(b) => &b.source,
        }
    }

    pub fn remote(&self) -> Option<&RemoteArchive> {
        match self {
            StoredSource::Archive(a) => a.remote.as_ref(),
            StoredSource::Backup(b) => b.remote.as_ref(),
        }
    }

    pub fn is_remote(&self) -> bool {
        self.remote().is_some()
    }

    /// Whether the backing archive or mirror file can be reached right now.
    pub fn reachable(&self) -> bool {
        self.is_remote() || self.container_path().exists()
    }

    /// Whether this source is a local plain mirror file that can be read directly without
    /// extracting or decrypting.
    pub fn direct_local_path(&self) -> Option<PathBuf> {
        match self {
            StoredSource::Backup(b) if b.mirror && b.remote.is_none() && !archive::is_single_file(&b.source) && b.source.exists() => Some(b.source.clone()),
            _ => None,
        }
    }

    /// Short human-readable container name (e.g. `2026-11.7z` or `Captare Backup ... Full.7z`).
    pub fn label(&self) -> String {
        let p = self.container_path();
        let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        if let Some(r) = self.remote() {
            format!("{name} ({})", r.dest)
        } else {
            match p.parent().and_then(|d| d.file_name()) {
                Some(parent) => format!("{} / {name}", parent.to_string_lossy()),
                None => name,
            }
        }
    }

    /// Cache key for extracted files and thumbnails (unique to both row id and source path/member
    /// so a re-indexed row or in-memory DB never collides with an earlier cached file).
    pub fn cache_key(&self) -> String {
        let (prefix, id, member) = match self {
            StoredSource::Archive(a) => ("a", a.id, a.member.as_str()),
            StoredSource::Backup(b) => ("bk", b.id, b.member.as_str()),
        };
        let mut buf = Vec::new();
        buf.extend_from_slice(self.container_path().to_string_lossy().as_bytes());
        buf.push(0);
        buf.extend_from_slice(member.as_bytes());
        let digest = captare_core::integrity::hash_bytes(captare_core::integrity::HashAlgorithm::Sha3_256, &buf);
        let hex = digest.split_once(':').map_or(digest.as_str(), |(_, h)| h);
        format!("{prefix}-{id}-{}", &hex[..12])
    }
}

/// Non-blocking cache of which History ids exist in archives or backups, so rows and menus
/// drawn on the UI thread never wait on SQLite.
static STORED_IDS: Mutex<Option<(Instant, HashMap<i64, StoredKind>)>> = Mutex::new(None);
/// One scan at a time.
static SCANNING: AtomicBool = AtomicBool::new(false);

pub fn is_scanning() -> bool {
    SCANNING.load(Ordering::Relaxed)
}

/// Drop the cached set of archived/backed-up History ids so the next check refreshes it.
pub fn invalidate() {
    *STORED_IDS.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

/// Refresh the cached map from the database (blocking; call off the UI thread).
pub fn refresh_cache_blocking(history: &Mutex<History>) {
    let Ok(h) = history.lock() else { return };
    let mut map = HashMap::new();
    if let Ok(bk) = h.all_backup_history_ids() {
        for id in bk {
            map.insert(id, StoredKind::Backup);
        }
    }
    if let Ok(ar) = h.all_archived_history_ids() {
        for id in ar {
            map.insert(id, StoredKind::Archive);
        }
    }
    *STORED_IDS.lock().unwrap_or_else(|e| e.into_inner()) = Some((Instant::now(), map));
}

/// Fast, non-blocking check whether a History entry has an archived or backup copy.
pub fn stored_kind(history_id: i64, cx: &App) -> Option<StoredKind> {
    let stale = {
        let g = STORED_IDS.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((at, map)) = g.as_ref() {
            if at.elapsed() < Duration::from_secs(10) {
                return map.get(&history_id).copied();
            }
            true
        } else {
            true
        }
    };
    if stale
        && let Ok(h) = AppState::get(cx).history.try_lock()
    {
        let mut map = HashMap::new();
        if let Ok(bk) = h.all_backup_history_ids() {
            for id in bk {
                map.insert(id, StoredKind::Backup);
            }
        }
        if let Ok(ar) = h.all_archived_history_ids() {
            for id in ar {
                map.insert(id, StoredKind::Archive);
            }
        }
        let hit = map.get(&history_id).copied();
        *STORED_IDS.lock().unwrap_or_else(|e| e.into_inner()) = Some((Instant::now(), map));
        return hit;
    }
    STORED_IDS.lock().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|(_, m)| m.get(&history_id).copied())
}

/// Look up the best archived or backup source for `history_id` (archive first, then backup).
pub fn lookup_blocking(history: &Mutex<History>, history_id: i64) -> Option<StoredSource> {
    let h = history.lock().ok()?;
    if let Ok(Some(a)) = h.archived_for(history_id) {
        return Some(StoredSource::Archive(a));
    }
    if let Ok(Some(b)) = h.backup_for(history_id) {
        return Some(StoredSource::Backup(b));
    }
    None
}

/// Build an [`Unlock`] from session passwords, the saved archive password, and configured key file.
pub fn unlock_for(container: &Path, session_passwords: &HashMap<PathBuf, SecretString>, cx: &App) -> Unlock {
    let cfg = &AppState::config(cx).archive;
    let password = session_passwords
        .get(container)
        .cloned()
        .or_else(|| AppState::get(cx).secrets.get(crate::archiving::PASSWORD_KEY).filter(|p| !p.is_empty()).map(|p| SecretString::from(p.to_string())));
    Unlock { password, key_file: cfg.key_file.clone() }
}

/// Cached thumbnail path for an archived or backed-up source (if already generated).
pub fn cached_thumb(src: &StoredSource) -> Option<PathBuf> {
    let dir = crate::archiving::scratch_dir().join("thumbs");
    let p = dir.join(format!("{}.png", src.cache_key()));
    p.is_file().then_some(p)
}

/// Extract or decrypt `src` into Captare's private scratch folder, once per session.
/// For plain local mirror files, returns the mirror file path directly without copying.
pub fn extract_blocking(src: &StoredSource, env: &crate::archiving_remote::Env, unlock: &Unlock) -> Result<PathBuf> {
    extract_blocking_in(src, env, unlock, &crate::archiving::scratch_dir())
}

fn extract_blocking_in(src: &StoredSource, env: &crate::archiving_remote::Env, unlock: &Unlock, scratch: &Path) -> Result<PathBuf> {
    if let Some(direct) = src.direct_local_path() {
        return Ok(direct);
    }
    let dest = scratch.join("open").join(src.cache_key());
    let lock = archive::making(&dest);
    let _held = lock.lock().unwrap_or_else(|e| e.into_inner());
    captare_core::fsutil::ensure_private_dir(&dest)?;
    if let Some(existing) = std::fs::read_dir(&dest)?.flatten().map(|e| e.path()).find(|p| p.is_file()) {
        return Ok(existing);
    }
    match src {
        StoredSource::Archive(a) => {
            let local = crate::archiving_remote::local_copy(&a.archive, a.remote.as_ref(), env)?;
            archive::extract(&local, &a.member, unlock, scratch, &dest)
        }
        StoredSource::Backup(b) => {
            let local = crate::archiving_remote::local_copy(&b.source, b.remote.as_ref(), env)?;
            if b.mirror {
                if archive::is_single_file(&local) {
                    archive::decrypt_file(&local, unlock, &dest)
                } else {
                    Ok(local)
                }
            } else {
                archive::extract(&local, &b.member, unlock, scratch, &dest)
            }
        }
    }
}

/// Make and cache a small thumbnail for an extracted image or video.
pub fn make_thumb_blocking(src: &StoredSource, file: &Path) -> Option<PathBuf> {
    let pic = match src.entry_kind() {
        EntryKind::Image => image::open(file).ok()?.thumbnail(360, 360).to_rgba8(),
        EntryKind::Video => {
            let frame = crate::headless::video_frame(file)?;
            image::DynamicImage::ImageRgba8(frame).thumbnail(360, 360).to_rgba8()
        }
        _ => return None,
    };
    let dir = crate::archiving::scratch_dir().join("thumbs");
    captare_core::fsutil::ensure_private_dir(&dir).ok()?;
    let out = dir.join(format!("{}.png", src.cache_key()));
    pic.save(&out).ok()?;
    Some(out)
}

/// Whether `name` is a supported capture archive (`.7z`, `.zip`, `.tar.zst`, `.tar.xz`, or `.age`).
pub fn is_archive_file(name: &str) -> bool {
    ArchiveFormat::from_file_name(&name.to_ascii_lowercase()).is_some()
}

/// Summary of scanning Captare directories, archives, and backups.
#[derive(Debug, Default, Clone)]
pub struct ScanReport {
    pub folder_files: usize,
    pub archives_scanned: usize,
    pub archive_files_added: usize,
    pub backups_scanned: usize,
    pub backup_files_added: usize,
    pub locked_skipped: usize,
    pub errors: Vec<String>,
}

impl ScanReport {
    pub fn total_added(&self) -> usize {
        self.folder_files + self.archive_files_added + self.backup_files_added
    }

    pub fn summary_line(&self) -> String {
        if self.total_added() == 0 && self.locked_skipped == 0 && self.errors.is_empty() {
            return tr("All Captare folders, archives, and backups are already up to date.").to_string();
        }
        let mut parts = Vec::new();
        if self.folder_files > 0 {
            parts.push(trn!("{n} from folders", "{n} from folders", self.folder_files));
        }
        if self.archive_files_added > 0 {
            parts.push(trn!("{n} from archives", "{n} from archives", self.archive_files_added));
        }
        if self.backup_files_added > 0 {
            parts.push(trn!("{n} from backups", "{n} from backups", self.backup_files_added));
        }
        let mut line = if parts.is_empty() {
            tr("Scan complete.").to_string()
        } else {
            trf!("Added {items}.", items = parts.join(", "))
        };
        if self.locked_skipped > 0 {
            line.push(' ');
            line.push_str(&trn!("{n} locked archive skipped.", "{n} locked archives skipped.", self.locked_skipped));
        }
        if !self.errors.is_empty() {
            line.push(' ');
            line.push_str(&trn!("{n} could not be read.", "{n} could not be read.", self.errors.len()));
        }
        line
    }
}

/// Map a backup member path (`Screenshots/2026-01/a.png`) back to its original path on disk, if known.
fn original_path_for_backup_member(cfg: &Config, member: &str) -> Option<PathBuf> {
    let (prefix, rel) = if let Some(r) = member.strip_prefix("Screenshots/") {
        (&cfg.output.screenshots_dir, r)
    } else if let Some(r) = member.strip_prefix("Second Folder/") {
        (&cfg.output.second_dir, r)
    } else {
        let r = member.strip_prefix("Recordings/")?;
        (&cfg.recording.output_dir, r)
    };
    if prefix.as_os_str().is_empty() {
        return None;
    }
    let clean = rel.strip_suffix(".age").or_else(|| rel.strip_suffix(".AGE")).unwrap_or(rel);
    let mut p = prefix.clone();
    for seg in clean.split('/').filter(|s| !s.is_empty()) {
        p.push(seg);
    }
    Some(p)
}

fn is_capture_backup_member(member: &str) -> bool {
    BACKUP_CAPTURE_PREFIXES.iter().any(|p| member.starts_with(p))
}

fn is_junk(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    name.starts_with('.') || ["desktop.ini", "thumbs.db"].contains(&lower.as_str()) || lower.ends_with(".partial") || lower.ends_with(".tmp")
}

/// Find an existing History entry id matching `orig_path` or `(file_name, size)`, or create
/// a new History entry for an unindexed archived/backed-up file.
fn link_or_create_entry(h: &History, orig_path: Option<&Path>, file_name: &str, kind: EntryKind, size: u64, modified: DateTime<Local>) -> Result<i64> {
    if let Some(p) = orig_path {
        let ids = h.ids_for_file(p)?;
        if let Some(&id) = ids.first() {
            return Ok(id);
        }
    }
    if size > 0 {
        let ids = h.ids_for_name_and_size(file_name, size)?;
        if let Some(&id) = ids.first() {
            return Ok(id);
        }
    }
    let mut entry = HistoryEntry::new(kind, file_name);
    entry.created = modified;
    entry.size = (size > 0).then_some(size);
    Ok(h.add(&entry)?)
}

/// Scan Captare directories, local archives, and local backup folders (both `Captare Backup ...`
/// archives and `Captare Mirror/`) for unindexed files. Blocking; run on a background thread.
pub fn scan_all_blocking(cfg: &Config, history: &Mutex<History>, unlock: &Unlock) -> ScanReport {
    let mut report = ScanReport::default();
    let scratch = crate::archiving::scratch_dir();

    // 1. Live files in Captare directories.
    report.folder_files = crate::found_files::scan_capture_dirs_blocking(cfg, history);

    // 2. Unindexed archives inside Captare directories.
    let known_archives = history.lock().ok().and_then(|h| h.archive_sources().ok()).unwrap_or_default();
    let mut archive_paths = Vec::new();
    let roots = crate::archiving::roots(cfg);
    for root in &roots {
        if root.is_dir() {
            walk_matching(root, &cfg.backup.folder, 0, &mut |p, name| {
                if !crate::backup::is_backup_name(name) && is_archive_file(name) {
                    archive_paths.push(p.to_path_buf());
                }
            });
        }
    }
    archive_paths.sort();
    archive_paths.dedup();
    for ap in archive_paths {
        if known_archives.contains(&ap) {
            continue;
        }
        match archive::list(&ap, unlock, &scratch) {
            Ok(members) => {
                report.archives_scanned += 1;
                let modified: DateTime<Local> = std::fs::metadata(&ap).and_then(|m| m.modified()).unwrap_or(SystemTime::UNIX_EPOCH).into();
                let parent = ap.parent().unwrap_or_else(|| Path::new(""));
                let stem = ap.file_name().map(|n| strip_archive_ext(&n.to_string_lossy())).unwrap_or_default();
                let Ok(h) = history.lock() else { continue };
                let mut rows = Vec::new();
                for (member, size) in members {
                    let fname = member.rsplit('/').next().unwrap_or(&member);
                    if is_junk(fname) {
                        continue;
                    }
                    let kind = crate::archiving::kind_of(fname);
                    // Guess the original path: beside archive, or inside the folder with the archive's stem.
                    let guess1 = parent.join(&member);
                    let guess2 = parent.join(&stem).join(&member);
                    let orig = if h.ids_for_file(&guess1).is_ok_and(|v| !v.is_empty()) {
                        Some(guess1)
                    } else {
                        Some(guess2)
                    };
                    if let Ok(hid) = link_or_create_entry(&h, orig.as_deref(), fname, kind, size, modified) {
                        let already = h.has_archived_member(&ap, &member).unwrap_or(false);
                        if !already {
                            rows.push(ArchivedFile {
                                id: 0,
                                archive: ap.clone(),
                                member,
                                kind,
                                size,
                                modified,
                                history_id: Some(hid),
                                remote: None,
                            });
                        }
                    }
                }
                if !rows.is_empty() {
                    if let Err(e) = h.add_archived(&rows) {
                        report.errors.push(format!("{}: {e:#}", ap.display()));
                    } else {
                        report.archive_files_added += rows.len();
                        crate::archiving::set_has_archives();
                    }
                }
            }
            Err(e) if archive::locked_out(&e).is_some() => {
                report.locked_skipped += 1;
                log::info!("history scan: skipped locked archive {}", ap.display());
            }
            Err(e) => {
                report.errors.push(format!("{}: {e:#}", ap.display()));
                log::warn!("history scan: cannot list {}: {e:#}", ap.display());
            }
        }
    }

    // 3. Local backup folder: Captare Mirror/ and Full/Changes backup archives.
    let backup_folder = &cfg.backup.folder;
    if backup_folder.is_dir() {
        let known_backups = history.lock().ok().and_then(|h| h.backup_sources().ok()).unwrap_or_default();

        // 3a. Mirror backup folder.
        let mirror_root = backup_folder.join(crate::backup_mirror::FOLDER);
        if mirror_root.is_dir() {
            let mut mirror_files = Vec::new();
            walk_matching(&mirror_root, Path::new(""), 0, &mut |p, name| {
                if !is_junk(name) {
                    mirror_files.push(p.to_path_buf());
                }
            });
            let Ok(h) = history.lock() else { return report };
            let mut rows = Vec::new();
            for mp in mirror_files {
                if known_backups.contains(&mp) {
                    continue;
                }
                let Ok(rel) = mp.strip_prefix(&mirror_root) else { continue };
                let member = rel.components().map(|c| c.as_os_str().to_string_lossy()).collect::<Vec<_>>().join("/");
                if !is_capture_backup_member(&member) {
                    continue;
                }
                let Ok(meta) = std::fs::metadata(&mp) else { continue };
                let size = meta.len();
                let modified: DateTime<Local> = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH).into();
                let raw_name = mp.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                let plain_name = raw_name.strip_suffix(".age").or_else(|| raw_name.strip_suffix(".AGE")).unwrap_or(&raw_name);
                let kind = crate::archiving::kind_of(plain_name);
                let orig = original_path_for_backup_member(cfg, &member);
                if let Ok(hid) = link_or_create_entry(&h, orig.as_deref(), plain_name, kind, size, modified) {
                    rows.push(BackupFile {
                        id: 0,
                        source: mp,
                        member,
                        kind,
                        size,
                        modified,
                        history_id: Some(hid),
                        remote: None,
                        mirror: true,
                    });
                }
            }
            if !rows.is_empty() {
                if let Err(e) = h.add_backup_files(&rows) {
                    report.errors.push(format!("{}: {e:#}", mirror_root.display()));
                } else {
                    report.backup_files_added += rows.len();
                    report.backups_scanned += 1;
                }
            }
        }

        // 3b. Backup archives (`Captare Backup ... Full/Changes.*`).
        let mut backup_archives = Vec::new();
        if let Ok(rd) = std::fs::read_dir(backup_folder) {
            for e in rd.flatten() {
                let p = e.path();
                if p.is_file() {
                    let name = e.file_name().to_string_lossy().into_owned();
                    if crate::backup::is_backup_name(&name) && is_archive_file(&name) {
                        backup_archives.push(p);
                    }
                }
            }
        }
        backup_archives.sort();
        for bp in backup_archives {
            if known_backups.contains(&bp) {
                continue;
            }
            match archive::list(&bp, unlock, &scratch) {
                Ok(members) => {
                    report.backups_scanned += 1;
                    let modified: DateTime<Local> = std::fs::metadata(&bp).and_then(|m| m.modified()).unwrap_or(SystemTime::UNIX_EPOCH).into();
                    let Ok(h) = history.lock() else { continue };
                    let mut rows = Vec::new();
                    for (member, size) in members {
                        if !is_capture_backup_member(&member) {
                            continue;
                        }
                        let fname = member.rsplit('/').next().unwrap_or(&member);
                        if is_junk(fname) {
                            continue;
                        }
                        let kind = crate::archiving::kind_of(fname);
                        let orig = original_path_for_backup_member(cfg, &member);
                        if let Ok(hid) = link_or_create_entry(&h, orig.as_deref(), fname, kind, size, modified) {
                            rows.push(BackupFile {
                                id: 0,
                                source: bp.clone(),
                                member,
                                kind,
                                size,
                                modified,
                                history_id: Some(hid),
                                remote: None,
                                mirror: false,
                            });
                        }
                    }
                    if !rows.is_empty() {
                        if let Err(e) = h.add_backup_files(&rows) {
                            report.errors.push(format!("{}: {e:#}", bp.display()));
                        } else {
                            report.backup_files_added += rows.len();
                        }
                    }
                }
                Err(e) if archive::locked_out(&e).is_some() => {
                    report.locked_skipped += 1;
                    log::info!("history scan: skipped locked backup {}", bp.display());
                }
                Err(e) => {
                    report.errors.push(format!("{}: {e:#}", bp.display()));
                    log::warn!("history scan: cannot list backup {}: {e:#}", bp.display());
                }
            }
        }
    }

    refresh_cache_blocking(history);
    report
}

fn walk_matching(dir: &Path, skip: &Path, depth: usize, f: &mut dyn FnMut(&Path, &str)) {
    if depth > MAX_DEPTH || (!skip.as_os_str().is_empty() && dir == skip) {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let Ok(meta) = std::fs::symlink_metadata(e.path()) else { continue };
        if meta.file_type().is_symlink() {
            continue;
        }
        let name = e.file_name().to_string_lossy().into_owned();
        if meta.is_dir() {
            if !name.starts_with('.') {
                walk_matching(&e.path(), skip, depth + 1, f);
            }
        } else if meta.is_file() {
            f(&e.path(), &name);
        }
    }
}

fn strip_archive_ext(name: &str) -> String {
    let lower = name.to_ascii_lowercase();
    for fmt in ArchiveFormat::ALL {
        for suffix in [format!(".{}.age", fmt.extension()), format!(".{}", fmt.extension())] {
            if lower.ends_with(&suffix) {
                return name[..name.len() - suffix.len()].to_string();
            }
        }
    }
    name.to_string()
}

/// Start a background scan of Captare directories, archives, and backups, then call `on_done`.
pub fn scan_all(cx: &mut App, on_done: impl FnOnce(ScanReport, &mut App) + 'static) {
    if SCANNING.swap(true, Ordering::SeqCst) {
        return;
    }
    let cfg = AppState::config(cx).clone();
    let history = AppState::get(cx).history.clone();
    let unlock = unlock_for(Path::new(""), &HashMap::new(), cx);
    cx.spawn(async move |cx| {
        let report = cx.background_spawn(async move { scan_all_blocking(&cfg, &history, &unlock) }).await;
        SCANNING.store(false, Ordering::SeqCst);
        cx.update(|cx| {
            crate::ui::main_window::refresh_history(cx);
            crate::ui::history_window::refresh(cx);
            crate::ui::archive_window::refresh(cx);
            on_done(report, cx);
        });
    })
    .detach();
}

/// Helper used by `backup.rs` and `backup_mirror.rs` to check whether a backup member path
/// belongs to a capture folder (not History DB, thumbnails, or Settings).
pub fn is_backup_capture_member(member: &str) -> bool {
    is_capture_backup_member(member)
}

#[cfg(test)]
mod tests {
    use super::*;
    use captare_core::config::{ArchiveFormat, ArchiveLevel, Secrets};
    use captare_tools::archive::{Group, Lock, Locked, Member, Options};

    fn make_zip(dir: &Path, stem: &str, files: &[(&str, &[u8])], lock: Lock) -> PathBuf {
        let work = tempfile::tempdir().unwrap();
        let mut members = Vec::new();
        for (name, bytes) in files {
            let p = work.path().join(name.replace('/', "_"));
            std::fs::write(&p, bytes).unwrap();
            let meta = std::fs::metadata(&p).unwrap();
            members.push(Member { path: p, name: (*name).to_string(), size: meta.len(), modified: meta.modified().unwrap(), may_go: false });
        }
        let opts = Options { format: ArchiveFormat::Zip, level: ArchiveLevel::Fast, lock };
        archive::make(&Group { dir: dir.to_path_buf(), stem: stem.to_string(), members, folder: None }, &opts, &AtomicBool::new(false)).unwrap().path
    }

    #[test]
    fn scan_and_extract_archive_backup_and_mirror_end_to_end() {
        let t = tempfile::tempdir().unwrap();
        let shots = t.path().join("shots");
        let backups = t.path().join("backups");
        let mirror = backups.join(crate::backup_mirror::FOLDER).join("Screenshots");
        std::fs::create_dir_all(&shots).unwrap();
        std::fs::create_dir_all(&mirror).unwrap();

        // Live file (settled timestamp so scanner picks it up).
        let live_path = shots.join("live.png");
        std::fs::write(&live_path, b"live-bytes").unwrap();
        let old_time = SystemTime::now() - Duration::from_secs(300);
        std::fs::File::options().write(true).open(&live_path).unwrap().set_modified(old_time).unwrap();

        // Unindexed capture archive inside shots/.
        let arch_path = make_zip(&shots, "2026-01", &[("old_arch.png", b"arch-bytes")], Lock::None);
        // Locked archive should be skipped cleanly during scan.
        let _locked_arch = make_zip(&shots, "2026-02", &[("secret.png", b"secret-bytes")], Lock::Password(SecretString::from("pw".to_string())));

        // Plain mirror file & encrypted mirror file.
        let plain_mirror = mirror.join("mirrored.png");
        std::fs::write(&plain_mirror, b"mirror-bytes").unwrap();
        let enc_mirror = mirror.join("locked_mirror.png.age");
        let tmp_plain = t.path().join("locked_mirror.png");
        std::fs::write(&tmp_plain, b"enc-mirror-bytes").unwrap();
        archive::copy_file(&tmp_plain, &enc_mirror, &Lock::Password(SecretString::from("mpw".to_string()))).unwrap();

        // Backup archive with capture + ignored Settings file.
        let bk_arch = make_zip(&backups, "Captare Backup 2026-01-01 0000 Full", &[("Screenshots/from_bk.png", b"bk-bytes"), ("Settings/config.toml", b"ignored")], Lock::None);

        let mut cfg = Config::default();
        cfg.output.screenshots_dir = shots.clone();
        cfg.recording.output_dir = shots.clone();
        cfg.backup.folder = backups.clone();
        let history = Mutex::new(History::open_in_memory().unwrap());

        let report = scan_all_blocking(&cfg, &history, &Unlock::default());
        assert_eq!(report.folder_files, 1, "{report:?}");
        assert_eq!(report.archive_files_added, 1, "{report:?}");
        assert_eq!(report.backup_files_added, 3, "{report:?}"); // plain mirror + enc mirror + from_bk.png (Settings ignored)
        assert_eq!(report.locked_skipped, 1, "{report:?}");

        // Re-scanning doesn't duplicate anything.
        let report2 = scan_all_blocking(&cfg, &history, &Unlock::default());
        assert_eq!(report2.total_added(), 0, "{report2:?}");

        let env = crate::archiving_remote::Env { registry: std::sync::Arc::new(captare_upload::Registry::new(vec![])), config: cfg.clone(), secrets: Secrets::default() };
        let scratch = tempfile::tempdir().unwrap();
        let h = history.lock().unwrap();
        let all = h.query(&captare_core::history::HistoryQuery::default()).unwrap();
        drop(h);
        let id_of = |name: &str| all.iter().find(|e| e.file_name == name).unwrap_or_else(|| panic!("missing {name} in {all:?}")).id;

        // 1. Archive extracts inline.
        let src_arch = lookup_blocking(&history, id_of("old_arch.png")).unwrap();
        assert_eq!(src_arch.container_path(), arch_path.as_path());
        let out_arch = extract_blocking_in(&src_arch, &env, &Unlock::default(), scratch.path()).unwrap();
        assert_eq!(std::fs::read(&out_arch).unwrap(), b"arch-bytes");

        // 2. Plain local mirror returns path directly without copying.
        let src_mirror = lookup_blocking(&history, id_of("mirrored.png")).unwrap();
        assert_eq!(src_mirror.direct_local_path(), Some(plain_mirror.clone()));
        assert_eq!(extract_blocking_in(&src_mirror, &env, &Unlock::default(), scratch.path()).unwrap(), plain_mirror);

        // 3. Encrypted mirror requires password, then decrypts cleanly.
        let src_enc = lookup_blocking(&history, id_of("locked_mirror.png")).unwrap();
        let err = extract_blocking_in(&src_enc, &env, &Unlock::default(), scratch.path()).unwrap_err();
        assert_eq!(archive::locked_out(&err), Some(Locked::Password));
        let out_enc = extract_blocking_in(&src_enc, &env, &Unlock { password: Some(SecretString::from("mpw".to_string())), key_file: None }, scratch.path()).unwrap();
        assert_eq!(std::fs::read(&out_enc).unwrap(), b"enc-mirror-bytes");

        // 4. Backup archive extracts inline.
        let src_bk = lookup_blocking(&history, id_of("from_bk.png")).unwrap();
        assert_eq!(src_bk.container_path(), bk_arch.as_path());
        let out_bk = extract_blocking_in(&src_bk, &env, &Unlock::default(), scratch.path()).unwrap();
        assert_eq!(std::fs::read(&out_bk).unwrap(), b"bk-bytes");
    }
}
