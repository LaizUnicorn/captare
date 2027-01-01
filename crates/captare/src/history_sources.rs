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

/// Said on an entry in a list whose file is only in an archive or backup: which kind, and
/// the archive's or backup's name.
#[derive(Debug, Clone, PartialEq)]
pub struct StoredMark(StoredKind, String);

impl StoredMark {
    /// The mark of an entry whose file `src` has.
    pub fn of(src: &StoredSource) -> StoredMark {
        StoredMark(src.stored_kind(), src.label())
    }

    pub fn tip(&self) -> String {
        format!("{}: {}", self.0.badge(), self.1)
    }

    pub fn icon(&self) -> &'static str {
        if self.0 == StoredKind::Archive { "archive" } else { "save" }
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

type StoredCache = (Instant, bool, HashMap<i64, StoredKind>);

/// Non-blocking cache of which History ids exist in archives or backups, so rows and menus
/// drawn on the UI thread never wait on SQLite. The bool marks the map stale so readers keep
/// seeing the last known set while a background refresh runs.
static STORED_IDS: Mutex<Option<StoredCache>> = Mutex::new(None);
/// Incremented on every `invalidate()` so an in-flight refresh doesn't clear a newer mark.
static CACHE_GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// Prevents spawning duplicate background refreshes.
static REFRESHING: AtomicBool = AtomicBool::new(false);
/// One scan at a time.
static SCANNING: AtomicBool = AtomicBool::new(false);

/// Whether a file can be opened by an external app without risking execution of scripts,
/// installers, or active documents extracted from an archive or backup (allowlist).
pub fn is_safe_to_open(path: &Path) -> bool {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or_default();
    if matches!(crate::archiving::kind_of(name), EntryKind::Image | EntryKind::Video | EntryKind::Text) {
        return true;
    }
    let ext = path.extension().and_then(|e| e.to_str()).map(|e| e.to_ascii_lowercase()).unwrap_or_default();
    matches!(ext.as_str(), "pdf" | "mp3" | "wav" | "flac" | "ogg" | "opus" | "m4a" | "aac" | "wma" | "weba")
}

/// Whether a member extension belongs to media/documents worth indexing from capture archives.
fn is_indexable_archive_member(name: &str) -> bool {
    matches!(crate::archiving::kind_of(name), EntryKind::Image | EntryKind::Video | EntryKind::Text)
}

pub fn is_scanning() -> bool {
    SCANNING.load(Ordering::Relaxed)
}

/// Mark the cached set of archived/backed-up History ids stale so the next check refreshes
/// it in the background without flashing entries as unstored meanwhile.
pub fn invalidate() {
    CACHE_GEN.fetch_add(1, Ordering::SeqCst);
    if let Some((_, stale, _)) = STORED_IDS.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        *stale = true;
    }
}

/// Refresh the cached map from the database (blocking; call off the UI thread).
pub fn refresh_cache_blocking(history: &Mutex<History>) {
    let gen_before = CACHE_GEN.load(Ordering::SeqCst);
    let Ok(h) = history.lock() else { return };
    let mut map = HashMap::new();
    if let Ok(bk) = h.all_backup_history_kinds() {
        for (id, is_mirror) in bk {
            map.insert(id, if is_mirror { StoredKind::BackupMirror } else { StoredKind::Backup });
        }
    }
    if let Ok(ar) = h.all_archived_history_ids() {
        for id in ar {
            map.insert(id, StoredKind::Archive);
        }
    }
    let mut g = STORED_IDS.lock().unwrap_or_else(|e| e.into_inner());
    let stale_after = CACHE_GEN.load(Ordering::SeqCst) != gen_before;
    *g = Some((Instant::now(), stale_after, map));
}

/// Fast, strictly non-blocking check whether a History entry has an archived or backup copy.
/// Never queries SQLite on the UI thread; refreshes stale cache asynchronously.
pub fn stored_kind(history_id: i64, cx: &App) -> Option<StoredKind> {
    let (hit, stale) = {
        let g = STORED_IDS.lock().unwrap_or_else(|e| e.into_inner());
        match g.as_ref() {
            Some((at, marked_stale, map)) => (map.get(&history_id).copied(), *marked_stale || at.elapsed() >= Duration::from_secs(10)),
            None => (None, true),
        }
    };
    if stale && !REFRESHING.swap(true, Ordering::SeqCst) {
        let hist = AppState::get(cx).history.clone();
        std::thread::spawn(move || {
            refresh_cache_blocking(&hist);
            REFRESHING.store(false, Ordering::SeqCst);
        });
    }
    hit
}

/// All candidate archived or backup sources for `history_id` (archives first, then local
/// mirror, then local backup archive, then remote backup). Reachable entries come first.
pub fn candidates_blocking(history: &Mutex<History>, history_id: i64) -> Vec<StoredSource> {
    let Ok(h) = history.lock() else { return Vec::new() };
    let mut all = Vec::new();
    if let Ok(ar) = h.archived_all_for(history_id) {
        all.extend(ar.into_iter().map(StoredSource::Archive));
    }
    if let Ok(bk) = h.backup_all_for(history_id) {
        all.extend(bk.into_iter().map(StoredSource::Backup));
    }
    drop(h);
    all.sort_by_cached_key(|s| (!s.reachable(), s.is_remote()));
    all
}

/// Look up the best reachable archived or backup source for `history_id`.
pub fn lookup_blocking(history: &Mutex<History>, history_id: i64) -> Option<StoredSource> {
    candidates_blocking(history, history_id).into_iter().next()
}

/// Copy a plain local mirror file into Captare's private scratch folder so opening it in an
/// external app never overwrites the backup copy. Writes atomically via `.partial`, clears
/// read-only before flushing, and avoids overwriting an existing copy the user modified.
pub fn copy_for_open_blocking(src: &StoredSource, direct: &Path) -> Result<PathBuf> {
    let scratch = crate::archiving::scratch_dir();
    let dest = scratch.join("open").join(src.cache_key());
    let lock = archive::making(&dest);
    let _held = lock.lock().unwrap_or_else(|e| e.into_inner());
    captare_core::fsutil::ensure_private_dir(&dest)?;
    let fname = direct.file_name().and_then(|n| n.to_str()).unwrap_or("file");
    let clean = captare_core::fsutil::sanitize_file_name(fname);
    let mut out = dest.join(&clean);
    let src_meta = std::fs::metadata(direct)?;
    let src_stamp = (src_meta.len(), src_meta.modified().ok());
    let mut beside = false;
    if let Ok(existing) = std::fs::metadata(&out) {
        let ex_stamp = (existing.len(), existing.modified().ok());
        if ex_stamp == src_stamp {
            return Ok(out);
        }
        // Another program may have changed the copy opened before: never write over it.
        let tag = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
        let (stem, ext) = match clean.rsplit_once('.') {
            Some((s, e)) => (s, format!(".{e}")),
            None => (clean.as_str(), String::new()),
        };
        out = dest.join(format!("{stem}-copy-{tag}{ext}"));
        beside = true;
    }
    let partial = dest.join(format!("{clean}.{}.partial", uuid::Uuid::new_v4().simple()));
    let res = (|| -> std::io::Result<()> {
        std::fs::copy(direct, &partial)?;
        #[cfg(unix)]
        if let Ok(meta) = std::fs::metadata(&partial) {
            use std::os::unix::fs::PermissionsExt;
            let mode = meta.permissions().mode();
            if mode & 0o200 == 0 {
                let _ = std::fs::set_permissions(&partial, std::fs::Permissions::from_mode(mode | 0o200));
            }
        }
        #[cfg(not(unix))]
        if let Ok(mut perms) = std::fs::metadata(&partial).map(|m| m.permissions())
            && perms.readonly()
        {
            #[allow(clippy::permissions_set_readonly_false)]
            perms.set_readonly(false);
            let _ = std::fs::set_permissions(&partial, perms);
        }
        if let Ok(f) = std::fs::OpenOptions::new().write(true).open(&partial) {
            if let Some(m) = src_stamp.1 {
                let _ = f.set_modified(m);
            }
            captare_core::fsutil::to_disk(&f)?;
        }
        std::fs::rename(&partial, &out)
    })();
    if let Err(e) = res {
        let _ = std::fs::remove_file(&partial);
        return Err(e.into());
    }
    if beside {
        crate::opened_copies::note_new(&out)?;
    }
    Ok(out)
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
        // Weighs colours by their alpha: no dark edge around a freehand or ellipse capture.
        EntryKind::Image => captare_image::encode::thumbnail(&image::open(file).ok()?.to_rgba8(), 360, 360),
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

/// Disposable private directory under Captare's scratch folder for `archive::list` calls,
/// removed as soon as listing finishes so decrypted copies never linger.
struct ListTemp(PathBuf);

impl ListTemp {
    fn new(archive: &Path) -> Option<Self> {
        let digest = captare_core::integrity::hash_bytes(captare_core::integrity::HashAlgorithm::Sha3_256, archive.to_string_lossy().as_bytes());
        let hex = digest.split_once(':').map_or(digest.as_str(), |(_, h)| h);
        let dir = crate::archiving::scratch_dir().join(format!("list-{}-{}", std::process::id(), &hex[..12]));
        let _ = std::fs::remove_dir_all(&dir);
        captare_core::fsutil::ensure_private_dir(&dir).ok()?;
        Some(Self(dir))
    }
}

impl Drop for ListTemp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn is_junk(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    name.starts_with('.') || ["desktop.ini", "thumbs.db"].contains(&lower.as_str()) || lower.ends_with(".partial") || lower.ends_with(".tmp")
}

/// Find an existing History entry id matching `orig_path` or `(file_name, size)`, or create
/// a new History entry when allowed (`allow_create`, preventing manual scans from evicting
/// genuine entries when `max_entries > 0`).
fn link_existing_or_create(h: &History, orig_path: Option<&Path>, file_name: &str, kind: EntryKind, size: u64, modified: DateTime<Local>, allow_create: bool) -> Option<i64> {
    if let Some(p) = orig_path
        && let Ok(ids) = h.ids_for_file(p)
        && let Some(&id) = ids.first()
    {
        return Some(id);
    }
    if size > 0
        && let Ok(ids) = h.ids_for_name_and_size(file_name, size)
        && let Some(&id) = ids.first()
    {
        return Some(id);
    }
    if !allow_create {
        return None;
    }
    let mut entry = HistoryEntry::new(kind, file_name);
    entry.created = modified;
    entry.size = (size > 0).then_some(size);
    h.add(&entry).ok()
}

/// Scan Captare directories, local archives, and local backup folders (both `Captare Backup ...`
/// archives and `Captare Mirror/`) for unindexed files. Blocking; run on a background thread.
pub fn scan_all_blocking(cfg: &Config, history: &Mutex<History>, unlock: &Unlock) -> ScanReport {
    let mut report = ScanReport::default();
    if !cfg.history.enabled {
        return report;
    }
    let max_entries = cfg.history.max_entries;
    let can_add_entry = |h: &History| max_entries == 0 || h.count().unwrap_or(u64::MAX) < u64::from(max_entries);

    // 1. Live files in Captare directories (only when Maximum Entries is All, matching found_files::wanted).
    if max_entries == 0 {
        report.folder_files = crate::found_files::scan_capture_dirs_blocking(cfg, history);
    }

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
        // Use a disposable private dir inside scratch so decrypted .7z.age / .zip.age copies vanish immediately after listing.
        let Some(list_tmp) = ListTemp::new(&ap) else { continue };
        match archive::list(&ap, unlock, &list_tmp.0) {
            Ok(members) => {
                report.archives_scanned += 1;
                let modified: DateTime<Local> = std::fs::metadata(&ap).and_then(|m| m.modified()).unwrap_or(SystemTime::UNIX_EPOCH).into();
                let parent = ap.parent().unwrap_or_else(|| Path::new(""));
                let stem = ap.file_name().map(|n| strip_archive_ext(&n.to_string_lossy())).unwrap_or_default();
                let Ok(h) = history.lock() else { continue };
                let mut rows = Vec::new();
                for (member, size) in members {
                    let fname = member.rsplit('/').next().unwrap_or(&member);
                    if is_junk(fname) || !is_indexable_archive_member(fname) {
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
                    if let Some(hid) = link_existing_or_create(&h, orig.as_deref(), fname, kind, size, modified, can_add_entry(&h)) {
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
    if !backup_folder.as_os_str().is_empty() && backup_folder.is_dir() {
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
                let is_encrypted = archive::is_single_file(&mp);
                let size = if is_encrypted { 0 } else { meta.len() };
                let modified: DateTime<Local> = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH).into();
                let raw_name = mp.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                let plain_name = raw_name.strip_suffix(".age").or_else(|| raw_name.strip_suffix(".AGE")).unwrap_or(&raw_name);
                if !is_indexable_archive_member(plain_name) {
                    continue;
                }
                let kind = crate::archiving::kind_of(plain_name);
                let orig = original_path_for_backup_member(cfg, &member);
                if let Some(hid) = link_existing_or_create(&h, orig.as_deref(), plain_name, kind, size, modified, can_add_entry(&h)) {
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
            let Some(list_tmp) = ListTemp::new(&bp) else { continue };
            match archive::list(&bp, unlock, &list_tmp.0) {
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
                        if is_junk(fname) || !is_indexable_archive_member(fname) {
                            continue;
                        }
                        let kind = crate::archiving::kind_of(fname);
                        let orig = original_path_for_backup_member(cfg, &member);
                        if let Some(hid) = link_existing_or_create(&h, orig.as_deref(), fname, kind, size, modified, can_add_entry(&h)) {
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
    struct Guard;
    impl Drop for Guard {
        fn drop(&mut self) {
            SCANNING.store(false, Ordering::SeqCst);
        }
    }
    let cfg = AppState::config(cx).clone();
    let history = AppState::get(cx).history.clone();
    let unlock = unlock_for(Path::new(""), &HashMap::new(), cx);
    cx.spawn(async move |cx| {
        let _guard = Guard;
        let report = cx.background_spawn(async move { scan_all_blocking(&cfg, &history, &unlock) }).await;
        drop(_guard);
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
        cfg.history.max_entries = 0;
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

    #[test]
    fn safe_to_open_uses_allowlist() {
        for ok in ["a.png", "b.jpg", "c.mp4", "d.txt", "e.pdf", "f.mp3", "g.opus", "h.csv"] {
            assert!(is_safe_to_open(Path::new(ok)), "{ok} should be allowed");
        }
        for bad in ["a.exe", "b.jar", "c.msc", "d.msix", "e.chm", "f.py", "g.iso", "h.run", "i.deb", "j.flatpakref", "k.docm", "l.desktop", "m.svg", "n.svgz", "noext"] {
            assert!(!is_safe_to_open(Path::new(bad)), "{bad} should be blocked");
        }
    }

    #[test]
    fn copy_for_open_handles_readonly_and_preserves_newer_edits() {
        let t = tempfile::tempdir().unwrap();
        let src_file = t.path().join("ro.png");
        std::fs::write(&src_file, b"orig").unwrap();
        let mut perms = std::fs::metadata(&src_file).unwrap().permissions();
        perms.set_readonly(true);
        std::fs::set_permissions(&src_file, perms).unwrap();
        let src = StoredSource::Backup(BackupFile {
            id: 999991,
            source: src_file.clone(),
            member: "Screenshots/ro.png".into(),
            kind: EntryKind::Image,
            size: 4,
            modified: Local::now(),
            history_id: None,
            remote: None,
            mirror: true,
        });
        let first = copy_for_open_blocking(&src, &src_file).unwrap();
        assert_eq!(std::fs::read(&first).unwrap(), b"orig");
        // Simulate external edit making the scratch copy newer than the mirror source.
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(&first, b"edited-by-user").unwrap();
        let second = copy_for_open_blocking(&src, &src_file).unwrap();
        assert_ne!(first, second, "newer user edits in scratch copy must be kept");
        assert_eq!(std::fs::read(&first).unwrap(), b"edited-by-user");
        assert_eq!(std::fs::read(&second).unwrap(), b"orig");
        // Clean up test scratch dir and read-only bit so tempdir deletes cleanly.
        let mut p = std::fs::metadata(&src_file).unwrap().permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        p.set_readonly(false);
        let _ = std::fs::set_permissions(&src_file, p);
        let _ = std::fs::remove_dir_all(crate::archiving::scratch_dir().join("open").join(src.cache_key()));
    }
}
