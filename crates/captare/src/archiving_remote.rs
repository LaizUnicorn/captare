//! Archiving old captures kept on destinations (S3, FTP/SFTP, WebDAV, Google Drive, …).
//!
//! Only files Captare uploaded (known to History by their full link, or by the folder, name
//! and size they were uploaded with) are touched. A period
//! folder whose files are all old becomes one archive beside it; loose files are packed
//! per month once the whole month is old, as on this computer. Each group is downloaded
//! into a private folder, packed and verified like a local archive, uploaded next to the
//! files, checked on the destination (name and size), recorded, and only then are the
//! originals deleted there, if they are still the files that were downloaded.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::SystemTime;

use anyhow::{anyhow, bail, Context as _, Result};
use captare_core::config::{Config, Secrets, UploadSettings};
use captare_core::fsutil::sanitize_file_name;
use captare_core::history::{ArchivedFile, History, RemoteArchive, Uploaded};
use captare_core::naming::{self, NameContext};
use captare_tools::archive::{self, Group, Member, Options, Removed};
use captare_upload::browse::{self, RemoteEntry};
use captare_upload::{Registry, UploadContext, UploadData};
use chrono::{Datelike, Local, TimeZone};

use crate::archiving::{kind_of, ArchivedBefore, Summary};
use crate::trail::{level, ms};

/// Folders deeper than this below the start folder are left alone.
const MAX_DEPTH: usize = 16;
/// Listing stops after this many entries per destination.
const MAX_ENTRIES: usize = 50_000;
/// The most one archive holds: opening a file in it downloads the whole archive. Captare
/// before 0.1.6 opens none over 2 GB, so it stays below that even when nothing in it gets
/// smaller.
const MAX_GROUP: u64 = (2 << 30) / 16 * 15;
/// Originals deleted between two checks that they are unchanged.
const DELETE_BATCH: usize = 25;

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

    pub(crate) fn with<R>(&self, id: &str, options: Option<&toml::Table>, cancel: &AtomicBool, f: impl FnOnce(&Registry, &UploadContext) -> R) -> R {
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
        let t = std::time::Instant::now();
        self.with(&r.dest, None, &cancel, |reg, ctx| browse::download(reg, &r.dest, ctx, &r.path, dest))?;
        log::debug!("archive on {} downloaded to {} in {} ms", r.dest, dest.display(), ms(t));
        Ok(())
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

/// The service of a destination: an extra account (`ftp@Work`) works like its service.
fn service(id: &str) -> &str {
    id.rsplit_once('@').map(|(b, _)| b).filter(|b| browse::supports_browse(b)).unwrap_or(id)
}

/// The option with the folder Captare uploads to.
fn folder_option(id: &str) -> &'static str {
    match service(id) {
        "ftp" => "subfolder",
        "google_drive" => "folder_id",
        _ => "path",
    }
}

/// The folder Captare uploads to on `id` (the fixed part of its folder option), where the
/// walk starts. `""` is the destination's root.
pub(crate) fn start_folder(id: &str, options: &toml::Table) -> String {
    let v = options.get(folder_option(id)).and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
    if service(id) == "google_drive" {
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
    /// Where the archive goes.
    dir: Dir,
    /// Where the files are.
    from: Dir,
    stem: String,
    members: Vec<RemoteEntry>,
}

/// A link's host and decoded path, without its query: `cdn.example.com/2026/a b.png`.
fn link_key(url: &str) -> Option<String> {
    let rest = url.trim().split_once("://")?.1;
    let rest = rest.split(['?', '#']).next()?;
    let (host, path) = rest.split_once('/')?;
    let host = host.rsplit('@').next()?.to_ascii_lowercase();
    (!host.is_empty()).then(|| format!("{host}/{}", percent_decode(path)))
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && let Ok(v) = u8::from_str_radix(std::str::from_utf8(&b[i + 1..i + 3]).unwrap_or(""), 16)
        {
            out.push(v);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Which listed files are Captare's own uploads.
struct Ours {
    uploads: Vec<Uploaded>,
    /// Indexes into `uploads` by [`link_key`].
    links: HashMap<String, Vec<usize>>,
    /// The same by the name on the destination.
    names: HashMap<String, Vec<usize>>,
    /// What History calls this destination.
    host: String,
    google_drive: bool,
    /// The folder option (a template).
    folder: String,
    /// Links leave the folder out, so the same link can mean files in several folders.
    folder_not_in_links: bool,
}

impl Ours {
    fn load(env: &Env, id: &str, history: &Mutex<History>) -> Result<Ours> {
        let uploads = history.lock().map_err(|_| anyhow!("the history database is unavailable"))?.uploads()?;
        let key = folder_option(id);
        let default = env.registry.get(id).and_then(|u| u.fields().into_iter().find(|f| f.key == key).map(|f| f.default)).unwrap_or("");
        let (folder, folder_not_in_links) = env.with(id, None, &AtomicBool::new(false), |_, ctx| {
            let folder = ctx.opt_explicit(key, default).replace("%host", ctx.opt("host").trim());
            (folder, service(id) == "ftp" && !ctx.opt("http_home").trim().is_empty() && !ctx.opt_bool("http_home_add_subfolder", true))
        });
        Ok(Self::new(uploads, env.name(id), service(id) == "google_drive", folder, folder_not_in_links))
    }

    fn new(uploads: Vec<Uploaded>, host: String, google_drive: bool, folder: String, folder_not_in_links: bool) -> Ours {
        let (mut links, mut names) = (HashMap::<_, Vec<usize>>::new(), HashMap::<_, Vec<usize>>::new());
        for (i, u) in uploads.iter().enumerate() {
            if let Some(k) = u.url.as_deref().and_then(link_key) {
                links.entry(k).or_default().push(i);
            }
            if let Some(n) = &u.remote_name {
                names.entry(n.clone()).or_default().push(i);
            }
        }
        Ours { uploads, links, names, host, google_drive, folder, folder_not_in_links }
    }

    /// The upload went to exactly this path (its folder at the time and its name), and
    /// the file there has its size.
    fn went_to(&self, u: &Uploaded, e: &RemoteEntry) -> bool {
        let folder = naming::expand_at(&self.folder, &NameContext::default(), u.created);
        let mut path: Vec<String> = folder.split(['/', '\\']).filter(|s| !s.is_empty() && *s != "." && *s != "..").map(sanitize_file_name).collect();
        path.push(e.name.clone());
        u.remote_name.as_deref() == Some(e.name.as_str()) && u.size.is_some() && u.size == e.size && path.join("/") == e.path
    }

    /// History entries of a file on the destination: those whose link is this file's
    /// link, host and whole path, or that were uploaded to exactly its path. A name alone
    /// never counts: the user's own files can have it too.
    fn ids(&self, e: &RemoteEntry) -> Vec<i64> {
        if self.google_drive {
            // The path is the file's ID, which its links hold.
            let is_id = |u: &str| u.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-')).any(|t| t == e.path);
            let google = |u: &str| link_key(u).is_some_and(|k| k.split('/').next().is_some_and(|h| h.ends_with(".google.com")));
            return self.uploads.iter().filter(|u| e.path.len() >= 16 && u.url.as_deref().is_some_and(|l| google(l) && is_id(l))).map(|u| u.id).collect();
        }
        let mut ids = Vec::new();
        if let Some(key) = e.public_url.as_deref().and_then(link_key) {
            let whole = !self.folder_not_in_links && key.ends_with(&format!("/{}", e.path));
            // "Remove file extension from URL": the name tells `a.png` from `a.jpg`.
            let stem = e.path.rsplit_once('.').map(|(p, _)| p).filter(|_| e.name.contains('.'));
            let no_ext = !self.folder_not_in_links && stem.is_some_and(|p| key.ends_with(&format!("/{p}")));
            for &i in self.links.get(&key).into_iter().flatten() {
                let u = &self.uploads[i];
                if whole || no_ext && u.remote_name.as_deref() == Some(e.name.as_str()) || self.went_to(u, e) {
                    ids.push(u.id);
                }
            }
        }
        for &i in self.names.get(&e.name).into_iter().flatten() {
            let u = &self.uploads[i];
            if u.host.as_deref() == Some(self.host.as_str()) && !ids.contains(&u.id) && self.went_to(u, e) {
                ids.push(u.id);
            }
        }
        ids
    }
}

/// The date can be used: servers that don't tell it give none, or the start of 1970.
fn is_dated(e: &RemoteEntry) -> bool {
    e.modified.is_some_and(|m| m.timestamp() > 2 * 86_400)
}

fn is_candidate(name: &str) -> bool {
    !(name.starts_with('.') || name.ends_with(".partial") || captare_core::config::ArchiveFormat::from_file_name(name).is_some() || name.ends_with(".age"))
}

#[allow(clippy::too_many_arguments)]
fn walk(env: &Env, id: &str, cancel: &AtomicBool, dir: &Dir, is_root: bool, depth: usize, cutoff: SystemTime, ours: &Ours, out: &mut Vec<RemoteGroup>, seen: &mut usize) -> Result<()> {
    if cancel.load(Ordering::Relaxed) {
        return Ok(());
    }
    if depth > MAX_DEPTH || *seen > MAX_ENTRIES {
        log::log!(level(log::Level::Warn), "folder /{} on {id} left out: {}", dir.display, if depth > MAX_DEPTH { format!("more than {MAX_DEPTH} levels down") } else { format!("more than {MAX_ENTRIES} entries were listed") });
        return Ok(());
    }
    let entries = env.with(id, None, cancel, |reg, ctx| browse::list(reg, id, ctx, &dir.path))?;
    *seen += entries.len();
    let (subdirs, files): (Vec<_>, Vec<_>) = entries.into_iter().partition(|e| e.is_dir);
    // Files with no date can't be judged, and without a size a change wouldn't show;
    // files not uploaded by Captare aren't ours.
    let all_files = files.len();
    let files: Vec<RemoteEntry> = files.into_iter().filter(|f| is_candidate(&f.name) && is_dated(f) && f.size.is_some() && !ours.ids(f).is_empty()).collect();
    let old = |f: &RemoteEntry| f.modified.is_some_and(|m| SystemTime::from(m) < cutoff);
    log::debug!(
        "folder /{} on {id}: {all_files} files and {} folders; {} files are Captare's uploads, {} of them old enough",
        dir.display,
        subdirs.len(),
        files.len(),
        files.iter().filter(|f| old(f)).count()
    );
    if !is_root && subdirs.is_empty() && !files.is_empty() && files.len() == all_files && files.iter().all(old) {
        let parent = Dir { path: browse::parent(&dir.path), display: dir.display.rsplit_once('/').map(|(a, _)| a.to_string()).unwrap_or_default() };
        // Google Drive paths are IDs: the parent is not known from the path, so the
        // folder's files are packed per month inside it instead.
        if service(id) != "google_drive" {
            let stem = dir.display.rsplit('/').next().unwrap_or(&dir.display).to_string();
            out.push(RemoteGroup { dir: parent, from: dir.clone(), stem, members: files });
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
            out.push(RemoteGroup { dir: dir.clone(), from: dir.clone(), stem: format!("{y}-{m:02}"), members });
        }
    }
    for s in subdirs {
        let sub = Dir { path: s.path.clone(), display: if dir.display.is_empty() { s.name.clone() } else { format!("{}/{}", dir.display, s.name) } };
        walk(env, id, cancel, &sub, false, depth + 1, cutoff, ours, out, seen)?;
    }
    Ok(())
}

/// Cut `members` into parts of at most `max` bytes; also how many files are larger than that.
fn parts(members: Vec<RemoteEntry>, max: u64) -> (Vec<Vec<RemoteEntry>>, usize) {
    let (mut out, mut part, mut bytes, mut too_large) = (Vec::new(), Vec::new(), 0, 0);
    for e in members {
        let size = e.size.unwrap_or(0);
        if size > max {
            too_large += 1;
            continue;
        }
        if bytes + size > max {
            out.push(std::mem::take(&mut part));
            bytes = 0;
        }
        bytes += size;
        part.push(e);
    }
    if !part.is_empty() {
        out.push(part);
    }
    (out, too_large)
}

/// `e` is in the listing just as it was when it was downloaded.
fn unchanged(listed: &[RemoteEntry], e: &RemoteEntry) -> bool {
    listed.iter().any(|n| !n.is_dir && n.path == e.path && n.size.is_some() && n.size == e.size && is_dated(n) && n.modified == e.modified)
}

/// Delete archived originals, each only while it is still the file that was archived.
fn delete_originals(env: &Env, id: &str, from: &Dir, members: &[RemoteEntry], cancel: &AtomicBool) -> Removed {
    let mut r = Removed::default();
    for batch in members.chunks(DELETE_BATCH) {
        let listed = match env.with(id, None, cancel, |reg, ctx| browse::list(reg, id, ctx, &from.path)) {
            Ok(l) => l,
            Err(e) => {
                log::warn!("checking archived files on {id}: {e:#}");
                r.failed += batch.len();
                continue;
            }
        };
        for e in batch {
            if !unchanged(&listed, e) {
                log::warn!("{} on {id} changed while it was archived and was kept", e.name);
                r.kept += 1;
                continue;
            }
            match env.with(id, None, cancel, |reg, ctx| browse::delete(reg, id, ctx, &e.path)) {
                Ok(()) => r.files += 1,
                Err(err) => {
                    log::warn!("deleting {} on {id}: {err:#}", e.name);
                    r.failed += 1;
                }
            }
        }
    }
    r
}

/// The name an archive on a destination is recorded under (shown through [`label`]):
/// `<destination id>:/<folder>/<name>`.
fn archive_key(id: &str, dir: &Dir, name: &str) -> String {
    if dir.display.is_empty() { format!("{id}:/{name}") } else { format!("{id}:/{}/{name}", dir.display) }
}

/// Split a group's files into those already in an archive that is still there, as large as
/// it was (an earlier run couldn't delete them), and the rest.
fn split_archived(env: &Env, id: &str, g: &RemoteGroup, known: &ArchivedBefore, cancel: &AtomicBool) -> Result<(Vec<RemoteEntry>, Vec<RemoteEntry>)> {
    let archives = |e: &RemoteEntry| -> Vec<&ArchivedFile> {
        let date = e.modified.map(|m| m.timestamp_millis()).unwrap_or_default();
        let here = |f: &&ArchivedFile| {
            let key = f.archive.to_string_lossy();
            let name = key.rsplit('/').next().unwrap_or_default();
            key == archive_key(id, &g.dir, name) && archive::is_named_for(name, &g.stem)
        };
        known.get(&(e.name.clone(), e.size.unwrap_or(0), date)).into_iter().flatten().filter(here).collect()
    };
    if g.members.iter().all(|e| archives(e).is_empty()) {
        return Ok((vec![], g.members.clone()));
    }
    let listed = env.with(id, None, cancel, |reg, ctx| browse::list(reg, id, ctx, &g.dir.path))?;
    let there = |f: &ArchivedFile| f.remote.as_ref().is_some_and(|r| r.size.is_some() && listed.iter().any(|e| !e.is_dir && e.path == r.path && e.size == r.size));
    Ok(g.members.iter().cloned().partition(|e| archives(e).into_iter().any(there)))
}

/// Archive the old files Captare uploaded to destination `id`.
pub fn run_destination(env: &Env, id: &str, opts: &Options, history: &Mutex<History>, cancel: &AtomicBool, progress: &dyn Fn(&str), s: &mut Summary) {
    let dest_name = env.name(id);
    let t = std::time::Instant::now();
    let fail = |s: &mut Summary, what: &str, e: anyhow::Error| {
        log::error!("archiving on {id}: {what}: {e:#}");
        s.errors.push(format!("{dest_name}: {what}: {e:#}"));
    };
    // History names a destination as the destination calls itself.
    let loaded = Ours::load(env, id, history).and_then(|o| Ok((o, crate::archiving::archived_before(history, Some(id))?)));
    let (ours, known) = match loaded {
        Ok(l) => l,
        Err(e) => return fail(s, "History", e),
    };
    let days = env.config.archive.older_than_days.max(1);
    let cutoff = archive::cutoff(days);
    let root = Dir { path: start_folder(id, &env.config.uploader_options(id)), display: String::new() };
    let root = Dir { display: if service(id) == "google_drive" { String::new() } else { root.path.clone() }, ..root };
    let mut groups = Vec::new();
    if let Err(e) = walk(env, id, cancel, &root, true, 0, cutoff, &ours, &mut groups, &mut 0) {
        return fail(s, "listing", e);
    }
    log::info!("archiving on {id} from folder /{}: {} archive(s) to make (listed in {} ms)", root.display, groups.len(), ms(t));
    let work = crate::archiving::work_dir().join("remote");
    for g in groups {
        let label = if g.dir.display.is_empty() { g.stem.clone() } else { format!("{}/{}", g.dir.display, g.stem) };
        let (again, new) = match split_archived(env, id, &g, &known, cancel) {
            Ok(split) => split,
            Err(e) => {
                fail(s, &label, e);
                continue;
            }
        };
        let count = |s: &mut Summary, r: Removed| {
            s.files += r.files;
            s.kept += r.kept;
            s.not_deleted += r.failed;
        };
        if !again.is_empty() {
            log::info!("{label} on {id}: {} files are in an archive already; only deleting them", again.len());
            count(s, delete_originals(env, id, &g.from, &again, cancel));
        }
        let (parts, too_large) = parts(new, MAX_GROUP);
        s.too_large += too_large;
        if too_large > 0 {
            log::log!(level(log::Level::Warn), "{label} on {id}: {too_large} files are over {MAX_GROUP} bytes and stay as they are");
        }
        for members in parts {
            if cancel.load(Ordering::Relaxed) {
                log::info!("archiving was cancelled before {label} on {id}");
                s.errors.push(crate::i18n::tr("Cancelled").to_string());
                let _ = std::fs::remove_dir_all(&work);
                return;
            }
            progress(&format!("{dest_name}: {}", g.stem));
            let _ = std::fs::remove_dir_all(&work);
            let part = RemoteGroup { members, ..g.clone() };
            match pack_group(env, id, &part, opts, history, &ours, cancel, &work) {
                Ok((made, removed, bytes_in)) => {
                    s.archives += 1;
                    count(s, removed);
                    s.bytes_in += bytes_in;
                    s.bytes_out += made.size;
                    if env.config.archive.encryption == captare_core::config::ArchiveEncryption::PostQuantum && made.key_kind == Some(archive::KeyKind::Classic) {
                        s.classic_fallback = true;
                    }
                }
                Err(e) => fail(s, &label, e),
            }
        }
    }
    let _ = std::fs::remove_dir_all(&work);
}

/// Read `up` back from destination `id` and compare it with `local`, byte for byte.
pub fn same_there(env: &Env, id: &str, up: &RemoteEntry, local: &Path, work: &Path, cancel: &AtomicBool) -> Result<()> {
    use captare_tools::hash::{hash_file, Algorithm::Blake3};
    let back = work.join("check.tmp");
    let same = (|| {
        env.with(id, None, cancel, |reg, ctx| browse::download(reg, id, ctx, &up.path, &back)).with_context(|| format!("reading {} back", up.name))?;
        Ok(hash_file(Blake3, &back, &|_, _| {}, cancel)? == hash_file(Blake3, local, &|_, _| {}, cancel)?)
    })();
    let _ = std::fs::remove_file(&back);
    match same {
        Ok(true) => Ok(()),
        Ok(false) => bail!("{} arrived damaged", up.name),
        Err(e) => Err(e),
    }
}

#[allow(clippy::too_many_arguments)]
fn pack_group(env: &Env, id: &str, g: &RemoteGroup, opts: &Options, history: &Mutex<History>, ours: &Ours, cancel: &AtomicBool, work: &Path) -> Result<(archive::Archived, Removed, u64)> {
    let t = std::time::Instant::now();
    log::debug!("downloading {} files ({} bytes) of {} from {id}", g.members.len(), g.members.iter().filter_map(|e| e.size).sum::<u64>(), g.stem);
    let files_dir = work.join("files");
    let out_dir = work.join("out");
    captare_core::fsutil::ensure_private_dir(&files_dir)?;
    captare_core::fsutil::ensure_private_dir(&out_dir)?;
    // Download every file, with its date, under a unique name.
    let mut members = Vec::with_capacity(g.members.len());
    let mut used = HashSet::new();
    for (i, e) in g.members.iter().enumerate() {
        let base = captare_core::fsutil::sanitize_file_name(&e.name);
        let mut name = base.clone();
        if !used.insert(name.to_lowercase()) {
            name = format!("{i}-{base}");
            used.insert(name.to_lowercase());
        }
        let local = captare_core::fsutil::safe_join(&files_dir, &name)?;
        env.with(id, None, cancel, |reg, ctx| browse::download(reg, id, ctx, &e.path, &local)).with_context(|| format!("downloading {}", e.name))?;
        let size = std::fs::metadata(&local)?.len();
        if e.size.is_some_and(|s| s != size) {
            bail!("{} downloaded with a different size", e.name);
        }
        let modified = SystemTime::from(e.modified.ok_or_else(|| anyhow!("{} has no date", e.name))?);
        std::fs::File::options().write(true).open(&local)?.set_modified(modified)?;
        members.push(Member { path: local, name, size, modified, may_go: false });
    }
    // Pick a name not taken on the destination.
    let listed = env.with(id, None, cancel, |reg, ctx| browse::list(reg, id, ctx, &g.dir.path))?;
    let taken: HashSet<String> = listed.iter().map(|e| e.name.to_lowercase()).collect();
    let archive_name = archive::free_file_name(&g.stem, &archive::extension(opts), |n| taken.contains(&n.to_lowercase()));
    let group = Group { dir: out_dir, stem: g.stem.clone(), members, folder: None };
    log::debug!("{} files downloaded after {} ms; packing them", group.members.len(), ms(t));
    let made = archive::make(&group, opts, cancel)?;
    log::debug!("{archive_name} made ({} bytes) after {} ms; uploading it to {id}", made.size, ms(t));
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
    // The originals are deleted below: only once every byte of the archive is known to be there.
    same_there(env, id, up, &made.path, work, cancel).context("checking the uploaded archive; the originals were kept")?;
    log::debug!("{archive_name} is whole on {id} ({} ms)", ms(t));
    // Record where every file went, then delete the originals.
    let display = archive_key(id, &g.dir, &archive_name);
    let remote = RemoteArchive { dest: id.to_string(), path: up.path.clone(), size: Some(made.size) };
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
    let recorded = history.lock().map_err(|_| anyhow!("the history database is unavailable")).and_then(|h| Ok(h.add_archived(&rows)?));
    if let Err(e) = recorded {
        // Nothing would find the files in it: the next run makes it again.
        if let Err(e) = env.with(id, None, cancel, |reg, ctx| browse::delete(reg, id, ctx, &up.path)) {
            log::log!(level(log::Level::Warn), "the unrecorded archive {archive_name} is still on {id}: {e:#}");
        }
        return Err(e);
    }
    crate::archiving::set_has_archives();
    let removed = delete_originals(env, id, &g.from, &g.members, cancel);
    let bytes = group.bytes();
    log::info!("archived {} files on {id} into {archive_name}: {bytes} → {} bytes in {} ms; originals: {} deleted, {} changed and kept, {} not deleted", group.members.len(), made.size, ms(t), removed.files, removed.kept, removed.failed);
    let _ = std::fs::remove_file(&made.path);
    Ok((made, removed, bytes))
}

/// The archive on this computer: itself, or a private copy downloaded once per session
/// from its destination.
pub fn local_copy(archive: &Path, remote: Option<&RemoteArchive>, env: &Env) -> anyhow::Result<PathBuf> {
    let Some(r) = remote else { return Ok(archive.to_path_buf()) };
    let key = {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        r.hash(&mut h);
        format!("{:016x}", h.finish())
    };
    let dir = crate::archiving::scratch_dir().join("remote").join(key);
    captare_core::fsutil::ensure_private_dir(&dir)?;
    let name = archive.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "archive".into());
    let path = dir.join(captare_core::fsutil::sanitize_file_name(&name));
    // One download at a time: two files of the same archive would both write it.
    static DOWNLOAD: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _one = DOWNLOAD.lock().unwrap_or_else(|e| e.into_inner());
    if !path.is_file() {
        let tmp = dir.join(".download.partial");
        env.download(r, &tmp)?;
        std::fs::rename(&tmp, &path)?;
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    use captare_core::config::{ArchiveFormat, ArchiveLevel};
    use captare_core::history::{EntryKind, HistoryEntry};
    use std::time::Duration;

    fn entry(path: &str, url: Option<&str>) -> RemoteEntry {
        RemoteEntry {
            name: path.rsplit('/').next().unwrap().into(),
            path: path.into(),
            is_dir: false,
            size: Some(5),
            modified: chrono::Utc.timestamp_opt(1_700_000_000, 0).single(),
            public_url: url.map(str::to_string),
        }
    }

    fn upload(id: i64, host: &str, url: Option<&str>, name: &str) -> Uploaded {
        let created = Local.with_ymd_and_hms(2026, 5, 4, 12, 0, 0).unwrap();
        Uploaded { id, created, url: url.map(str::to_string), host: Some(host.into()), remote_name: Some(name.into()), size: Some(5) }
    }

    #[test]
    fn only_the_whole_link_makes_a_file_ours() {
        let ups = vec![
            upload(1, "Imgur", Some("https://i.imgur.com/logo.png"), "logo.png"),
            upload(2, "S3", Some("https://CDN.example.com/2026/05/a%20b.png?X-Amz-Expires=60"), "a b.png"),
            upload(3, "S3", Some("https://cdn.example.com/2026/05/logo.png"), "logo.png"),
        ];
        let ours = Ours::new(ups, "S3-compatible storage".into(), false, "%y/%mo".into(), false);
        let ids = |p: &str| ours.ids(&entry(p, Some(&format!("https://cdn.example.com/{}", p.replace(' ', "%20")))));
        assert_eq!(ids("2026/05/a b.png"), [2]);
        assert_eq!(ids("2026/05/logo.png"), [3]);
        // The same name elsewhere, or on another host, is the user's own.
        assert!(ids("logo.png").is_empty());
        assert!(ids("site/img/logo.png").is_empty());
        assert!(ours.ids(&entry("2026/05/logo.png", Some("https://other.example/2026/05/logo.png"))).is_empty());
        // A link template without the path is every file's link.
        let same = vec![upload(1, "WebDAV", Some("https://files.example/view"), "a.png")];
        let ours = Ours::new(same, "WebDAV / Nextcloud".into(), false, "x".into(), false);
        assert!(ours.ids(&entry("mine/view.txt", Some("https://files.example/view"))).is_empty());
    }

    #[test]
    fn links_without_the_folder_or_extension_need_more() {
        let link = Some("https://i.example/a.png");
        let ours = Ours::new(vec![upload(1, "FTP", link, "a.png")], "FTP / FTPS / SFTP".into(), false, "%y-%mo".into(), true);
        assert_eq!(ours.ids(&entry("2026-05/a.png", link)), [1]);
        assert!(ours.ids(&entry("a.png", link)).is_empty());
        assert!(ours.ids(&entry("site/a.png", link)).is_empty());
        let link = Some("https://i.example/x/a");
        let ours = Ours::new(vec![upload(1, "FTP", link, "a.png")], "FTP / FTPS / SFTP".into(), false, "x".into(), false);
        assert_eq!(ours.ids(&entry("x/a.png", link)), [1]);
        assert!(ours.ids(&entry("x/a.jpg", link)).is_empty());
    }

    #[test]
    fn uploads_without_a_usable_link_need_their_path_and_size() {
        let ups = vec![upload(1, "Dropbox", Some("https://www.dropbox.com/scl/fi/k/a.png?raw=1"), "a.png"), upload(2, "Dropbox", None, "b.png"), upload(3, "OneDrive", None, "c.png")];
        let ours = Ours::new(ups, "Dropbox".into(), false, "/Captare/%y-%mo".into(), false);
        assert_eq!(ours.ids(&entry("Captare/2026-05/a.png", None)), [1]);
        assert_eq!(ours.ids(&entry("Captare/2026-05/b.png", None)), [2]);
        assert!(ours.ids(&entry("Captare/2026-05/c.png", None)).is_empty());
        assert!(ours.ids(&entry("Captare/2026-06/a.png", None)).is_empty());
        assert!(ours.ids(&entry("a.png", None)).is_empty());
        assert!(ours.ids(&RemoteEntry { size: Some(6), ..entry("Captare/2026-05/a.png", None) }).is_empty());
    }

    #[test]
    fn google_drive_files_are_known_by_their_id() {
        let id = "1AbCdEfGhIjKlMnOpQrS";
        let ups = vec![upload(1, "Google Drive", Some("https://drive.google.com/file/d/1AbCdEfGhIjKlMnOpQrS/view"), "a.png"), upload(2, "X", Some("https://x.example/1AbCdEfGhIjKlMnOpQrS"), "a.png")];
        let ours = Ours::new(ups, "Google Drive".into(), true, String::new(), false);
        assert_eq!(ours.ids(&entry(id, None)), [1]);
        assert!(ours.ids(&entry("1AbCdEfGhIjKlMnOp", None)).is_empty());
    }

    #[test]
    fn files_without_a_date_are_not_old() {
        let at = |t: i64| RemoteEntry { modified: chrono::Utc.timestamp_opt(t, 0).single(), ..entry("a.png", None) };
        assert!(is_dated(&at(1_700_000_000)));
        assert!(!is_dated(&at(0)));
        assert!(!is_dated(&RemoteEntry { modified: None, ..at(0) }));
    }

    #[test]
    fn large_groups_are_cut_into_parts() {
        let e = |n: &str, size: u64| RemoteEntry { size: Some(size), ..entry(n, None) };
        let (p, too_large) = parts(vec![e("a", 6), e("b", 4), e("c", 1), e("huge", 11), e("d", 9), e("e", 2)], 10);
        let names: Vec<Vec<&str>> = p.iter().map(|g| g.iter().map(|e| e.name.as_str()).collect()).collect();
        assert_eq!((names, too_large), (vec![vec!["a", "b"], vec!["c", "d"], vec!["e"]], 1));
    }

    #[test]
    fn a_changed_original_is_not_deleted() {
        let e = entry("x/a.png", None);
        assert!(unchanged(std::slice::from_ref(&e), &e));
        for now in [
            RemoteEntry { size: Some(6), ..e.clone() },
            RemoteEntry { size: None, ..e.clone() },
            RemoteEntry { modified: chrono::Utc.timestamp_opt(1_700_000_001, 0).single(), ..e.clone() },
            RemoteEntry { modified: None, ..e.clone() },
            entry("x/b.png", None),
        ] {
            assert!(!unchanged(&[now], &e));
        }
    }

    /// A shared folder as the destination: what is uploaded there is archived, deleted
    /// when that was not possible before, and the user's own files stay.
    #[test]
    fn a_destination_is_archived_once() {
        let dir = tempfile::tempdir().unwrap();
        let share = dir.path().join("share");
        let put = |p: &str, data: &[u8]| {
            let p = share.join(p);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, data).unwrap();
            std::fs::File::options().write(true).open(&p).unwrap().set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(1_600_000_000)).unwrap();
        };
        put("shots/a.png", b"first");
        put("shots/own.png", b"own");
        put("logo.png", b"user's");
        let mut config = Config::default();
        let mut o = toml::Table::new();
        for (k, v) in [("directory", share.to_str().unwrap()), ("url_base", "https://i.example"), ("path", "")] {
            o.insert(k.into(), toml::Value::String(v.into()));
        }
        config.uploaders.insert("shared_folder".into(), o);
        let env = Env { registry: std::sync::Arc::new(Registry::new(vec![])), config, secrets: Secrets::default() };
        let history = Mutex::new(History::open_in_memory().unwrap());
        for url in ["https://i.example/shots/a.png", "https://i.imgur.com/logo.png", "https://elsewhere.example/shots/own.png"] {
            let mut h = HistoryEntry::new(EntryKind::Image, "x.png");
            h.url = Some(url.into());
            history.lock().unwrap().add(&h).unwrap();
        }
        let opts = Options { format: ArchiveFormat::Zip, level: ArchiveLevel::Fast, lock: archive::Lock::None };
        let run = || {
            let cancel = AtomicBool::new(false);
            let mut s = Summary::default();
            let id = "shared_folder";
            let ours = Ours::load(&env, id, &history).unwrap();
            let known = crate::archiving::archived_before(&history, Some(id)).unwrap();
            let mut groups = Vec::new();
            let root = Dir { path: String::new(), display: String::new() };
            walk(&env, id, &cancel, &root, true, 0, SystemTime::now(), &ours, &mut groups, &mut 0).unwrap();
            for g in groups {
                let (again, new) = split_archived(&env, id, &g, &known, &cancel).unwrap();
                s.files += delete_originals(&env, id, &g.from, &again, &cancel).files;
                if !new.is_empty() {
                    let (_, r, _) = pack_group(&env, id, &RemoteGroup { members: new, ..g }, &opts, &history, &ours, &cancel, &dir.path().join("work")).unwrap();
                    s.archives += 1;
                    s.files += r.files;
                }
            }
            (s.archives, s.files)
        };
        assert_eq!(run(), (1, 1));
        assert!(!share.join("shots/a.png").exists());
        assert!(share.join("shots/own.png").exists() && share.join("logo.png").exists());
        assert_eq!(run(), (0, 0));
        // As if deleting a.png had failed.
        put("shots/a.png", b"first");
        assert_eq!(run(), (0, 1));
        assert!(!share.join("shots/a.png").exists());
        let zips = || std::fs::read_dir(share.join("shots")).unwrap().flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "zip")).collect::<Vec<_>>();
        assert_eq!(zips().len(), 1);
        // The archive was cut off since: packed again rather than deleted.
        std::fs::File::options().write(true).open(&zips()[0]).unwrap().set_len(50).unwrap();
        put("shots/a.png", b"first");
        assert_eq!(run(), (1, 1));
        assert_eq!(zips().len(), 2);
    }

    /// Originals go only when what is on the destination is the archive, byte for byte.
    #[test]
    fn an_archive_is_read_back() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = Config::default();
        let mut o = toml::Table::new();
        o.insert("directory".into(), toml::Value::String(dir.path().join("share").to_str().unwrap().into()));
        config.uploaders.insert("shared_folder".into(), o);
        let env = Env { registry: std::sync::Arc::new(Registry::new(vec![])), config, secrets: Secrets::default() };
        std::fs::create_dir_all(dir.path().join("share")).unwrap();
        let made = dir.path().join("made.zip");
        std::fs::write(&made, b"12345").unwrap();
        let cancel = AtomicBool::new(false);
        for (there, ok) in [(Some(b"12345"), true), (Some(b"12346"), false), (None, false)] {
            let _ = std::fs::remove_file(dir.path().join("share/a.zip"));
            if let Some(b) = there {
                std::fs::write(dir.path().join("share/a.zip"), b).unwrap();
            }
            let r = same_there(&env, "shared_folder", &entry("a.zip", None), &made, dir.path(), &cancel);
            assert_eq!(r.is_ok(), ok, "{r:?}");
            assert!(!dir.path().join("check.tmp").exists());
        }
    }

    #[test]
    fn a_huge_age_is_no_error() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = Config::default();
        config.archive.older_than_days = u32::MAX;
        let mut o = toml::Table::new();
        o.insert("directory".into(), toml::Value::String(dir.path().to_str().unwrap().into()));
        config.uploaders.insert("shared_folder".into(), o);
        let env = Env { registry: std::sync::Arc::new(Registry::new(vec![])), config, secrets: Secrets::default() };
        let opts = Options { format: ArchiveFormat::Zip, level: ArchiveLevel::Fast, lock: archive::Lock::None };
        let mut s = Summary::default();
        run_destination(&env, "shared_folder", &opts, &Mutex::new(History::open_in_memory().unwrap()), &AtomicBool::new(false), &|_| {}, &mut s);
        assert!(s.errors.is_empty(), "{:?}", s.errors);
    }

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
