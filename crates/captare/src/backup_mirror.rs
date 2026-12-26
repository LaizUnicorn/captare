//! Backups as a mirror, the way rsync and rclone keep one: a copy of each file in the
//! backup folder or on the destination, under `Captare Mirror/` in the same layout as the
//! archives (`Screenshots/…`, `Recordings/…`, `History/…`, `Settings/…`). Each run sends
//! only new and changed files; files deleted here stay in the backup. With encryption on,
//! each file is encrypted on its own (`name.age`) with the archives' key or password, so it
//! opens alone with age. What was sent is remembered in `backup-mirror.json` (size, date,
//! and for the copies a backup makes, a hash), per place: another folder, destination or
//! encryption setting starts over.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

use anyhow::{anyhow, bail, Context as _, Result};
use captare_core::config::Config;
use captare_core::history::History;
use captare_tools::archive::{self, Lock, Member};
use captare_upload::browse;
use captare_upload::UploadData;
use serde::{Deserialize, Serialize};

use crate::backup::{Reach, Summary, Target, CANCEL};
use crate::trail::{level, ms};

/// The folder the mirror lives in.
pub const FOLDER: &str = "Captare Mirror";

/// How often the record of what was sent is saved during a run (files).
const SAVE_EVERY: usize = 50;

#[derive(Debug, Default, Serialize, Deserialize)]
struct Manifest {
    /// The place and encryption the files were sent to.
    target: String,
    files: BTreeMap<String, Seen>,
    /// For backups as archives: what the last full one was of ([`crate::backup::chain_key`]),
    /// so that another place or choice of files starts with a full one. Kept here, not in the
    /// settings, so the settings stay as they were saved.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    last_full_chain: String,
}

/// A file as it was when it was sent.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Seen {
    pub size: u64,
    /// Modified (ms since 1970).
    pub modified: i64,
    /// For the copies a backup makes (the history), whose date is always new.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    hash: Option<String>,
    /// Its link, on a destination that only uploads.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<String>,
    /// When it was sent (Unix seconds).
    #[serde(default)]
    pub sent: i64,
    /// Its name on a destination that lists, as it arrived there (a destination may name a
    /// second copy `name (1)`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote: Option<String>,
}

fn manifest_path() -> PathBuf {
    captare_core::paths::data_dir().join("backup-mirror.json")
}

fn load() -> Manifest {
    match std::fs::read(manifest_path()) {
        Ok(b) => serde_json::from_slice(&b).unwrap_or_else(|e| {
            log::log!(level(log::Level::Warn), "the record of the mirror backup can't be read ({e}); every file is sent again");
            Manifest::default()
        }),
        Err(_) => Manifest::default(),
    }
}

/// What the last full archive backup was of; empty when none is known.
pub(crate) fn last_full_chain() -> String {
    load().last_full_chain
}

/// Note what a full archive backup was of. Only for the holder of the backup lock.
pub(crate) fn set_last_full_chain(chain: String) -> Result<()> {
    let mut m = load();
    m.last_full_chain = chain;
    save(&m)
}

fn save(m: &Manifest) -> Result<()> {
    let path = manifest_path();
    captare_core::fsutil::ensure_private_dir(&captare_core::paths::data_dir())?;
    let tmp = path.with_extension("json.partial");
    std::fs::write(&tmp, serde_json::to_vec(m)?)?;
    std::fs::rename(&tmp, &path)?;
    Ok(())
}

/// The place and encryption, as remembered with what was sent there.
fn target_key(cfg: &Config, target: Option<&Target>, encrypted: bool) -> String {
    let lock = if encrypted { "encrypted" } else { "plain" };
    match target {
        None => format!("folder:{}|{lock}", cfg.backup.folder.display()),
        Some(t) => format!("{}:{}|{lock}", t.id, crate::archiving_remote::start_folder(&t.id, &cfg.uploader_options(&t.id))),
    }
}

/// The name in the backup: `.age` added when encrypted.
fn stored_name(name: &str, encrypted: bool) -> String {
    if encrypted { format!("{name}.age") } else { name.to_string() }
}

/// One name for a file on a destination without folders.
fn flat(name: &str) -> String {
    captare_core::fsutil::sanitize_file_name(&name.replace('/', " - "))
}

fn join(a: &str, b: &str) -> String {
    match (a.trim_matches('/'), b.trim_matches('/')) {
        ("", b) => b.to_string(),
        (a, "") => a.to_string(),
        (a, b) => format!("{a}/{b}"),
    }
}

fn millis(t: SystemTime) -> i64 {
    t.duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

/// The files to send and those unchanged since they were sent (with what they are now).
/// `all` sends every file again.
type Changes = (Vec<(Member, Seen)>, Vec<(Member, Seen)>);

fn changes(cfg: &Config, history: &Mutex<History>, work: &Path, sent: &BTreeMap<String, Seen>, all: bool) -> Result<Changes> {
    let members = crate::backup::collect(cfg, None, history, work)?;
    let mut out = Vec::new();
    let mut unchanged = Vec::new();
    for m in members {
        // A copy made for this run is new each time: compare what is in it.
        let hash = if m.path.starts_with(work) { Some(captare_tools::hash::hash_file(captare_tools::hash::Algorithm::Blake3, &m.path, &|_, _| {}, &CANCEL)?) } else { None };
        let now = Seen { size: m.size, modified: millis(m.modified), hash, link: None, sent: 0, remote: None };
        let same = sent.get(&m.name).is_some_and(|old| old.size == now.size && if now.hash.is_some() { old.hash == now.hash } else { old.modified == now.modified });
        if same && !all {
            unchanged.push((m, now));
        } else {
            out.push((m, now));
        }
    }
    Ok((out, unchanged))
}

/// Whether the copy of `name` that was sent to the backup folder is gone from it (deleted
/// there by hand, or the folder emptied): it is sent again.
fn gone_from_folder(cfg: &Config, name: &str, encrypted: bool) -> bool {
    let root = cfg.backup.folder.join(FOLDER);
    captare_core::fsutil::safe_join(&root, &stored_name(name, encrypted)).is_ok_and(|p| !p.is_file())
}

/// Move the unchanged files whose copy `is_gone` to the files to send; how many stay unchanged.
fn resend_gone(todo: &mut Vec<(Member, Seen)>, same: Vec<(Member, Seen)>, mut is_gone: impl FnMut(&Member) -> bool) -> usize {
    let mut unchanged = 0;
    for (member, seen) in same {
        if is_gone(&member) {
            log::info!("mirror backup: the copy of {} is gone from the backup; it is sent again", member.name);
            todo.push((member, seen));
        } else {
            unchanged += 1;
        }
    }
    unchanged
}

/// What a mirror run would send now: names in the backup and sizes, and how many files are
/// already there.
pub fn plan(cfg: &Config, history: &Mutex<History>, target: Option<&Target>, all: bool) -> Result<(Vec<(String, u64)>, usize)> {
    let work = crate::archiving::scratch_dir().join("backup-plan");
    let _ = std::fs::remove_dir_all(&work);
    captare_core::fsutil::ensure_private_dir(&work)?;
    let m = load();
    let key = target_key(cfg, target, cfg.backup.encrypt);
    let empty = BTreeMap::new();
    let sent = if m.target == key { &m.files } else { &empty };
    let r = changes(cfg, history, &work, sent, all);
    let _ = std::fs::remove_dir_all(&work);
    let (mut todo, same) = r?;
    // Copies gone from a backup folder are sent again (a destination is only looked at by a run).
    let unchanged = resend_gone(&mut todo, same, |m| target.is_none() && gone_from_folder(cfg, &m.name, cfg.backup.encrypt));
    Ok((todo.into_iter().map(|(m, _)| (m.name, m.size)).collect(), unchanged))
}

/// What the mirror holds, by what was sent: where it is, and each file. Empty when the
/// settings point elsewhere now.
pub fn list(cfg: &Config, target: Option<&Target>) -> Vec<(String, Seen)> {
    let m = load();
    if m.target != target_key(cfg, target, cfg.backup.encrypt) {
        return Vec::new();
    }
    m.files.into_iter().map(|(n, s)| (stored_name(&n, cfg.backup.encrypt), s)).collect()
}

/// Send the new and changed files. Blocking; the caller holds the backup lock.
pub fn run(cfg: &Config, lock: Lock, history: &Mutex<History>, env: &crate::archiving_remote::Env, target: Option<&Target>, now: chrono::DateTime<chrono::Local>, all: bool) -> Result<Summary> {
    let t = std::time::Instant::now();
    let encrypted = !matches!(lock, Lock::None);
    // In the folder only the holder of the lock uses (closing the Archive window or
    // starting the app removes everything else in the scratch folder), and gone again
    // however the run ends.
    let work = crate::archiving::work_dir().join("backup");
    let _ = std::fs::remove_dir_all(&work);
    captare_core::fsutil::ensure_private_dir(&work)?;
    struct Remove(std::path::PathBuf);
    impl Drop for Remove {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let _remove = Remove(work.clone());
    let mut m = load();
    let key = target_key(cfg, target, encrypted);
    if m.target != key {
        if !m.target.is_empty() {
            log::info!("the mirror backup goes somewhere new ({key}); every file is sent");
        }
        m = Manifest { target: key, files: BTreeMap::new(), last_full_chain: std::mem::take(&mut m.last_full_chain) };
    }
    let (mut todo, same) = changes(cfg, history, &work, &m.files, all)?;
    if todo.is_empty() && same.is_empty() {
        bail!("{}", crate::i18n::tr("Nothing to back up: choose what to back up in Settings → Backup"));
    }
    let mut s = Summary { mirror: true, at: now.timestamp(), name: FOLDER.to_string(), ..Default::default() };
    let mut errors: Vec<String> = Vec::new();
    let enc_dir = work.join("enc");
    captare_core::fsutil::ensure_private_dir(&enc_dir)?;
    // Sent files to check on a destination that lists: folder → (name, size, backup name).
    let mut to_check: BTreeMap<String, Vec<(String, u64, String)>> = BTreeMap::new();
    // What is in each folder on a destination that lists, read once per run.
    let mut listed: BTreeMap<String, Vec<browse::RemoteEntry>> = BTreeMap::new();
    let dest = target.map(|t| (t, cfg.uploader_options(&t.id)));
    let root = match &dest {
        None => {
            std::fs::create_dir_all(&cfg.backup.folder).with_context(|| format!("creating {}", cfg.backup.folder.display()))?;
            let r = cfg.backup.folder.join(FOLDER);
            captare_core::fsutil::ensure_private_dir(&r).with_context(|| format!("creating {}", r.display()))?;
            s.place = cfg.backup.folder.display().to_string();
            r.display().to_string()
        }
        Some((t, o)) => {
            s.place = t.name.clone();
            crate::archiving_remote::start_folder(&t.id, o)
        }
    };
    // Google Drive knows folders by their id: the files go flat into the chosen one.
    let flat_names = target.is_some_and(|t| t.reach == Reach::UploadOnly || t.id.split('@').next() == Some("google_drive"));
    // Where a file goes on a destination: the folder and its name there.
    let place_of = |stored: &str| -> (String, String) {
        if flat_names { (root.clone(), flat(&join(FOLDER, stored))) } else { (join(&root, &join(FOLDER, &browse::parent(stored))), stored.rsplit('/').next().unwrap_or(stored).to_string()) }
    };
    // Copies gone from the backup since they were sent are sent again: looked for in the
    // folder, or in the listing of a destination that lists (a folder that can't be listed
    // counts as still holding them).
    s.unchanged = match &dest {
        None => resend_gone(&mut todo, same, |m| gone_from_folder(cfg, &m.name, encrypted)),
        Some((t, _)) if t.reach == Reach::Browse => resend_gone(&mut todo, same, |member| {
            let (dir, name) = place_of(&stored_name(&member.name, encrypted));
            if !listed.contains_key(&dir) {
                match env.with(&t.id, None, &CANCEL, |reg, ctx| browse::list(reg, &t.id, ctx, &dir)) {
                    Ok(found) => {
                        listed.insert(dir.clone(), found);
                    }
                    Err(e) => {
                        log::debug!("mirror backup: can't list {dir} on {} to see what is still there: {e:#}", t.id);
                        return false;
                    }
                }
            }
            let there = m.files.get(&member.name).and_then(|s| s.remote.clone()).unwrap_or(name);
            !listed[&dir].iter().any(|e| !e.is_dir && e.name == there)
        }),
        Some(_) => same.len(),
    };
    log::info!("mirror backup: {} new or changed files ({} bytes), {} unchanged, {}", todo.len(), todo.iter().map(|(m, _)| m.size).sum::<u64>(), s.unchanged, if encrypted { "each encrypted" } else { "not encrypted" });
    for (i, (member, mut seen)) in todo.into_iter().enumerate() {
        if CANCEL.load(std::sync::atomic::Ordering::Relaxed) {
            errors.push("stopped".into());
            break;
        }
        let stored = stored_name(&member.name, encrypted);
        let mut recorded_source: Option<(PathBuf, Option<captare_core::history::RemoteArchive>)> = None;
        let r: Result<u64> = (|| match &dest {
            None => {
                let dst = captare_core::fsutil::safe_join(Path::new(&root), &stored)?;
                if let Some(p) = dst.parent() {
                    std::fs::create_dir_all(p)?;
                }
                let size = archive::copy_file(&member.path, &dst, &lock)?;
                #[cfg(unix)]
                if member.name == "History/history.sqlite3" {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = std::fs::set_permissions(&dst, std::fs::Permissions::from_mode(0o600));
                }
                recorded_source = Some((dst, None));
                Ok(size)
            }
            Some((t, o)) => {
                // What goes up: the file itself, or its encrypted copy.
                let local = if encrypted {
                    let p = enc_dir.join(format!("{i}.age"));
                    archive::copy_file(&member.path, &p, &lock)?;
                    p
                } else {
                    member.path.clone()
                };
                let size = std::fs::metadata(&local)?.len();
                let (dir, name) = place_of(&stored);
                // The older copy, found before uploading; removed only once the new one is there.
                let old = if t.reach == Reach::Browse {
                    if !listed.contains_key(&dir) {
                        let found = env.with(&t.id, None, &CANCEL, |reg, ctx| browse::list(reg, &t.id, ctx, &dir)).unwrap_or_default();
                        listed.insert(dir.clone(), found);
                    }
                    let was = m.files.get(&member.name).and_then(|s| s.remote.clone()).unwrap_or_else(|| name.clone());
                    listed[&dir].iter().find(|e| !e.is_dir && e.name == was).cloned()
                } else {
                    None
                };
                let opts = match t.reach {
                    Reach::Browse => Some(browse::upload_options(&t.id, o, &dir).ok_or_else(|| anyhow!("{} can't take files into a chosen folder", t.name))?),
                    Reach::UploadOnly => None,
                };
                let data = UploadData::File { path: local.clone(), name: name.clone(), mime: "application/octet-stream".into() };
                // The encrypted copy goes once it is sent (it may be sent twice, below); the
                // work folder is removed however the run ends.
                let up = env.with(&t.id, opts.as_ref(), &CANCEL, |reg, ctx| captare_upload::upload(reg, &t.id, ctx, &data));
                let up = up.inspect_err(|_| {
                    if encrypted {
                        let _ = std::fs::remove_file(&local);
                    }
                })?;
                browse::queue_updated_secrets(up.updated_secrets.clone());
                seen.link = up.url.clone();
                if t.reach == Reach::Browse {
                    let mut arrived = up.remote_name.clone().unwrap_or_else(|| name.clone());
                    if let Some(old) = old {
                        // Some destinations replace a file of the same name, others keep both
                        // (`name (1)`): the older copy goes only when the new one is beside it.
                        match env.with(&t.id, None, &CANCEL, |reg, ctx| browse::list(reg, &t.id, ctx, &dir)) {
                            Ok(after) => {
                                let before = &listed[&dir];
                                let fresh: Vec<&browse::RemoteEntry> = after.iter().filter(|e| !e.is_dir && !before.iter().any(|b| b.name == e.name)).collect();
                                if up.remote_name.is_none() && fresh.len() == 1 {
                                    arrived = fresh[0].name.clone();
                                }
                                let mut after = after;
                                if arrived != old.name && let Some(new) = after.iter().find(|e| !e.is_dir && e.name == arrived && e.size.is_none_or(|n| n == size)).cloned() {
                                    match env.with(&t.id, None, &CANCEL, |reg, ctx| browse::delete(reg, &t.id, ctx, &old.path)) {
                                        Ok(()) => {
                                            log::debug!("mirror backup: replaced the older copy of {} on {}", member.name, t.id);
                                            after.retain(|e| e.name != old.name);
                                            // Its own name is free now: send it again under that, so the
                                            // backup keeps the layout, and drop the copy beside it.
                                            if arrived != name {
                                                let again = env.with(&t.id, opts.as_ref(), &CANCEL, |reg, ctx| captare_upload::upload(reg, &t.id, ctx, &data));
                                                let relisted = env.with(&t.id, None, &CANCEL, |reg, ctx| browse::list(reg, &t.id, ctx, &dir));
                                                match (again, relisted) {
                                                    (Ok(up2), Ok(l)) if l.iter().any(|e| !e.is_dir && e.name == name && e.size.is_none_or(|n| n == size)) => {
                                                        browse::queue_updated_secrets(up2.updated_secrets.clone());
                                                        seen.link = up2.url.clone().or(seen.link.take());
                                                        if let Err(e) = env.with(&t.id, None, &CANCEL, |reg, ctx| browse::delete(reg, &t.id, ctx, &new.path)) {
                                                            log::log!(level(log::Level::Warn), "mirror backup: an extra copy {} of {} stays on {}: {e:#}", new.name, member.name, t.id);
                                                        }
                                                        after = l.into_iter().filter(|e| e.name != new.name).collect();
                                                        arrived = name.clone();
                                                    }
                                                    _ => log::log!(level(log::Level::Warn), "mirror backup: {} is on {} as {}; it couldn't be put under its own name", member.name, t.id, arrived),
                                                }
                                            }
                                        }
                                        Err(e) => log::log!(level(log::Level::Warn), "mirror backup: the new copy of {} is on {}, the older one {} couldn't be removed: {e:#}", member.name, t.id, old.name),
                                    }
                                }
                                listed.insert(dir.clone(), after);
                            }
                            Err(e) => log::log!(level(log::Level::Warn), "mirror backup: can't list {dir} on {} to remove the older copy of {}: {e:#}", t.id, member.name),
                        }
                    }
                    seen.remote = Some(arrived.clone());
                    let rpath = join(&dir, &arrived);
                    recorded_source = Some((PathBuf::from(format!("{}/{stored}", t.name)), Some(captare_core::history::RemoteArchive { dest: t.id.clone(), path: rpath, size: Some(size) })));
                    to_check.entry(dir).or_default().push((arrived, size, member.name.clone()));
                }
                if encrypted {
                    let _ = std::fs::remove_file(&local);
                }
                Ok(size)
            }
        })();
        match r {
            Ok(size) => {
                s.files += 1;
                s.bytes_in += member.size;
                s.bytes_out += size;
                seen.sent = now.timestamp();
                m.files.insert(member.name.clone(), seen);
                if let Some((source, remote)) = recorded_source
                    && crate::history_sources::is_backup_capture_member(&member.name)
                    && let Ok(h) = history.lock()
                {
                    let ids = h.ids_for_file(&member.path).unwrap_or_default();
                    let rows: Vec<_> = ids
                        .into_iter()
                        .map(|id| captare_core::history::BackupFile {
                            id: 0,
                            source: source.clone(),
                            member: member.name.clone(),
                            kind: crate::archiving::kind_of(&member.name),
                            size: member.size,
                            modified: member.modified.into(),
                            history_id: Some(id),
                            remote: remote.clone(),
                            mirror: true,
                        })
                        .collect();
                    let _ = h.replace_backup_source(&source, &rows);
                }
                if s.files.is_multiple_of(SAVE_EVERY) {
                    save(&m)?;
                }
            }
            Err(_) if member.is_gone() => log::debug!("mirror backup: {} is gone; left out", member.name),
            Err(e) => {
                log::log!(level(log::Level::Warn), "mirror backup: {} not sent: {e:#}", member.name);
                errors.push(format!("{}: {e:#}", member.name));
            }
        }
    }
    // On a destination that lists, check that each file arrived whole; those that didn't are
    // sent again next time.
    if let Some((t, _)) = &dest {
        for (dir, files) in &to_check {
            match env.with(&t.id, None, &CANCEL, |reg, ctx| browse::list(reg, &t.id, ctx, dir)) {
                Ok(listed) => {
                    for (name, size, key) in files {
                        let there = listed.iter().find(|e| !e.is_dir && &e.name == name);
                        if there.is_none_or(|e| e.size.is_some_and(|n| n != *size)) {
                            m.files.remove(key);
                            s.files -= 1;
                            errors.push(format!("{key}: {}", if there.is_none() { "not on the destination after uploading" } else { "the wrong size on the destination" }));
                        }
                    }
                }
                Err(e) => log::log!(level(log::Level::Warn), "mirror backup: can't list {dir} on {} to check what arrived: {e:#}", t.id),
            }
        }
    }
    save(&m)?;
    crate::history_sources::invalidate();
    let _ = std::fs::remove_dir_all(&work);
    log::info!("mirror backup to {}: {} files sent ({} → {} bytes), {} unchanged, {} not sent ({} ms)", s.place, s.files, s.bytes_in, s.bytes_out, s.unchanged, errors.len(), ms(t));
    if !errors.is_empty() {
        let shown: Vec<&str> = errors.iter().take(5).map(String::as_str).collect();
        bail!("{} of the files weren't backed up; the next backup tries them again:\n{}", errors.len(), shown.join("\n"));
    }
    Ok(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mirrors_only_what_changed_and_keeps_what_was_deleted() {
        use captare_core::config::{BackupMode, Secrets};
        use captare_tools::archive::{SecretString, Unlock};
        let _one = crate::backup::tests::ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
        let t = tempfile::tempdir().unwrap();
        let shots = t.path().join("shots");
        std::fs::create_dir_all(shots.join("2026-07")).unwrap();
        std::fs::write(shots.join("a.png"), "first").unwrap();
        std::fs::write(shots.join("2026-07/b.png"), "second").unwrap();
        let mut cfg = Config::default();
        cfg.output.screenshots_dir = shots.clone();
        cfg.recording.output_dir = shots.clone();
        cfg.backup.mode = BackupMode::Mirror;
        (cfg.backup.include_settings, cfg.backup.include_history) = (false, false);
        cfg.backup.folder = t.path().join("backups");
        std::fs::create_dir_all(t.path().join("share")).unwrap();
        let mut o = toml::Table::new();
        o.insert("directory".into(), toml::Value::String(t.path().join("share").to_str().unwrap().into()));
        cfg.uploaders.insert("shared_folder".into(), o);
        let h = Mutex::new(History::open_in_memory().unwrap());
        let pw = || SecretString::from("pw".to_string());
        for (dest, encrypted) in [(None, false), (Some("shared_folder".to_string()), true)] {
            cfg.backup.destination = dest.clone();
            cfg.backup.encrypt = encrypted;
            let lock = || if encrypted { Lock::Password(pw()) } else { Lock::None };
            let root = if dest.is_some() { t.path().join("share") } else { cfg.backup.folder.clone() }.join(FOLDER);
            let ext = if encrypted { ".age" } else { "" };
            let env = crate::archiving_remote::Env { registry: std::sync::Arc::new(captare_upload::Registry::new(vec![])), config: cfg.clone(), secrets: Secrets::default() };
            let run = |all| crate::backup::run_blocking_with(&cfg, lock(), &h, &env, chrono::Local::now(), all).unwrap();
            let s = run(false);
            assert!(s.mirror && (s.files, s.unchanged) == (2, 0), "{dest:?} {s:?}");
            assert!(root.join(format!("Screenshots/a.png{ext}")).is_file() && root.join(format!("Screenshots/2026-07/b.png{ext}")).is_file());
            // Nothing new: nothing sent.
            let s = run(false);
            assert_eq!((s.files, s.unchanged), (0, 2), "{dest:?}");
            // A copy deleted from the backup is sent again.
            std::fs::remove_file(root.join(format!("Screenshots/a.png{ext}"))).unwrap();
            let s = run(false);
            assert_eq!((s.files, s.unchanged), (1, 1), "{dest:?}");
            assert!(root.join(format!("Screenshots/a.png{ext}")).is_file());
            // A changed file replaces its copy; a deleted one stays in the backup.
            std::fs::write(shots.join("a.png"), "first, changed").unwrap();
            std::fs::remove_file(shots.join("2026-07/b.png")).unwrap();
            let s = run(false);
            assert_eq!((s.files, s.unchanged), (1, 0), "{dest:?}");
            let mut names: Vec<String> = std::fs::read_dir(root.join("Screenshots")).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
            names.sort();
            assert_eq!(names, ["2026-07".to_string(), format!("a.png{ext}")], "{dest:?}: one copy of each file");
            assert!(root.join(format!("Screenshots/2026-07/b.png{ext}")).is_file(), "{dest:?}: deleted here, kept there");
            let copy = root.join(format!("Screenshots/a.png{ext}"));
            let text = if encrypted {
                let out = t.path().join("out");
                std::fs::create_dir_all(&out).unwrap();
                std::fs::read(archive::decrypt_file(&copy, &Unlock { password: Some(pw()), key_file: None }, &out).unwrap()).unwrap()
            } else {
                std::fs::read(&copy).unwrap()
            };
            assert_eq!(text, b"first, changed");
            // --full sends everything again.
            assert_eq!(run(true).files, 1);
            std::fs::write(shots.join("2026-07/b.png"), "second").unwrap();
        }
    }

    #[test]
    fn names_in_the_backup() {
        assert_eq!(stored_name("Screenshots/a.png", true), "Screenshots/a.png.age");
        assert_eq!(stored_name("Screenshots/a.png", false), "Screenshots/a.png");
        assert_eq!(flat("Captare Mirror/Screenshots/2026-07/a.png"), "Captare Mirror - Screenshots - 2026-07 - a.png");
        assert_eq!(join("", "Captare Mirror"), "Captare Mirror");
        assert_eq!(join("/backups/", "x/y"), "backups/x/y");
        assert_eq!(join("a", ""), "a");
    }
}
