//! What keeps a file whole on its way: sources that notice when a file is changed while it
//! is sent, checksums to compare with a service's, and downloads that only take their place
//! once they are complete and on the disk.

use std::collections::HashSet;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, SystemTime};

use anyhow::{anyhow, bail, Context, Result};
use sha2::Digest;

use crate::{Refused, UploadData};

/// Size and date of a file: the same again means it was not changed in between.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Stamp {
    len: u64,
    modified: Option<SystemTime>,
}

impl Stamp {
    fn of(f: &File) -> io::Result<Stamp> {
        let m = f.metadata()?;
        Ok(Stamp { len: m.len(), modified: m.modified().ok() })
    }
}

/// Another try sends the file as it is then.
fn changed() -> io::Error {
    io::Error::other("the file was changed while it was being sent")
}

/// Reads a file from some byte to its end and fails when it is changed meanwhile, before
/// its last bytes are given out: what is sent then is never taken for a whole file.
pub(crate) struct Steady {
    f: File,
    stamp: Stamp,
    left: u64,
}

impl Steady {
    pub(crate) fn open(path: &Path) -> io::Result<Steady> {
        Steady::open_at(path, 0)
    }
    pub(crate) fn open_at(path: &Path, from: u64) -> io::Result<Steady> {
        let mut f = File::open(path)?;
        let stamp = Stamp::of(&f)?;
        let left = stamp.len.checked_sub(from).ok_or_else(changed)?;
        if from > 0 {
            f.seek(SeekFrom::Start(from))?;
        }
        Ok(Steady { f, stamp, left })
    }
    /// How many bytes are still to come.
    pub(crate) fn left(&self) -> u64 {
        self.left
    }
}

impl Read for Steady {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.left == 0 || buf.is_empty() {
            return Ok(0);
        }
        let most = usize::try_from(self.left).unwrap_or(usize::MAX).min(buf.len());
        let n = self.f.read(&mut buf[..most])?;
        if n == 0 || (n as u64 == self.left && Stamp::of(&self.f)? != self.stamp) {
            return Err(changed());
        }
        self.left -= n as u64;
        Ok(n)
    }
}

impl UploadData {
    /// What a file looks like now (`None`: not a file, it can't change).
    pub(crate) fn stamp(&self) -> io::Result<Option<Stamp>> {
        match self {
            UploadData::File { path, .. } => Stamp::of(&File::open(path)?).map(Some),
            _ => Ok(None),
        }
    }

    /// Fails when the file is no longer as it was at `stamp`.
    pub(crate) fn unchanged_since(&self, stamp: Option<Stamp>) -> Result<()> {
        if self.stamp()? != stamp {
            return Err(changed().into());
        }
        Ok(())
    }

    /// The bytes of a file, picture or text.
    pub(crate) fn reader(&self) -> Result<Box<dyn Read + Send>> {
        Ok(match self {
            UploadData::File { path, .. } => Box::new(Steady::open(path).with_context(|| format!("cannot open {}", path.display()))?),
            UploadData::Bytes { data, .. } => Box::new(io::Cursor::new(crate::multipart::ArcBytes(data.clone()))),
            UploadData::Text { text, .. } => Box::new(io::Cursor::new(text.clone().into_bytes())),
            UploadData::Url(_) => bail!("cannot upload a URL as a file"),
        })
    }

    /// Up to `len` bytes from `offset` (for uploads in parts).
    pub(crate) fn range(&self, offset: u64, len: u64) -> Result<Vec<u8>> {
        let part = |b: &[u8]| {
            let at = |n: u64| usize::try_from(n).unwrap_or(usize::MAX).min(b.len());
            b[at(offset)..at(offset.saturating_add(len))].to_vec()
        };
        match self {
            UploadData::File { path, .. } => {
                let mut f = File::open(path)?;
                f.seek(SeekFrom::Start(offset))?;
                let mut buf = Vec::with_capacity(len as usize);
                f.take(len).read_to_end(&mut buf)?;
                Ok(buf)
            }
            UploadData::Bytes { data, .. } => Ok(part(data)),
            UploadData::Text { text, .. } => Ok(part(text.as_bytes())),
            UploadData::Url(_) => bail!("cannot upload a URL as a file"),
        }
    }

    pub(crate) fn hash<D: Digest>(&self) -> Result<Vec<u8>> {
        let (mut r, mut h) = (self.reader()?, D::new());
        let mut buf = vec![0u8; 256 * 1024];
        loop {
            match r.read(&mut buf)? {
                0 => return Ok(h.finalize().to_vec()),
                n => h.update(&buf[..n]),
            }
        }
    }

    /// Dropbox's `content_hash`: the SHA-256 of the SHA-256s of every 4 MiB.
    pub(crate) fn dropbox_hash(&self) -> Result<Vec<u8>> {
        let mut r = self.reader()?;
        let mut all = sha2::Sha256::new();
        let mut block = Vec::with_capacity(4 << 20);
        loop {
            block.clear();
            r.by_ref().take(4 << 20).read_to_end(&mut block)?;
            if block.is_empty() {
                return Ok(all.finalize().to_vec());
            }
            all.update(sha2::Sha256::digest(&block));
        }
    }
}

/// The checksum a service reports for the stored file must be the sent one's (`None`: it
/// reports none).
pub(crate) fn check_hash(service: &str, stored: Option<Vec<u8>>, sent: impl FnOnce() -> Result<Vec<u8>>) -> Result<()> {
    let Some(stored) = stored else { return Ok(()) };
    if sent()? != stored {
        return Err(anyhow!("the copy {service} stored is damaged (its checksum is different)"));
    }
    log::debug!("{service}: the stored copy has the same checksum");
    Ok(())
}

/// Wait before the `attempt`th new try (1, 2, 4… seconds); stopping ends it at once.
pub(crate) fn pause(attempt: u32, cancel: &AtomicBool) -> Result<()> {
    for _ in 0..10 * (1u32 << (attempt.clamp(1, 5) - 1)) {
        if cancel.load(Ordering::Relaxed) {
            return Err(crate::Cancelled("transfer cancelled").into());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Ok(())
}

/// Unfinished files in use: two transfers of the same name must not write into one.
static IN_USE: Mutex<Option<HashSet<String>>> = Mutex::new(None);

/// The name a file has until all of it is there (`.photo.png.part`), held while in use.
pub(crate) struct Unfinished {
    pub(crate) name: String,
    key: String,
}

impl Unfinished {
    /// For `file` in the folder `place` (on this computer or a server).
    pub(crate) fn name(place: &str, file: &str) -> Unfinished {
        let mut used = IN_USE.lock().unwrap_or_else(|e| e.into_inner());
        let used = used.get_or_insert_default();
        let mut n = 0;
        loop {
            let name = if n == 0 { format!(".{file}.part") } else { format!(".{file}.{n}.part") };
            let key = format!("{place}\n{name}");
            if used.insert(key.clone()) {
                return Unfinished { name, key };
            }
            n += 1;
        }
    }
}

impl Drop for Unfinished {
    fn drop(&mut self) {
        if let Some(used) = IN_USE.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            used.remove(&self.key);
        }
    }
}

/// Servers that can't put a finished upload into its place (no renaming, or no such names):
/// they get the file under its own name right away.
static DIRECT: Mutex<Option<HashSet<String>>> = Mutex::new(None);

pub(crate) fn stores_directly(server: &str) -> bool {
    DIRECT.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|d| d.contains(server))
}

pub(crate) fn store_directly(server: &str) {
    log::debug!("{server} can't rename a finished upload into its place: files are stored under their own name from now on");
    DIRECT.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_default().insert(server.to_string());
}

/// A file that is written under another name beside its place and moved there once it is
/// complete and on the disk. Dropped before that, nothing of it stays, and what was at its
/// place is untouched.
pub(crate) struct PartFile {
    tmp: PathBuf,
    dest: PathBuf,
    f: Option<File>,
    pub(crate) written: u64,
    /// The most there is room for.
    max: u64,
}

/// A problem on this computer's side: the same again on another try.
fn here(what: String) -> impl FnOnce(io::Error) -> anyhow::Error {
    move |e| Refused(format!("{what}: {e}")).into()
}

impl PartFile {
    pub(crate) fn create(dest: &Path, max: u64) -> Result<PartFile> {
        if dest.file_name().is_none() {
            bail!("invalid destination path");
        }
        // A UUID name is not predictable or shared with another Captare process. Creation
        // is create-new-only: a stale file is never removed or truncated underneath us.
        let tmp = dest.with_file_name(format!(".captare-{}.part", uuid::Uuid::new_v4().simple()));
        let mut part = PartFile { tmp, dest: dest.to_path_buf(), f: None, written: 0, max };
        part.f = Some(captare_core::fsutil::create_new_private_file(&part.tmp).map_err(here(format!("cannot create {}", part.tmp.display())))?);
        Ok(part)
    }

    pub(crate) fn write(&mut self, b: &[u8]) -> Result<()> {
        let size = self.written + b.len() as u64;
        if size > self.max {
            return Err(crate::http::no_room(size, self.max));
        }
        let f = self.f.as_mut().ok_or_else(|| anyhow!("closed"))?;
        f.write_all(b).map_err(here(format!("cannot write {}", self.tmp.display())))?;
        self.written = size;
        Ok(())
    }

    pub(crate) fn max(&self) -> u64 {
        self.max
    }

    /// Begin again with an empty file.
    pub(crate) fn restart(&mut self) -> Result<()> {
        let f = self.f.as_mut().ok_or_else(|| anyhow!("closed"))?;
        f.set_len(0).and_then(|()| f.rewind()).map_err(here(format!("cannot write {}", self.tmp.display())))?;
        self.written = 0;
        Ok(())
    }

    /// All of the `total` bytes that were announced (0: they weren't) are here, and no more.
    pub(crate) fn complete(&self, total: u64) -> Result<()> {
        if total > 0 && self.written != total {
            bail!("only {} of {total} bytes arrived", self.written);
        }
        Ok(())
    }

    fn finish(&mut self) -> Result<()> {
        let f = self.f.take().ok_or_else(|| anyhow!("closed"))?;
        captare_core::fsutil::to_disk(&f).map_err(here(format!("cannot write {}", self.tmp.display())))
    }

    /// Move it to its place.
    pub(crate) fn commit(mut self) -> Result<u64> {
        self.finish()?;
        captare_core::fsutil::move_into_place(&self.tmp, &self.dest).map_err(here(format!("cannot write {}", self.dest.display())))?;
        Ok(self.written)
    }

    /// Move it to its place, or beside it (`name (1).png`) when that is taken.
    pub(crate) fn commit_unique(mut self) -> Result<PathBuf> {
        self.finish()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&self.tmp, std::fs::Permissions::from_mode(0o644))
                .map_err(here(format!("cannot write {}", self.tmp.display())))?;
        }
        // The no-replace move keeps the name reserved until the rename/hard link itself.
        // There is no interval in which another process can take the name and have its
        // non-empty file replaced (or have its empty placeholder removed by our cleanup).
        captare_core::fsutil::move_into_place_unique(&self.tmp, &self.dest)
            .map_err(here(format!("cannot write {}", self.dest.display())))
    }
}

impl Drop for PartFile {
    fn drop(&mut self) {
        // Closed first: Windows doesn't delete an open file.
        self.f = None;
        // Gone already when it was moved to its place.
        if let Err(e) = std::fs::remove_file(&self.tmp)
            && e.kind() != io::ErrorKind::NotFound
        {
            log::warn!("cannot remove the unfinished file {}: {e}", self.tmp.display());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(dir: &Path, b: &[u8]) -> UploadData {
        let path = dir.join("a.bin");
        std::fs::write(&path, b).unwrap();
        UploadData::File { path, name: "a.bin".into(), mime: "application/octet-stream".into() }
    }

    #[test]
    fn a_file_changed_while_it_is_sent_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.bin");
        let old = vec![1u8; 1000];
        for new in [vec![1u8; 400], vec![1u8; 2000], vec![2u8; 1000]] {
            std::fs::write(&path, &old).unwrap();
            File::options().write(true).open(&path).unwrap().set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000)).unwrap();
            let mut r = Steady::open(&path).unwrap();
            let mut got = [0u8; 300];
            r.read_exact(&mut got).unwrap();
            std::fs::write(&path, &new).unwrap();
            let mut rest = Vec::new();
            let e = r.read_to_end(&mut rest).unwrap_err();
            assert!(e.to_string().contains("changed"), "{e}");
            assert!(300 + rest.len() < old.len(), "the last bytes must not be sent");
        }
        std::fs::write(&path, &old).unwrap();
        let mut all = Vec::new();
        Steady::open_at(&path, 990).unwrap().read_to_end(&mut all).unwrap();
        assert_eq!(all.len(), 10);
        assert!(Steady::open_at(&path, 1001).is_err());
    }

    #[test]
    fn checksums() {
        let dir = tempfile::tempdir().unwrap();
        let d = file(dir.path(), b"abc");
        assert_eq!(hex::encode(d.hash::<md5::Md5>().unwrap()), "900150983cd24fb0d6963f7d28e17f72");
        // One block: the SHA-256 of its SHA-256.
        assert_eq!(d.dropbox_hash().unwrap(), sha2::Sha256::digest(sha2::Sha256::digest(b"abc")).to_vec());
        let big = vec![7u8; (4 << 20) + 1];
        let two = [sha2::Sha256::digest(&big[..4 << 20]), sha2::Sha256::digest(&big[4 << 20..])].concat();
        assert_eq!(file(dir.path(), &big).dropbox_hash().unwrap(), sha2::Sha256::digest(two).to_vec());
        assert!(check_hash("X", None, || panic!("not needed")).is_ok());
        assert!(check_hash("X", Some(vec![1]), || Ok(vec![1])).is_ok());
        let e = check_hash("X", Some(vec![1]), || Ok(vec![2])).unwrap_err();
        assert!(crate::is_retryable(&e));
    }

    #[test]
    fn unfinished_files_never_touch_the_place_nor_each_other() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("a.png");
        std::fs::write(&dest, b"old").unwrap();
        let count = || std::fs::read_dir(dir.path()).unwrap().count();
        let mut a = PartFile::create(&dest, 100).unwrap();
        let mut b = PartFile::create(&dest, 100).unwrap();
        assert_ne!(a.tmp, b.tmp, "temporary names must not be shared between processes or transfers");
        assert!(a.tmp.file_name().is_some_and(|n| n.to_string_lossy().starts_with(".captare-")));
        a.write(b"AAAA").unwrap();
        b.write(b"BB").unwrap();
        assert!(a.complete(5).is_err() && a.complete(3).is_err() && a.complete(4).is_ok() && a.complete(0).is_ok());
        assert_eq!(std::fs::read(&dest).unwrap(), b"old");
        drop(b);
        assert_eq!(count(), 2);
        a.restart().unwrap();
        a.write(b"new").unwrap();
        assert_eq!(a.commit().unwrap(), 3);
        assert_eq!(std::fs::read(&dest).unwrap(), b"new");
        let mut c = PartFile::create(&dest, 100).unwrap();
        c.write(b"more").unwrap();
        let beside = c.commit_unique().unwrap();
        assert_eq!((std::fs::read(&dest).unwrap(), std::fs::read(&beside).unwrap()), (b"new".to_vec(), b"more".to_vec()));
        assert_eq!(count(), 2);
        // No room is this computer's problem: not tried again.
        let e = PartFile::create(&dest, 2).unwrap().write(b"123").unwrap_err();
        assert!(!crate::is_retryable(&e));
    }
}
