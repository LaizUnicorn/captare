//! Archiving of old captures.
//!
//! Files older than a set age are packed into archives that follow the folder layout: a
//! month, week or year folder whose files are all old becomes `2026-11.7z` (or
//! `Week 48.7z`, `2026.7z`) beside it; loose files are packed per month once the whole
//! month is old. Compression is lossless. An archive is written under a temporary name,
//! read back and compared file by file (BLAKE3) with what went in, and only then given
//! its real name; originals are removed afterwards by [`remove_originals`], and only
//! when they are unchanged since they were packed.
//!
//! Encryption is optional: 7z and zip use their own AES-256 with a password; tar archives
//! with a password, and every archive locked to public keys, are wrapped in age
//! (`.age`): hybrid post-quantum `mlkem768x25519` keys by default, classic X25519 keys
//! when chosen, scrypt for passwords.

mod formats;
pub mod keys;

use std::collections::{BTreeMap, HashMap};
use std::fs::{self, File};
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use anyhow::{anyhow, bail, Context, Result};
use captare_core::config::{ArchiveFormat, ArchiveLevel};
use chrono::{Datelike, Local, TimeZone};

pub use age::secrecy::{ExposeSecret, SecretString};
pub use formats::Hashed;
pub use keys::KeyKind;

/// Call `f` with the name and contents of each file in an unlocked archive; `false` stops.
pub fn read(path: &Path, f: &mut dyn FnMut(&str, &mut dyn std::io::Read) -> Result<bool>) -> Result<()> {
    let format = ArchiveFormat::from_file_name(&path.to_string_lossy()).ok_or_else(|| anyhow!("not an archive"))?;
    formats::read_file(format, path, None, f)
}

/// Error text when an archive needs a password that wasn't given.
pub const NEEDS_PASSWORD: &str = "this archive is locked with a password";
/// Error text when the password doesn't open an archive.
pub const WRONG_PASSWORD: &str = "the password doesn't open this archive";
/// Error text when an archive needs a private key that wasn't given.
pub const NEEDS_KEY: &str = "this archive is locked with a key; choose your private key file";
/// Error text when the private key is another one.
const WRONG_KEY: &str = "this key doesn't open the archive";
/// Error text when the private key file is missing or isn't one; the reason follows.
const BAD_KEY_FILE: &str = "the private key file can't be used";

/// What is missing or wrong when `e` only means that an archive wasn't unlocked.
pub fn locked_out(e: &anyhow::Error) -> Option<Locked> {
    // Whole texts, not parts: errors also name files.
    e.chain().find_map(|c| match c.to_string().as_str() {
        NEEDS_PASSWORD | WRONG_PASSWORD => Some(Locked::Password),
        NEEDS_KEY | WRONG_KEY | BAD_KEY_FILE => Some(Locked::Key),
        _ => None,
    })
}

/// Held by the job that makes the file or folder `path`: others that need the same one wait
/// and then find it complete.
pub fn making(path: &Path) -> Arc<Mutex<()>> {
    static ALL: Mutex<BTreeMap<PathBuf, Arc<Mutex<()>>>> = Mutex::new(BTreeMap::new());
    ALL.lock().unwrap_or_else(|e| e.into_inner()).entry(path.to_path_buf()).or_default().clone()
}

/// Files that are never archived and don't keep a folder alive.
const JUNK: [&str; 3] = ["desktop.ini", "thumbs.db", ".ds_store"];
/// Folders deeper than this are not looked at.
const MAX_DEPTH: usize = 16;
/// Ending of the plain archive that is being locked.
const INNER: &str = ".inner.partial";

/// A file to put in an archive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Member {
    pub path: PathBuf,
    /// Name inside the archive.
    pub name: String,
    pub size: u64,
    pub modified: SystemTime,
    /// Left out when it is gone by the time it is packed, instead of ending the run. Only for
    /// what Captare can make again (a thumbnail), never for a file of the user's.
    pub may_go: bool,
}

impl Member {
    /// Whether this file may be missing, and is.
    pub fn is_gone(&self) -> bool {
        self.may_go && matches!(self.path.try_exists(), Ok(false))
    }
}

/// One archive to make: a whole period folder, or a month of loose files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Group {
    /// Folder the archive is written to.
    pub dir: PathBuf,
    /// Archive name without the extension (`2026-11`, `Week 48`).
    pub stem: String,
    pub members: Vec<Member>,
    /// The period folder packed whole, removed once its files are gone.
    pub folder: Option<PathBuf>,
}

impl Group {
    pub fn bytes(&self) -> u64 {
        self.members.iter().map(|m| m.size).sum()
    }
}

/// What can go into an archive: not hidden, not junk, not an archive or a partial one.
fn is_candidate(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    !(name.starts_with('.')
        || JUNK.contains(&lower.as_str())
        || lower.ends_with(".partial")
        || lower.ends_with(".age")
        || ArchiveFormat::from_file_name(&lower).is_some())
}

/// Whether the file holds an age private key. Packed into an archive locked to that very
/// key it would be lost, and every archive with it.
fn is_private_key(path: &Path, size: u64) -> bool {
    const MARK: &[u8] = b"AGE-SECRET-KEY-";
    // Key files are a few lines of text.
    size <= 64 * 1024 && fs::read(path).is_ok_and(|b| b.windows(MARK.len()).any(|w| w.eq_ignore_ascii_case(MARK)))
}

/// Remove plain archives that an interrupted run left under `roots` while it was locking
/// them. Only for the one run holding the archive lock.
pub fn remove_leftovers(roots: &[PathBuf]) {
    fn visit(dir: &Path, depth: usize) {
        let Ok(rd) = fs::read_dir(dir) else { return };
        for e in rd.flatten() {
            let Ok(t) = e.file_type() else { continue };
            let name = e.file_name().to_string_lossy().into_owned();
            if t.is_dir() && depth < MAX_DEPTH {
                visit(&e.path(), depth + 1);
            } else if t.is_file() && name.strip_suffix(INNER).is_some_and(|n| ArchiveFormat::from_file_name(n).is_some()) {
                match fs::remove_file(e.path()) {
                    Ok(()) => log::info!("removed {}, left by an interrupted run", e.path().display()),
                    Err(err) => log::warn!("can't remove {}: {err}", e.path().display()),
                }
            }
        }
    }
    for r in roots {
        visit(r, 0);
    }
}

/// Files last changed before this are older than `days`. More than a hundred years count as
/// that: systems and calendars have a first day.
pub fn cutoff(days: u32) -> SystemTime {
    let age = Duration::from_secs(u64::from(days.min(36_500)) * 86_400);
    SystemTime::now().checked_sub(age).unwrap_or(SystemTime::UNIX_EPOCH)
}

/// The archives to make for files older than `older_than_days` under `roots`, of only the
/// files `known` says are Captare's (those in its History). Other files are never packed,
/// and a folder holding any is not packed whole.
pub fn plan_known(roots: &[PathBuf], older_than_days: u32, known: &dyn Fn(&Path) -> bool) -> Vec<Group> {
    let cutoff = cutoff(older_than_days);
    // A root inside another root (recordings inside screenshots) is walked once. The
    // canonical paths only decide that: files keep the paths History knows them by
    // (canonical Windows paths start with `\\?\`).
    let mut canon: Vec<(PathBuf, PathBuf)> = roots.iter().filter(|r| r.is_dir()).filter_map(|r| fs::canonicalize(r).ok().map(|c| (c, r.clone()))).collect();
    canon.sort_by_key(|(c, _)| c.components().count());
    canon.dedup_by(|a, b| a.0 == b.0);
    let mut picked: Vec<(PathBuf, PathBuf)> = Vec::new();
    for r in canon {
        if !picked.iter().any(|(c, _)| r.0.starts_with(c)) {
            picked.push(r);
        }
    }
    let mut out = Vec::new();
    let start = std::time::Instant::now();
    for r in roots.iter().filter(|r| !r.is_dir()) {
        log::debug!("nothing to archive in {}: it isn't there", r.display());
    }
    for (_, root) in picked {
        log::debug!("looking for old files in {}", root.display());
        visit(&root, true, cutoff, known, &mut out, 0);
    }
    let before: chrono::DateTime<Local> = cutoff.into();
    log::debug!(
        "{} archives to make of files from before {}: {} files, {} bytes ({} ms)",
        out.len(),
        before.format("%Y-%m-%d %H:%M"),
        out.iter().map(|g| g.members.len()).sum::<usize>(),
        out.iter().map(Group::bytes).sum::<u64>(),
        start.elapsed().as_millis()
    );
    for g in &out {
        log::debug!("to archive: {} ({} files, {} bytes{})", g.dir.join(&g.stem).display(), g.members.len(), g.bytes(), if g.folder.is_some() { ", a whole folder" } else { "" });
    }
    out
}

fn visit(dir: &Path, is_root: bool, cutoff: SystemTime, known: &dyn Fn(&Path) -> bool, out: &mut Vec<Group>, depth: usize) {
    if depth > MAX_DEPTH {
        log::debug!("{} is too deep inside other folders; not archiving it", dir.display());
        return;
    }
    let rd = match fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(e) => {
            log::warn!("can't look for old files in {}: {e}", dir.display());
            return;
        }
    };
    let mut subdirs = Vec::new();
    let mut files = Vec::new();
    // Files that aren't Captare's: left alone, and the folder isn't packed whole.
    let mut others = 0usize;
    for e in rd.flatten() {
        // Links are never followed: their targets aren't ours to pack or remove.
        let Ok(meta) = fs::symlink_metadata(e.path()) else { continue };
        let name = e.file_name().to_string_lossy().into_owned();
        if meta.file_type().is_symlink() {
            log::debug!("not archiving {}: it is a link", e.path().display());
            continue;
        }
        if meta.is_dir() {
            subdirs.push(e.path());
        } else if meta.is_file() && is_candidate(&name) && !known(&e.path()) {
            log::trace!("not archiving {}: it isn't in History", e.path().display());
            others += 1;
        } else if meta.is_file() && is_candidate(&name) {
            let modified = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
            if modified < cutoff && is_private_key(&e.path(), meta.len()) {
                log::info!("not archiving {}: it holds a private key", e.path().display());
                continue;
            }
            files.push(Member { path: e.path(), name, size: meta.len(), modified, may_go: false });
        } else {
            log::trace!("not archiving {}: hidden, a system file or an archive", e.path().display());
        }
    }
    files.sort_by(|a, b| a.name.cmp(&b.name));
    subdirs.sort();
    if !is_root && subdirs.is_empty() && others == 0 && !files.is_empty() && files.iter().all(|f| f.modified < cutoff) {
        if let (Some(parent), Some(stem)) = (dir.parent(), dir.file_name()) {
            out.push(Group { dir: parent.to_path_buf(), stem: stem.to_string_lossy().into_owned(), members: files, folder: Some(dir.to_path_buf()) });
        }
        return;
    }
    // Loose files: one archive per month, once the whole month is old.
    let mut months: BTreeMap<(i32, u32), Vec<Member>> = BTreeMap::new();
    for f in files {
        let d: chrono::DateTime<Local> = f.modified.into();
        months.entry((d.year(), d.month())).or_default().push(f);
    }
    for ((y, m), members) in months {
        let (ny, nm) = if m == 12 { (y + 1, 1) } else { (y, m + 1) };
        let month_end = Local.with_ymd_and_hms(ny, nm, 1, 0, 0, 0).earliest().map(SystemTime::from);
        if month_end.is_some_and(|end| end <= cutoff) {
            out.push(Group { dir: dir.to_path_buf(), stem: format!("{y}-{m:02}"), members, folder: None });
        } else {
            log::debug!("{}: {} files from {y}-{m:02} wait until the whole month is old", dir.display(), members.len());
        }
    }
    for s in subdirs {
        visit(&s, false, cutoff, known, out, depth + 1);
    }
}

/// How an archive is locked.
pub enum Lock {
    None,
    Password(SecretString),
    /// Public keys; `preferred` is used when keys of both kinds are set. `key_file` is the
    /// owner's private key file, when set: what was locked is then decrypted with it and
    /// checked in full, not only its header.
    Keys { keys: Vec<String>, preferred: KeyKind, key_file: Option<PathBuf> },
}

pub struct Options {
    pub format: ArchiveFormat,
    pub level: ArchiveLevel,
    pub lock: Lock,
}

/// A finished, verified archive.
#[derive(Debug, Clone)]
pub struct Archived {
    pub path: PathBuf,
    pub size: u64,
    /// Content fingerprints verified while making the archive. They are also used to
    /// prove that an original has not been replaced before it is deleted.
    pub hashes: Vec<Hashed>,
    /// The kind of key it was locked to, if any.
    pub key_kind: Option<KeyKind>,
}

/// Removes temporary files unless disarmed.
struct Cleanup(Vec<PathBuf>);

impl Drop for Cleanup {
    fn drop(&mut self) {
        for p in &self.0 {
            let _ = fs::remove_file(p);
        }
    }
}

fn with_suffix(p: &Path, suffix: &str) -> PathBuf {
    let mut s = p.as_os_str().to_owned();
    s.push(suffix);
    PathBuf::from(s)
}

/// The start of an archive's name. Short enough that with ` (99999).tar.zst.age` it still
/// is a name that `sanitize_file_name` leaves alone, here and on destinations.
fn name_start(stem: &str) -> String {
    let mut s = captare_core::fsutil::sanitize_file_name(stem);
    while s.len() > 180 {
        s.pop();
    }
    s.truncate(s.trim_end().len());
    s
}

/// The first archive name that isn't `taken`: `stem.ext`, else `stem (2).ext`, …
pub fn free_file_name(stem: &str, ext: &str, taken: impl Fn(&str) -> bool) -> String {
    let start = name_start(stem);
    let mut n = 1u64;
    loop {
        let name = if n == 1 { format!("{start}.{ext}") } else { format!("{start} ({n}).{ext}") };
        if !taken(&name) {
            return name;
        }
        n += 1;
    }
}

/// A free archive name in `dir`. A partial archive left by an interrupted run doesn't take
/// the name: it is written anew.
fn free_name(dir: &Path, stem: &str, ext: &str) -> PathBuf {
    dir.join(free_file_name(stem, ext, |n| fs::symlink_metadata(dir.join(n)).is_ok()))
}

/// The extension archives get with these options (`7z`, `tar.zst.age`, …).
pub fn extension(opts: &Options) -> String {
    let fmt = opts.format;
    let tar = fmt.is_tar();
    let wrap = match &opts.lock {
        Lock::None => false,
        Lock::Password(_) => tar,
        Lock::Keys { .. } => true,
    };
    if wrap { format!("{}.age", fmt.extension()) } else { fmt.extension().to_string() }
}

/// Pack a group into a new archive and verify it. The originals are left in place.
pub fn make(group: &Group, opts: &Options, cancel: &AtomicBool) -> Result<Archived> {
    if group.members.is_empty() {
        bail!("nothing to archive");
    }
    let fmt = opts.format;
    let tar = fmt.is_tar();
    let wrap = match &opts.lock {
        Lock::None => false,
        Lock::Password(_) => tar,
        Lock::Keys { .. } => true,
    };
    // Check the keys before doing any work.
    let recipients = match &opts.lock {
        Lock::Keys { keys, preferred, .. } => Some(keys::recipients(keys, *preferred)?),
        _ => None,
    };
    let start = std::time::Instant::now();
    let ext = extension(opts);
    let final_path = free_name(&group.dir, &group.stem, &ext);
    let lock = match (&opts.lock, &recipients) {
        (Lock::None, _) => "not encrypted".to_string(),
        (Lock::Password(_), _) if tar => "locked with a password (age, scrypt)".into(),
        (Lock::Password(_), _) => "locked with a password (AES-256)".into(),
        (Lock::Keys { .. }, r) => format!("locked to {} keys (age, {:?})", r.as_ref().map_or(0, |(_, r)| r.len()), r.as_ref().map(|(k, _)| *k).unwrap_or(KeyKind::PostQuantum)),
    };
    log::info!("archiving {} files ({} bytes) into {}, {:?} level, {lock}", group.members.len(), group.bytes(), final_path.display(), opts.level);
    let tmp = with_suffix(&final_path, ".partial");
    let mut cleanup = Cleanup(vec![tmp.clone()]);
    let hashed;

    if !wrap {
        let pw = match &opts.lock {
            Lock::Password(p) => Some(p.expose_secret()),
            _ => None,
        };
        hashed = formats::write(fmt, opts.level, pw, &group.members, &tmp, cancel)?;
        log::debug!("{} files packed ({} ms); reading the archive back", hashed.len(), start.elapsed().as_millis());
        formats::verify(&hashed, |f| formats::read_file(fmt, &tmp, pw, f)).context("the archive didn't read back correctly")?;
        log::debug!("every file in the archive matches its original ({} ms)", start.elapsed().as_millis());
    } else {
        let inner = with_suffix(&final_path, INNER);
        cleanup.0.push(inner.clone());
        hashed = formats::write(fmt, opts.level, None, &group.members, &inner, cancel)?;
        log::debug!("{} files packed ({} ms); reading the archive back", hashed.len(), start.elapsed().as_millis());
        formats::verify(&hashed, |f| formats::read_file(fmt, &inner, None, f)).context("the archive didn't read back correctly")?;
        log::debug!("every file in the archive matches its original ({} ms); encrypting it", start.elapsed().as_millis());
        let encryptor = match (&opts.lock, &recipients) {
            (Lock::Password(p), _) => age::Encryptor::with_user_passphrase(p.clone()),
            (_, Some((_, r))) => age::Encryptor::with_recipients(r.iter().map(|b| b.as_ref() as &dyn age::Recipient)).map_err(|e| anyhow!("{e}"))?,
            _ => unreachable!(),
        };
        {
            let out = captare_core::fsutil::create_private_file(&tmp)?;
            let mut w = encryptor.wrap_output(BufWriter::new(out))?;
            io::copy(&mut BufReader::new(File::open(&inner)?), &mut w)?;
            w.finish()?.into_inner().map_err(|e| e.into_error())?.sync_all()?;
        }
        match &opts.lock {
            // With the password at hand, decrypt the whole archive and check every file again.
            Lock::Password(p) => {
                let r = decrypt_reader(&tmp, &Unlock { password: Some(p.clone()), key_file: None })?;
                formats::verify(&hashed, |f| formats::read_stream(fmt, r, f)).context("the encrypted archive didn't read back correctly")?;
                log::debug!("the encrypted archive opens with the password and every file matches ({} ms)", start.elapsed().as_millis());
            }
            // Only the key's owner can decrypt: check the age header and that the
            // ciphertext covers the archive checked above; with the private key file at hand,
            // also that it decrypts to exactly that archive.
            _ => {
                age::Decryptor::new_buffered(BufReader::new(File::open(&tmp)?)).map_err(|e| anyhow!("the encrypted archive is unreadable: {e}"))?;
                if fs::metadata(&tmp)?.len() < fs::metadata(&inner)?.len() {
                    bail!("the encrypted archive is shorter than the archive");
                }
                if decrypts_to(&tmp, &inner, &opts.lock).context("the encrypted archive didn't read back correctly")? {
                    log::debug!("the encrypted archive opens with the private key file and matches the archive ({} ms)", start.elapsed().as_millis());
                } else {
                    log::debug!("the encrypted archive is complete; only the key's owner can check what is in it ({} ms)", start.elapsed().as_millis());
                }
            }
        }
    }
    if fs::symlink_metadata(&final_path).is_ok() {
        bail!("{} appeared while archiving", final_path.display());
    }
    fs::rename(&tmp, &final_path)?;
    let size = fs::metadata(&final_path)?.len();
    drop(cleanup);
    log::info!("made and checked {}: {size} bytes ({} ms)", final_path.display(), start.elapsed().as_millis());
    Ok(Archived { path: final_path, size, hashes: hashed, key_kind: recipients.map(|(k, _)| k) })
}

/// Copy `src` to `dst` as it is, or encrypted on its own with age when locked (password:
/// scrypt; keys: to the public keys). The copy is checked: decrypted again and compared when
/// a password locks it; with keys (only their owner can decrypt) its header is read back.
/// Returns its size. `dst` is written beside itself first, so it appears only when complete.
pub fn copy_file(src: &Path, dst: &Path, lock: &Lock) -> Result<u64> {
    let tmp = with_suffix(dst, ".partial");
    let cleanup = Cleanup(vec![tmp.clone()]);
    let want = blake3::Hasher::new().update_reader(File::open(src)?)?.finalize();
    match lock {
        Lock::None => {
            fs::copy(src, &tmp)?;
            // Flush through a writable handle: Windows rejects FlushFileBuffers on read-only handles.
            if let Ok(f) = fs::OpenOptions::new().write(true).open(&tmp) {
                captare_core::fsutil::to_disk(&f)?;
            }
            if blake3::Hasher::new().update_reader(File::open(&tmp)?)?.finalize() != want {
                bail!("the copy of {} doesn't match it", src.display());
            }
        }
        Lock::Password(p) => {
            encrypt_to(src, &tmp, age::Encryptor::with_user_passphrase(p.clone()))?;
            let mut r = decrypt_reader(&tmp, &Unlock { password: Some(p.clone()), key_file: None })?;
            if blake3::Hasher::new().update_reader(&mut r)?.finalize() != want {
                bail!("the encrypted copy of {} doesn't decrypt to it", src.display());
            }
        }
        Lock::Keys { keys, preferred, .. } => {
            let (_, r) = keys::recipients(keys, *preferred)?;
            encrypt_to(src, &tmp, age::Encryptor::with_recipients(r.iter().map(|b| b.as_ref() as &dyn age::Recipient)).map_err(|e| anyhow!("{e}"))?)?;
            age::Decryptor::new_buffered(BufReader::new(File::open(&tmp)?)).map_err(|e| anyhow!("the encrypted copy is unreadable: {e}"))?;
            if fs::metadata(&tmp)?.len() < fs::metadata(src)?.len() {
                bail!("the encrypted copy of {} is shorter than it", src.display());
            }
            decrypts_to(&tmp, src, lock).with_context(|| format!("the encrypted copy of {} doesn't decrypt to it", src.display()))?;
        }
    }
    fs::rename(&tmp, dst)?;
    drop(cleanup);
    Ok(fs::metadata(dst)?.len())
}

/// Whether `path` is one file encrypted on its own (`photo.png.age`), not an archive.
pub fn is_single_file(path: &Path) -> bool {
    let name = path.file_name().map(|n| n.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    name.strip_suffix(".age").is_some_and(|inner| ArchiveFormat::from_file_name(inner).is_none())
}

/// Decrypt a file encrypted on its own into `dest_dir`, under its name without `.age`
/// (never overwriting). Returns the new file.
pub fn decrypt_file(path: &Path, unlock: &Unlock, dest_dir: &Path) -> Result<PathBuf> {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let plain = captare_core::fsutil::sanitize_file_name(name.strip_suffix(".age").or_else(|| name.strip_suffix(".AGE")).unwrap_or(&name));
    let mut r = decrypt_reader(path, unlock)?;
    let (out, file) = captare_core::fsutil::create_unique(&dest_dir.join(plain))?;
    let mut cleanup = Cleanup(vec![out.clone()]);
    let mut w = BufWriter::new(file);
    let mut remaining = DEFAULT_LIMITS.bytes;
    let mut bounded = BoundedReader { inner: &mut *r, remaining: &mut remaining };
    io::copy(&mut bounded, &mut w)?;
    w.flush()?;
    cleanup.0.clear();
    log::debug!("decrypted {} to {}", path.display(), out.display());
    Ok(out)
}

/// With a private key file in `lock`, whether `encrypted` decrypts to exactly `plain`:
/// `Ok(false)` when there is no key file or it doesn't open `encrypted` (another key, a
/// missing file: that is not the new file's fault), an error when it opens to other bytes.
fn decrypts_to(encrypted: &Path, plain: &Path, lock: &Lock) -> Result<bool> {
    let Lock::Keys { key_file: Some(key_file), .. } = lock else { return Ok(false) };
    let mut r = match decrypt_reader(encrypted, &Unlock { password: None, key_file: Some(key_file.clone()) }) {
        Ok(r) => r,
        Err(e) => {
            log::warn!("the private key file doesn't open {}, so only its header is checked: {e:#}", encrypted.display());
            return Ok(false);
        }
    };
    let want = formats::hash_all(&mut BufReader::new(File::open(plain)?))?;
    if formats::hash_all(&mut r)? != want {
        bail!("it decrypts to something else");
    }
    Ok(true)
}

fn encrypt_to(src: &Path, dst: &Path, e: age::Encryptor) -> Result<()> {
    let out = captare_core::fsutil::create_private_file(dst)?;
    let mut w = e.wrap_output(BufWriter::new(out))?;
    io::copy(&mut BufReader::new(File::open(src)?), &mut w)?;
    w.finish()?.into_inner().map_err(|e| e.into_error())?.sync_all()?;
    Ok(())
}

/// What was removed after archiving.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Removed {
    pub files: usize,
    /// Files that changed since they were packed (kept; the archive has the old copy).
    pub kept: usize,
    /// Files that couldn't be deleted (in use, no permission).
    pub failed: usize,
}

/// Whether `archive` (a file name) is one made for `stem`: `stem.7z`, `stem (2).7z.age`, …
pub fn is_named_for(archive: &str, stem: &str) -> bool {
    // Older versions didn't make long names as short.
    [name_start(stem), captare_core::fsutil::sanitize_file_name(stem)].iter().any(|start| archive.strip_prefix(start.as_str()).is_some_and(is_name_end))
}

/// `.7z`, ` (2).7z.age`, …
fn is_name_end(rest: &str) -> bool {
    let rest = match rest.strip_prefix(" (").and_then(|r| r.split_once(')')) {
        Some((n, after)) if !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) => after,
        _ => rest,
    };
    let rest = rest.strip_suffix(".age").unwrap_or(rest);
    ArchiveFormat::ALL.iter().any(|f| rest.strip_prefix('.') == Some(f.extension()))
}

/// Which of `members` are in `archive`, byte for byte. An error when it can't be read.
pub fn holds(archive: &Path, members: &[&Member], unlock: &Unlock, scratch: &Path) -> Result<Vec<bool>> {
    Ok(holds_with_hashes(archive, members, unlock, scratch)?.into_iter().map(|h| h.is_some()).collect())
}

/// As [`holds`], but also returns the verified content fingerprint for each match. The
/// fingerprint is what makes a later original-deletion decision safe even if size and
/// modification time are unchanged.
pub fn holds_with_hashes(archive: &Path, members: &[&Member], unlock: &Unlock, scratch: &Path) -> Result<Vec<Option<Hashed>>> {
    let index: HashMap<&str, usize> = members.iter().enumerate().map(|(i, m)| (m.name.as_str(), i)).collect();
    let mut held = vec![None; members.len()];
    each_file(archive, unlock, scratch, &mut |name, data| {
        if let Some(&i) = index.get(name) {
            let packed = formats::hash_all(data)?;
            let original = File::open(&members[i].path).and_then(|mut f| formats::hash_all(&mut f));
            if original.is_ok_and(|original| original == packed) {
                held[i] = Some(Hashed { name: members[i].name.clone(), len: packed.0, hash: packed.1 });
            }
        }
        Ok(true)
    })?;
    Ok(held)
}

/// Remove a group's originals once its archive is verified. `hashes` are the fingerprints
/// verified while making or reading that archive. A file is deleted only when its current
/// size, age, length and BLAKE3 content still match; a same-size replacement with a restored
/// timestamp is kept. The period folder is removed when nothing else is left in it.
pub fn remove_originals(group: &Group, hashes: &[Hashed]) -> Removed {
    let mut expected: HashMap<&str, Option<Hashed>> = HashMap::new();
    for h in hashes {
        // Duplicate names are ambiguous: never delete based on one of them.
        expected.entry(h.name.as_str()).and_modify(|old| *old = None).or_insert_with(|| Some(h.clone()));
    }
    let mut r = Removed::default();
    for m in &group.members {
        let fingerprint = expected.get(m.name.as_str()).and_then(|h| h.as_ref());
        let same_meta = fs::symlink_metadata(&m.path).is_ok_and(|meta| meta.is_file() && meta.len() == m.size && meta.modified().ok() == Some(m.modified));
        let same = same_meta && fingerprint.is_some_and(|h| {
            File::open(&m.path)
                .and_then(|mut f| formats::hash_all(&mut f))
                .is_ok_and(|(len, hash)| len == m.size && len == h.len && hash == h.hash)
        });
        if !same {
            log::warn!("{} changed or went away since it was archived; not deleting it", m.path.display());
            r.kept += 1;
        } else if let Err(e) = fs::remove_file(&m.path) {
            log::warn!("can't delete {}: {e}", m.path.display());
            r.failed += 1;
        } else {
            r.files += 1;
        }
    }
    if let Some(folder) = &group.folder {
        let left: Vec<_> = fs::read_dir(folder).map(|rd| rd.flatten().collect()).unwrap_or_default();
        if left.iter().all(|e| JUNK.contains(&e.file_name().to_string_lossy().to_ascii_lowercase().as_str())) {
            for e in left {
                let _ = fs::remove_file(e.path());
            }
            match fs::remove_dir(folder) {
                Ok(()) => log::debug!("removed the empty folder {}", folder.display()),
                Err(e) => log::warn!("can't remove the folder {}: {e}", folder.display()),
            }
        } else {
            log::debug!("{} stays: there are {} other things in it", folder.display(), left.len());
        }
    }
    log::debug!("originals of {}: {} deleted, {} kept, {} couldn't be deleted", group.stem, r.files, r.kept, r.failed);
    r
}

/// What opens a locked archive.
#[derive(Default, Clone)]
pub struct Unlock {
    pub password: Option<SecretString>,
    pub key_file: Option<PathBuf>,
}

/// How an archive is locked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Locked {
    No,
    Password,
    Key,
}

/// Whether an archive needs a password or key to open (checked cheaply from its header).
pub fn locked(archive: &Path) -> Result<Locked> {
    let name = archive.file_name().map(|n| n.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    if name.ends_with(".age") {
        let d = age::Decryptor::new_buffered(BufReader::new(File::open(archive)?)).map_err(|e| anyhow!("{e}"))?;
        return Ok(if d.is_scrypt() { Locked::Password } else { Locked::Key });
    }
    let fmt = ArchiveFormat::from_file_name(&name).ok_or_else(|| anyhow!("not an archive"))?;
    match fmt {
        ArchiveFormat::SevenZ => match sevenz_rust2::Archive::open(archive) {
            Ok(a) => Ok(if (0..a.files.len()).any(|i| a.is_file_encrypted(i)) { Locked::Password } else { Locked::No }),
            Err(sevenz_rust2::Error::PasswordRequired) => Ok(Locked::Password),
            Err(e) => Err(anyhow!("7z: {e}")),
        },
        ArchiveFormat::Zip => {
            let mut a = zip::ZipArchive::new(BufReader::new(File::open(archive)?))?;
            for i in 0..a.len() {
                if a.by_index_raw(i)?.encrypted() {
                    return Ok(Locked::Password);
                }
            }
            Ok(Locked::No)
        }
        _ => Ok(Locked::No),
    }
}

/// The most scrypt work (2^n) a password-protected archive may ask for.
const MAX_SCRYPT_WORK: u8 = 21;

/// A reader of the decrypted contents of an `.age` archive.
fn decrypt_reader(archive: &Path, unlock: &Unlock) -> Result<Box<dyn Read>> {
    let d = age::Decryptor::new_buffered(BufReader::new(File::open(archive)?)).map_err(|e| anyhow!("{e}"))?;
    let r = if d.is_scrypt() {
        let pw = unlock.password.clone().ok_or_else(|| anyhow!(NEEDS_PASSWORD))?;
        let mut id = age::scrypt::Identity::new(pw);
        // age refuses a password that takes more than about 16 times what it measures this
        // computer does in a second. Measured while the computer is busy, that refused
        // Captare's own archives with the right password. A fixed bound instead: 2^21 is
        // 2 GiB of memory and a few seconds, above what any computer chooses for its archives.
        id.set_max_work_factor(MAX_SCRYPT_WORK);
        d.decrypt(std::iter::once(&id as &dyn age::Identity)).map_err(|e| match e {
            age::DecryptError::ExcessiveWork { required, .. } => anyhow!("this archive's password takes too much work to check (2^{required}; at most 2^{MAX_SCRYPT_WORK})"),
            _ => anyhow!(WRONG_PASSWORD),
        })?
    } else {
        let file = unlock.key_file.as_deref().ok_or_else(|| anyhow!(NEEDS_KEY))?;
        let ids = keys::load_identities(file).context(BAD_KEY_FILE)?;
        d.decrypt(ids.iter().map(|i| i.as_ref() as &dyn age::Identity)).map_err(|_| anyhow!(WRONG_KEY))?
    };
    Ok(Box::new(r))
}

/// Resource limits for reading an untrusted archive. The byte limit applies to the
/// decompressed data a callback actually consumes, across all members in one pass.
#[derive(Clone, Copy)]
struct Limits {
    members: usize,
    bytes: u64,
}

const DEFAULT_LIMITS: Limits = Limits { members: 100_000, bytes: 64 * 1024 * 1024 * 1024 };

fn size_limit_error() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "archive exceeds the decompressed size limit")
}

/// A reader that charges every byte consumed to one shared remaining budget. When the
/// budget is exhausted it probes once more, so an exactly-at-limit member is allowed but
/// one additional byte is an error.
struct BoundedReader<'r, 'a> {
    inner: &'r mut dyn Read,
    remaining: &'a mut u64,
}

impl Read for BoundedReader<'_, '_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        if *self.remaining == 0 {
            let mut probe = [0u8; 1];
            return match self.inner.read(&mut probe) {
                Ok(0) => Ok(0),
                Ok(_) => Err(size_limit_error()),
                Err(e) => Err(e),
            };
        }
        let max = if *self.remaining < buf.len() as u64 { *self.remaining as usize } else { buf.len() };
        let n = self.inner.read(&mut buf[..max])?;
        *self.remaining -= n as u64;
        Ok(n)
    }
}

/// The archive's format and the plain (decrypted) archive file to read: `archive`
/// itself, or for an age-wrapped 7z/zip a decrypted copy kept in `scratch` (a private
/// folder the caller cleans up).
fn plain_archive(archive: &Path, unlock: &Unlock, scratch: &Path, limits: Limits) -> Result<(ArchiveFormat, Option<PathBuf>)> {
    let name = archive.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let fmt = ArchiveFormat::from_file_name(&name).ok_or_else(|| anyhow!("not an archive"))?;
    if !name.to_ascii_lowercase().ends_with(".age") {
        return Ok((fmt, Some(archive.to_path_buf())));
    }
    if fmt.is_tar() {
        return Ok((fmt, None));
    }
    captare_core::fsutil::ensure_private_dir(scratch)?;
    // Another archive put in its place is another copy.
    let meta = fs::metadata(archive)?;
    let key = blake3::hash(format!("{}|{}|{:?}", archive.display(), meta.len(), meta.modified().ok()).as_bytes()).to_hex();
    let copy = scratch.join(format!("{}.{}", &key[..16], fmt.extension()));
    let one = making(&copy);
    let _one = one.lock().unwrap_or_else(|e| e.into_inner());
    if !copy.exists() {
        log::debug!("decrypting {} to look into it", archive.display());
        let mut r = decrypt_reader(archive, unlock)?;
        let part = with_suffix(&copy, ".partial");
        let cleanup = Cleanup(vec![part.clone()]);
        let mut w = BufWriter::new(captare_core::fsutil::create_private_file(&part)?);
        let mut remaining = limits.bytes;
        let mut bounded = BoundedReader { inner: &mut *r, remaining: &mut remaining };
        io::copy(&mut bounded, &mut w)?;
        w.flush()?;
        drop(w);
        fs::rename(&part, &copy)?;
        drop(cleanup);
    }
    Ok((fmt, Some(copy)))
}

fn each_file_with_limits(
    archive: &Path,
    unlock: &Unlock,
    scratch: &Path,
    limits: Limits,
    f: &mut dyn FnMut(&str, &mut dyn Read) -> Result<bool>,
) -> Result<()> {
    let (fmt, plain) = plain_archive(archive, unlock, scratch, limits)?;
    let pw = unlock.password.as_ref().map(|p| p.expose_secret().to_string());
    let mut count = 0usize;
    let mut remaining = limits.bytes;
    let mut bounded = |name: &str, data: &mut dyn Read| -> Result<bool> {
        count += 1;
        if count > limits.members {
            bail!("archive has too many files (limit {})", limits.members);
        }
        let mut reader = BoundedReader { inner: data, remaining: &mut remaining };
        f(name, &mut reader)
    };
    match plain {
        Some(p) => formats::read_file(fmt, &p, pw.as_deref(), &mut bounded),
        None => formats::read_stream(fmt, decrypt_reader(archive, unlock)?, &mut bounded),
    }
}

fn each_file(archive: &Path, unlock: &Unlock, scratch: &Path, f: &mut dyn FnMut(&str, &mut dyn Read) -> Result<bool>) -> Result<()> {
    each_file_with_limits(archive, unlock, scratch, DEFAULT_LIMITS, f)
}

/// Names and sizes of the files in an archive.
pub fn list(archive: &Path, unlock: &Unlock, scratch: &Path) -> Result<Vec<(String, u64)>> {
    let mut out = Vec::new();
    each_file(archive, unlock, scratch, &mut |name, data| {
        out.push((name.to_string(), io::copy(data, &mut io::sink())?));
        Ok(true)
    })?;
    log::debug!("{} lists {} files", archive.display(), out.len());
    Ok(out)
}

/// Copy `member` out of an archive into `dest_dir` (under its own file name, never
/// overwriting) and return the new file's path.
pub fn extract(archive: &Path, member: &str, unlock: &Unlock, scratch: &Path, dest_dir: &Path) -> Result<PathBuf> {
    let dirs = HashMap::from([(member.to_string(), dest_dir.to_path_buf())]);
    extract_each(archive, &dirs, unlock, scratch)?.remove(member).ok_or_else(|| anyhow!("{member} isn't in {}", archive.display()))
}

/// Copy several files out of an archive in one pass over it (a tar archive is read from the
/// start for every pass): each member named in `dirs` into its folder there, under its own
/// file name, never overwriting. Returns the new files by member; members not in the
/// archive are left out.
pub fn extract_each(archive: &Path, dirs: &HashMap<String, PathBuf>, unlock: &Unlock, scratch: &Path) -> Result<HashMap<String, PathBuf>> {
    let mut done: HashMap<String, PathBuf> = HashMap::new();
    if dirs.is_empty() {
        return Ok(done);
    }
    each_file(archive, unlock, scratch, &mut |name, data| {
        let Some(dir) = dirs.get(name).filter(|_| !done.contains_key(name)) else { return Ok(true) };
        let file_name = captare_core::fsutil::sanitize_file_name(name.rsplit('/').next().unwrap_or(name));
        let (path, file) = captare_core::fsutil::create_unique(&dir.join(&file_name))?;
        let mut cleanup = Cleanup(vec![path.clone()]);
        let mut w = BufWriter::new(file);
        io::copy(data, &mut w)?;
        w.flush()?;
        cleanup.0.clear();
        log::debug!("took {name} out of {} to {}", archive.display(), path.display());
        done.insert(name.to_string(), path);
        // Stop once every file asked for is out.
        Ok(done.len() < dirs.len())
    })?;
    Ok(done)
}

/// Copy every file out of an archive into a new folder named after it inside
/// `dest_dir` (`2026-11`, else `2026-11 (2)`…), keeping the folders inside the archive.
/// Returns the folder and how many files were written.
pub fn extract_all(archive: &Path, unlock: &Unlock, scratch: &Path, dest_dir: &Path) -> Result<(PathBuf, usize)> {
    let name = archive.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let lower = name.to_ascii_lowercase();
    let stem_len = ArchiveFormat::ALL
        .iter()
        .flat_map(|f| [format!(".{}.age", f.extension()), format!(".{}", f.extension())])
        .find(|suffix| lower.ends_with(suffix.as_str()))
        .map(|suffix| name.len() - suffix.len())
        .unwrap_or(name.len());
    let stem = captare_core::fsutil::sanitize_file_name(&name[..stem_len]);
    let mut n = 1;
    let folder = loop {
        let f = dest_dir.join(if n == 1 { stem.clone() } else { format!("{stem} ({n})") });
        match fs::create_dir(&f) {
            Ok(()) => break f,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => n += 1,
            Err(e) => return Err(e.into()),
        }
    };
    let mut count = 0;
    each_file(archive, unlock, scratch, &mut |member, data| {
        // Names come from the archive: never outside the new folder.
        let path = captare_core::fsutil::safe_join(&folder, member)?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let (path, file) = captare_core::fsutil::create_unique(&path)?;
        let mut cleanup = Cleanup(vec![path]);
        let mut w = BufWriter::new(file);
        io::copy(data, &mut w)?;
        w.flush()?;
        cleanup.0.clear();
        count += 1;
        Ok(true)
    })
    .inspect_err(|_| {
        // Nothing taken out (a wrong password, say): no empty folder left behind.
        if count == 0 && fs::remove_dir_all(&folder).is_ok() {
            log::debug!("nothing was taken out of {}", archive.display());
        } else {
            log::warn!("only some files of {} were taken out; they are in {}", archive.display(), folder.display())
        }
    })?;
    log::info!("took {count} files out of {} to {}", archive.display(), folder.display());
    Ok((folder, count))
}

#[cfg(test)]
mod tests;
