//! Archiving old captures kept on destinations (S3, FTP/SFTP, WebDAV, Google Drive, …).
//!
//! Only files Captare uploaded (known to History by their link) are touched. A period
//! folder whose files are all old becomes one archive beside it; loose files are packed
//! per month once the whole month is old, as on this computer. Each group is downloaded
//! into a private folder, packed and verified like a local archive, uploaded next to the
//! files, checked on the destination (name and size), recorded, and only then are the
//! originals deleted there.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::SystemTime;

use anyhow::{anyhow, bail, Context as _, Result};
use captare_core::config::{Config, Secrets, UploadSettings};
use captare_core::history::{ArchivedFile, History, RemoteArchive};
use captare_tools::archive::{self, Group, Member, Options};
use captare_upload::browse::{self, RemoteEntry};
use captare_upload::{Registry, UploadContext, UploadData};
use chrono::{Datelike, Local, TimeZone};

use crate::archiving::{kind_of, Summary};

/// Folders deeper than this below the start folder are left alone.
const MAX_DEPTH: usize = 16;
/// Listing stops after this many entries per destination.
const MAX_ENTRIES: usize = 50_000;

/// What a remote job needs, cloned from the app state.
pub struct Env {
    pub registry: std::sync::Arc<Registry>,
    pub config: Config,
    pub secrets: Secrets,
}

impl Env {
    fn settings(&self) -> UploadSettings {
        // The archive keeps its own name on the destination.
        UploadSettings { random_file_name: false, ..self.config.upload.clone() }
    }

    fn with<R>(&self, id: &str, options: Option<&toml::Table>, cancel: &AtomicBool, f: impl FnOnce(&Registry, &UploadContext) -> R) -> R {
        let own = self.config.uploader_options(id);
        let settings = self.settings();
        let progress = |_: u64, _: u64| {};
        let ctx = UploadContext { options: options.unwrap_or(&own), secrets: &self.secrets, settings: &settings, progress: &progress, cancel, interact: None };
        f(&self.registry, &ctx)
    }

    /// The destination's name for display.
    pub fn name(&self, id: &str) -> String {
        self.registry.get(id).map(|u| u.name()).unwrap_or_else(|| id.to_string())
    }

    /// Download an archive kept on a destination to `dest`.
    pub fn download(&self, r: &RemoteArchive, dest: &Path) -> Result<()> {
        let cancel = AtomicBool::new(false);
        self.with(&r.dest, None, &cancel, |reg, ctx| browse::download(reg, &r.dest, ctx, &r.path, dest))
    }
}

/// Destinations whose files can be archived: they list, download and delete, and are set up.
pub fn usable(registry: &Registry, config: &Config, secrets: &Secrets) -> Vec<(String, String)> {
    registry
        .all()
        .into_iter()
        .filter(|u| browse::supports_browse(&u.id()) && u.is_configured(&config.uploader_options(&u.id()), secrets))
        .map(|u| (u.id(), u.name()))
        .collect()
}

/// The folder Captare uploads to on `id` (the fixed part of its folder option), where the
/// walk starts. `""` is the destination's root.
fn start_folder(id: &str, options: &toml::Table) -> String {
    // An extra account (`ftp@Work`) keeps its folder in the same option as its service.
    let id = id.rsplit_once('@').map(|(b, _)| b).filter(|b| browse::supports_browse(b)).unwrap_or(id);
    let key = match id {
        "ftp" => "subfolder",
        "google_drive" => "folder_id",
        _ => "path",
    };
    let v = options.get(key).and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
    if id == "google_drive" {
        return v;
    }
    // Folder templates (`shots/%y/%mo`) start walking at their fixed part.
    let fixed = match v.find('%') {
        Some(i) => v[..i].rsplit_once('/').map(|(a, _)| a.to_string()).unwrap_or_default(),
        None => v,
    };
    fixed.trim_matches('/').to_string()
}

/// A folder on the destination: its path (an ID on Google Drive) and display path.
#[derive(Debug, Clone)]
struct Dir {
    path: String,
    display: String,
}

/// One archive to make on a destination.
#[derive(Debug, Clone)]
struct RemoteGroup {
    dir: Dir,
    stem: String,
    members: Vec<RemoteEntry>,
}

/// Which listed files are Captare's own uploads.
struct Ours {
    names: HashMap<String, Vec<i64>>,
    urls: Vec<(i64, String)>,
    /// Uploads to this destination without a link, by their name there.
    unlinked: HashMap<String, Vec<i64>>,
}

impl Ours {
    fn load(history: &Mutex<History>, host: &str) -> Result<Ours> {
        let h = history.lock().map_err(|_| anyhow!("the history database is unavailable"))?;
        let names = h.uploaded_names()?;
        let urls = h.uploaded_urls()?;
        let unlinked = h.unlinked_names(host)?;
        Ok(Ours { names, urls, unlinked })
    }

    /// History entries of a file on the destination: by the name its link ends with, or
    /// (Google Drive, OneDrive) by its ID in the link.
    fn ids(&self, e: &RemoteEntry) -> Vec<i64> {
        if let Some(ids) = self.names.get(&e.name) {
            return ids.clone();
        }
        if let Some(ids) = self.unlinked.get(&e.name) {
            return ids.clone();
        }
        let id = e.path.rsplit('/').next().unwrap_or(&e.path);
        if id.len() >= 16 && !id.contains('.') {
            return self.urls.iter().filter(|(_, u)| u.contains(id)).map(|(i, _)| *i).collect();
        }
        vec![]
    }
}

fn is_candidate(name: &str) -> bool {
    !(name.starts_with('.') || name.ends_with(".partial") || captare_core::config::ArchiveFormat::from_file_name(name).is_some() || name.ends_with(".age"))
}

#[allow(clippy::too_many_arguments)]
fn walk(env: &Env, id: &str, cancel: &AtomicBool, dir: &Dir, is_root: bool, depth: usize, cutoff: SystemTime, ours: &Ours, out: &mut Vec<RemoteGroup>, seen: &mut usize) -> Result<()> {
    if depth > MAX_DEPTH || *seen > MAX_ENTRIES || cancel.load(Ordering::Relaxed) {
        return Ok(());
    }
    let entries = env.with(id, None, cancel, |reg, ctx| browse::list(reg, id, ctx, &dir.path))?;
    *seen += entries.len();
    let (subdirs, files): (Vec<_>, Vec<_>) = entries.into_iter().partition(|e| e.is_dir);
    // Files with no date can't be judged; files not uploaded by Captare aren't ours.
    let all_files = files.len();
    let files: Vec<RemoteEntry> = files.into_iter().filter(|f| is_candidate(&f.name) && f.modified.is_some() && !ours.ids(f).is_empty()).collect();
    let old = |f: &RemoteEntry| f.modified.is_some_and(|m| SystemTime::from(m) < cutoff);
    if !is_root && subdirs.is_empty() && !files.is_empty() && files.len() == all_files && files.iter().all(old) {
        let parent = Dir { path: browse::parent(&dir.path), display: dir.display.rsplit_once('/').map(|(a, _)| a.to_string()).unwrap_or_default() };
        // Google Drive paths are IDs: the parent is not known from the path, so the
        // folder's files are packed per month inside it instead.
        if id != "google_drive" {
            let stem = dir.display.rsplit('/').next().unwrap_or(&dir.display).to_string();
            out.push(RemoteGroup { dir: parent, stem, members: files });
            return Ok(());
        }
    }
    let mut months: BTreeMap<(i32, u32), Vec<RemoteEntry>> = BTreeMap::new();
    for f in files {
        let d: chrono::DateTime<Local> = f.modified.expect("filtered").into();
        months.entry((d.year(), d.month())).or_default().push(f);
    }
    for ((y, m), members) in months {
        let (ny, nm) = if m == 12 { (y + 1, 1) } else { (y, m + 1) };
        let end = Local.with_ymd_and_hms(ny, nm, 1, 0, 0, 0).earliest().map(SystemTime::from);
        if end.is_some_and(|e| e <= cutoff) {
            out.push(RemoteGroup { dir: dir.clone(), stem: format!("{y}-{m:02}"), members });
        }
    }
    for s in subdirs {
        let sub = Dir { path: s.path.clone(), display: if dir.display.is_empty() { s.name.clone() } else { format!("{}/{}", dir.display, s.name) } };
        walk(env, id, cancel, &sub, false, depth + 1, cutoff, ours, out, seen)?;
    }
    Ok(())
}

/// Archive the old files Captare uploaded to destination `id`.
pub fn run_destination(env: &Env, id: &str, opts: &Options, history: &Mutex<History>, cancel: &AtomicBool, progress: &dyn Fn(&str), s: &mut Summary) {
    let dest_name = env.name(id);
    let fail = |s: &mut Summary, what: &str, e: anyhow::Error| {
        log::error!("archiving on {id}: {what}: {e:#}");
        s.errors.push(format!("{dest_name}: {what}: {e:#}"));
    };
    // History names a destination as the destination calls itself.
    let ours = match Ours::load(history, &dest_name) {
        Ok(o) => o,
        Err(e) => return fail(s, "History", e),
    };
    let days = env.config.archive.older_than_days.max(1);
    let cutoff = SystemTime::now() - std::time::Duration::from_secs(u64::from(days) * 86_400);
    let root = Dir { path: start_folder(id, &env.config.uploader_options(id)), display: String::new() };
    let root = Dir { display: if id == "google_drive" { String::new() } else { root.path.clone() }, ..root };
    let mut groups = Vec::new();
    if let Err(e) = walk(env, id, cancel, &root, true, 0, cutoff, &ours, &mut groups, &mut 0) {
        return fail(s, "listing", e);
    }
    let work = crate::archiving::scratch_dir().join("remote-work");
    for g in groups {
        if cancel.load(Ordering::Relaxed) {
            s.errors.push(crate::i18n::tr("Cancelled").to_string());
            break;
        }
        progress(&format!("{dest_name}: {}", g.stem));
        let _ = std::fs::remove_dir_all(&work);
        let label = if g.dir.display.is_empty() { g.stem.clone() } else { format!("{}/{}", g.dir.display, g.stem) };
        match pack_group(env, id, &g, opts, history, &ours, cancel, &work) {
            Ok((made, removed, kept, bytes_in)) => {
                s.archives += 1;
                s.files += removed;
                s.kept += kept;
                s.bytes_in += bytes_in;
                s.bytes_out += made.size;
                if env.config.archive.encryption == captare_core::config::ArchiveEncryption::PostQuantum && made.key_kind == Some(archive::KeyKind::Classic) {
                    s.classic_fallback = true;
                }
            }
            Err(e) => fail(s, &label, e),
        }
    }
    let _ = std::fs::remove_dir_all(&work);
}

#[allow(clippy::too_many_arguments)]
fn pack_group(env: &Env, id: &str, g: &RemoteGroup, opts: &Options, history: &Mutex<History>, ours: &Ours, cancel: &AtomicBool, work: &Path) -> Result<(archive::Archived, usize, usize, u64)> {
    let files_dir = work.join("files");
    let out_dir = work.join("out");
    captare_core::fsutil::ensure_private_dir(&files_dir)?;
    captare_core::fsutil::ensure_private_dir(&out_dir)?;
    // Download every file, with its date, under a unique name.
    let mut members = Vec::with_capacity(g.members.len());
    let mut used = HashSet::new();
    for (i, e) in g.members.iter().enumerate() {
        let mut name = e.name.clone();
        if !used.insert(name.to_lowercase()) {
            name = format!("{i}-{}", e.name);
            used.insert(name.to_lowercase());
        }
        let local = files_dir.join(&name);
        env.with(id, None, cancel, |reg, ctx| browse::download(reg, id, ctx, &e.path, &local)).with_context(|| format!("downloading {}", e.name))?;
        let size = std::fs::metadata(&local)?.len();
        if e.size.is_some_and(|s| s != size) {
            bail!("{} downloaded with a different size", e.name);
        }
        let modified = SystemTime::from(e.modified.ok_or_else(|| anyhow!("{} has no date", e.name))?);
        std::fs::File::options().write(true).open(&local)?.set_modified(modified)?;
        members.push(Member { path: local, name, size, modified });
    }
    // Pick a name not taken on the destination, then pack under it.
    let listed = env.with(id, None, cancel, |reg, ctx| browse::list(reg, id, ctx, &g.dir.path))?;
    let taken: HashSet<String> = listed.iter().map(|e| e.name.to_lowercase()).collect();
    let mut stem = g.stem.clone();
    let ext = |stem: &str| {
        let probe = Group { dir: out_dir.clone(), stem: stem.to_string(), members: vec![], folder: None };
        archive::file_name(&probe, opts)
    };
    let mut n = 2;
    while taken.contains(&ext(&stem).to_lowercase()) {
        stem = format!("{} ({n})", g.stem);
        n += 1;
    }
    let group = Group { dir: out_dir.clone(), stem, members, folder: None };
    let made = archive::make(&group, opts, cancel)?;
    let archive_name = made.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    // Upload next to the files and check it arrived whole.
    let options = browse::upload_options(id, &env.config.uploader_options(id), &g.dir.path).ok_or_else(|| anyhow!("this destination can't upload into a chosen folder"))?;
    let data = UploadData::File { path: made.path.clone(), name: archive_name.clone(), mime: "application/octet-stream".into() };
    env.with(id, Some(&options), cancel, |reg, ctx| captare_upload::upload(reg, id, ctx, &data)).context("uploading the archive")?;
    let listed = env.with(id, None, cancel, |reg, ctx| browse::list(reg, id, ctx, &g.dir.path))?;
    let up = listed
        .iter()
        .find(|e| !e.is_dir && e.name == archive_name)
        .ok_or_else(|| anyhow!("the uploaded archive {archive_name} isn't on the destination"))?;
    if up.size.is_some_and(|s| s != made.size) {
        bail!("the uploaded archive {archive_name} has the wrong size; the originals were kept");
    }
    // Record where every file went, then delete the originals.
    // A key for the archive (shown through [`label`]): `<destination id>:/<folder>/<name>`.
    let display = if g.dir.display.is_empty() { format!("{id}:/{archive_name}") } else { format!("{id}:/{}/{archive_name}", g.dir.display) };
    let remote = RemoteArchive { dest: id.to_string(), path: up.path.clone() };
    let mut rows = Vec::new();
    for (e, m) in g.members.iter().zip(&group.members) {
        let base = ArchivedFile {
            id: 0,
            archive: PathBuf::from(&display),
            member: m.name.clone(),
            kind: kind_of(&m.name),
            size: m.size,
            modified: m.modified.into(),
            history_id: None,
            remote: Some(remote.clone()),
        };
        let ids = ours.ids(e);
        if ids.is_empty() {
            rows.push(base);
        } else {
            rows.extend(ids.into_iter().map(|h| ArchivedFile { history_id: Some(h), ..base.clone() }));
        }
    }
    history.lock().map_err(|_| anyhow!("the history database is unavailable"))?.add_archived(&rows)?;
    crate::archiving::set_has_archives();
    let (mut removed, mut kept) = (0, 0);
    for e in &g.members {
        match env.with(id, None, cancel, |reg, ctx| browse::delete(reg, id, ctx, &e.path)) {
            Ok(()) => removed += 1,
            Err(err) => {
                log::warn!("deleting {} on {id}: {err:#}", e.name);
                kept += 1;
            }
        }
    }
    let bytes = group.bytes();
    let _ = std::fs::remove_file(&made.path);
    Ok((made, removed, kept, bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn set_up_accounts_can_be_archived() {
        let mut config = Config::default();
        let mut o = toml::Table::new();
        o.insert("host".into(), toml::Value::String("127.0.0.1".into()));
        o.insert("username".into(), toml::Value::String("me".into()));
        config.uploaders.insert("ftp@Work".into(), o);
        config.uploaders.insert("ftp@Empty".into(), toml::Table::new());
        let mut registry = Registry::new(vec![]);
        registry.add_accounts(config.uploaders.keys().map(String::as_str));
        let ids: Vec<String> = usable(&registry, &config, &Secrets::default()).into_iter().map(|(id, _)| id).collect();
        assert!(ids.contains(&"ftp@Work".to_string()), "{ids:?}");
        // Listed only once set up, like any destination.
        assert!(!ids.contains(&"ftp@Empty".to_string()));
        assert!(!ids.contains(&"ftp".to_string()));
    }

    #[test]
    fn start_folder_takes_the_fixed_part() {
        let t = |id: &str, k: &str, v: &str| {
            let mut o = toml::Table::new();
            o.insert(k.into(), toml::Value::String(v.into()));
            start_folder(id, &o)
        };
        assert_eq!(t("s3", "path", "shots/%y/%mo/"), "shots");
        assert_eq!(t("s3", "path", "%y"), "");
        assert_eq!(t("ftp", "subfolder", "/pub/caps/"), "pub/caps");
        assert_eq!(t("google_drive", "folder_id", "1AbC"), "1AbC");
        assert_eq!(start_folder("webdav", &toml::Table::new()), "");
        assert_eq!(t("ftp@Work", "subfolder", "/work/%y"), "work");
        assert_eq!(t("google_drive@Home", "folder_id", "1XyZ"), "1XyZ");
    }
}
