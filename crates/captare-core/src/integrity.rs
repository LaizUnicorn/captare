//! File integrity: a hash of each file Captare writes (captures, recordings, archives,
//! backups), taken when it is written, tells later whether the file is still what was
//! written.
//!
//! Light on resources: the hash of a capture is taken from the bytes already in memory
//! (the file isn't read back); looking at a file only compares its size and date with the
//! ones recorded (no reading); the whole file is read again only for a full check, one
//! file at a time, at most once per [`Integrity::recheck_days`] or when asked.

use serde::{Deserialize, Serialize};
use std::io::Read;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

/// The hash function. All of them are considered safe against quantum computers at these
/// sizes: Grover's algorithm only halves the strength of a hash, and a 256-bit hash keeps
/// 128 bits. SHA-3 is the default: the family NIST's post-quantum standards (ML-KEM,
/// ML-DSA, SLH-DSA) are built on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum HashAlgorithm {
    #[default]
    Sha3_256,
    Sha3_512,
    /// The quickest: the lightest on the processor for large recordings.
    Blake3,
    Sha256,
    Sha512,
}

impl HashAlgorithm {
    pub const ALL: [HashAlgorithm; 5] = [HashAlgorithm::Sha3_256, HashAlgorithm::Sha3_512, HashAlgorithm::Blake3, HashAlgorithm::Sha256, HashAlgorithm::Sha512];

    /// The name written before a stored hash (`sha3-256:…`), so a hash keeps telling how it
    /// was taken after the setting changes.
    pub fn id(self) -> &'static str {
        match self {
            HashAlgorithm::Sha3_256 => "sha3-256",
            HashAlgorithm::Sha3_512 => "sha3-512",
            HashAlgorithm::Blake3 => "blake3",
            HashAlgorithm::Sha256 => "sha256",
            HashAlgorithm::Sha512 => "sha512",
        }
    }

    /// The name shown in Settings.
    pub fn label(self) -> &'static str {
        match self {
            HashAlgorithm::Sha3_256 => "SHA3-256",
            HashAlgorithm::Sha3_512 => "SHA3-512",
            HashAlgorithm::Blake3 => "BLAKE3",
            HashAlgorithm::Sha256 => "SHA-256",
            HashAlgorithm::Sha512 => "SHA-512",
        }
    }

    pub fn from_id(id: &str) -> Option<HashAlgorithm> {
        HashAlgorithm::ALL.into_iter().find(|a| a.id() == id)
    }
}

/// Settings of the integrity checks (`[integrity]`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Integrity {
    /// Record a hash of every file Captare writes, and check files against it.
    pub enabled: bool,
    pub algorithm: HashAlgorithm,
    /// Days between full checks of a file (reading it all again). 0: only when asked.
    pub recheck_days: u32,
}

impl Default for Integrity {
    fn default() -> Self {
        Self { enabled: true, algorithm: HashAlgorithm::default(), recheck_days: 7 }
    }
}

enum Hasher {
    Sha3_256(sha3::Sha3_256),
    Sha3_512(sha3::Sha3_512),
    Blake3(Box<blake3::Hasher>),
    Sha256(sha2::Sha256),
    Sha512(sha2::Sha512),
}

impl Hasher {
    fn new(a: HashAlgorithm) -> Hasher {
        use sha2::Digest as _;
        match a {
            HashAlgorithm::Sha3_256 => Hasher::Sha3_256(sha3::Sha3_256::new()),
            HashAlgorithm::Sha3_512 => Hasher::Sha3_512(sha3::Sha3_512::new()),
            HashAlgorithm::Blake3 => Hasher::Blake3(Box::default()),
            HashAlgorithm::Sha256 => Hasher::Sha256(sha2::Sha256::new()),
            HashAlgorithm::Sha512 => Hasher::Sha512(sha2::Sha512::new()),
        }
    }

    fn update(&mut self, b: &[u8]) {
        use sha2::Digest as _;
        match self {
            Hasher::Sha3_256(h) => h.update(b),
            Hasher::Sha3_512(h) => h.update(b),
            Hasher::Blake3(h) => {
                h.update(b);
            }
            Hasher::Sha256(h) => h.update(b),
            Hasher::Sha512(h) => h.update(b),
        }
    }

    fn finish(self, a: HashAlgorithm) -> String {
        use sha2::Digest as _;
        let bytes: Vec<u8> = match self {
            Hasher::Sha3_256(h) => h.finalize().to_vec(),
            Hasher::Sha3_512(h) => h.finalize().to_vec(),
            Hasher::Blake3(h) => h.finalize().as_bytes().to_vec(),
            Hasher::Sha256(h) => h.finalize().to_vec(),
            Hasher::Sha512(h) => h.finalize().to_vec(),
        };
        let mut s = String::with_capacity(a.id().len() + 1 + bytes.len() * 2);
        s.push_str(a.id());
        s.push(':');
        for b in bytes {
            s.push_str(&format!("{b:02x}"));
        }
        s
    }
}

/// `algorithm:hex` of `bytes`.
pub fn hash_bytes(a: HashAlgorithm, bytes: &[u8]) -> String {
    let mut h = Hasher::new(a);
    h.update(bytes);
    h.finish(a)
}

/// `algorithm:hex` of the file at `path`, read in pieces (a large recording never sits in
/// memory whole). `stop` ends it early (`Interrupted`), for quitting.
pub fn hash_file(a: HashAlgorithm, path: &Path, stop: &AtomicBool) -> std::io::Result<String> {
    let mut f = std::fs::File::open(path)?;
    let mut h = Hasher::new(a);
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        if stop.load(Ordering::Relaxed) {
            return Err(std::io::Error::new(std::io::ErrorKind::Interrupted, "stopped"));
        }
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(h.finish(a))
}

/// Whether the file still has the stored hash (taken with the function the hash names).
/// `None`: the stored hash names a function this version doesn't know.
pub fn matches(stored: &str, path: &Path, stop: &AtomicBool) -> std::io::Result<Option<bool>> {
    let Some(a) = stored.split_once(':').and_then(|(id, _)| HashAlgorithm::from_id(id)) else {
        return Ok(None);
    };
    Ok(Some(hash_file(a, path, stop)? == stored))
}

/// Size and modification time (milliseconds since 1970) of a file, as recorded beside its
/// hash: when either differs later, the file changed since it was written.
pub fn stamp(meta: &std::fs::Metadata) -> (u64, i64) {
    let modified = meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_millis() as i64);
    (meta.len(), modified)
}

/// What a recorded hash says about a file, from the last check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// Matched (or not checked in full yet, and the size and date are unchanged).
    Good,
    /// Size or date differ from when it was written: edited elsewhere, replaced or damaged.
    Changed,
    /// Same size and date, but the contents no longer match the hash: damaged on the disk.
    Corrupt,
}

/// A recorded hash (`file_hashes` in the history database).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Record {
    pub hash: String,
    pub size: u64,
    pub modified: i64,
    /// When the file was last read in full and compared (seconds since 1970).
    pub verified: i64,
    /// The last full check found other contents.
    pub corrupt: bool,
}

impl Record {
    /// The verdict from the file's metadata alone (no reading).
    pub fn verdict(&self, meta: &std::fs::Metadata) -> Verdict {
        let (size, modified) = stamp(meta);
        if size != self.size || modified != self.modified {
            Verdict::Changed
        } else if self.corrupt {
            Verdict::Corrupt
        } else {
            Verdict::Good
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_function_gives_its_known_answer() {
        // Published test vectors for "abc".
        let want = [
            (HashAlgorithm::Sha3_256, "3a985da74fe225b2045c172d6bd390bd855f086e3e9d525b46bfe24511431532"),
            (HashAlgorithm::Sha256, "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"),
            (HashAlgorithm::Blake3, "6437b3ac38465133ffb63b75273a8db548c558465d79db03fd359c6cd5bd9d85"),
        ];
        for (a, hex) in want {
            assert_eq!(hash_bytes(a, b"abc"), format!("{}:{hex}", a.id()));
        }
        assert_eq!(hash_bytes(HashAlgorithm::Sha3_512, b"abc").len(), "sha3-512:".len() + 128);
        assert_eq!(hash_bytes(HashAlgorithm::Sha512, b"abc").len(), "sha512:".len() + 128);
    }

    #[test]
    fn a_file_hashes_like_its_bytes_and_a_change_is_found() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("shot.png");
        let data: Vec<u8> = (0..700_000u32).map(|i| (i % 251) as u8).collect();
        std::fs::write(&p, &data).unwrap();
        let stop = AtomicBool::new(false);
        for a in HashAlgorithm::ALL {
            let h = hash_bytes(a, &data);
            assert_eq!(hash_file(a, &p, &stop).unwrap(), h);
            assert_eq!(matches(&h, &p, &stop).unwrap(), Some(true));
        }
        let h = hash_bytes(HashAlgorithm::default(), &data);
        let mut bad = data.clone();
        bad[123_456] ^= 1;
        std::fs::write(&p, &bad).unwrap();
        assert_eq!(matches(&h, &p, &stop).unwrap(), Some(false));
        assert_eq!(matches("md4:00", &p, &stop).unwrap(), None);
        stop.store(true, Ordering::Relaxed);
        assert_eq!(hash_file(HashAlgorithm::Blake3, &p, &stop).unwrap_err().kind(), std::io::ErrorKind::Interrupted);
    }

    #[test]
    fn the_verdict_follows_size_date_and_the_last_check() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("a.bin");
        std::fs::write(&p, b"twelve bytes").unwrap();
        let meta = std::fs::metadata(&p).unwrap();
        let (size, modified) = stamp(&meta);
        let mut r = Record { hash: String::new(), size, modified, verified: 0, corrupt: false };
        assert_eq!(r.verdict(&meta), Verdict::Good);
        r.corrupt = true;
        assert_eq!(r.verdict(&meta), Verdict::Corrupt);
        r.size += 1;
        assert_eq!(r.verdict(&meta), Verdict::Changed);
    }
}
