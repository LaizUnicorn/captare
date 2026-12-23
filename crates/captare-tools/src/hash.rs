//! File and data hashing (ShareX "Hash checker").

use std::io::Read;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{bail, Context, Result};
use md5::Md5;
use sha1::Sha1;
use sha2::{Digest, Sha256, Sha384, Sha512};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Algorithm {
    Crc32,
    Md5,
    Sha1,
    Sha256,
    Sha384,
    Sha512,
    Blake3,
}

impl Algorithm {
    pub fn all() -> &'static [Algorithm] {
        use Algorithm::*;
        &[Crc32, Md5, Sha1, Sha256, Sha384, Sha512, Blake3]
    }

    pub fn name(self) -> &'static str {
        match self {
            Algorithm::Crc32 => "CRC32",
            Algorithm::Md5 => "MD5",
            Algorithm::Sha1 => "SHA-1",
            Algorithm::Sha256 => "SHA-256",
            Algorithm::Sha384 => "SHA-384",
            Algorithm::Sha512 => "SHA-512",
            Algorithm::Blake3 => "BLAKE3",
        }
    }
}

enum Hasher {
    Crc32(crc32fast::Hasher),
    Md5(Md5),
    Sha1(Sha1),
    Sha256(Sha256),
    Sha384(Sha384),
    Sha512(Sha512),
    Blake3(Box<blake3::Hasher>),
}

impl Hasher {
    fn new(a: Algorithm) -> Hasher {
        match a {
            Algorithm::Crc32 => Hasher::Crc32(crc32fast::Hasher::new()),
            Algorithm::Md5 => Hasher::Md5(Md5::new()),
            Algorithm::Sha1 => Hasher::Sha1(Sha1::new()),
            Algorithm::Sha256 => Hasher::Sha256(Sha256::new()),
            Algorithm::Sha384 => Hasher::Sha384(Sha384::new()),
            Algorithm::Sha512 => Hasher::Sha512(Sha512::new()),
            Algorithm::Blake3 => Hasher::Blake3(Box::new(blake3::Hasher::new())),
        }
    }

    fn update(&mut self, d: &[u8]) {
        match self {
            Hasher::Crc32(h) => h.update(d),
            Hasher::Md5(h) => h.update(d),
            Hasher::Sha1(h) => h.update(d),
            Hasher::Sha256(h) => h.update(d),
            Hasher::Sha384(h) => h.update(d),
            Hasher::Sha512(h) => h.update(d),
            Hasher::Blake3(h) => {
                h.update(d);
            }
        }
    }

    fn finish(self) -> String {
        match self {
            Hasher::Crc32(h) => format!("{:08x}", h.finalize()),
            Hasher::Md5(h) => hex::encode(h.finalize()),
            Hasher::Sha1(h) => hex::encode(h.finalize()),
            Hasher::Sha256(h) => hex::encode(h.finalize()),
            Hasher::Sha384(h) => hex::encode(h.finalize()),
            Hasher::Sha512(h) => hex::encode(h.finalize()),
            Hasher::Blake3(h) => h.finalize().to_hex().to_string(),
        }
    }
}

pub fn hash_bytes(a: Algorithm, data: &[u8]) -> String {
    let mut h = Hasher::new(a);
    h.update(data);
    h.finish()
}

/// Stream a file through the hasher. `progress(done, total)` is called per 1 MiB chunk.
pub fn hash_file(a: Algorithm, path: &Path, progress: &dyn Fn(u64, u64), cancel: &AtomicBool) -> Result<String> {
    let start = std::time::Instant::now();
    let mut f = std::fs::File::open(path).with_context(|| format!("open {}", path.display()))?;
    let meta = f.metadata()?;
    if !meta.is_file() {
        bail!("{} is not a regular file", path.display());
    }
    let total = meta.len();
    let mut h = Hasher::new(a);
    let mut buf = vec![0u8; 1024 * 1024];
    let mut done = 0u64;
    loop {
        if cancel.load(Ordering::Relaxed) {
            bail!("cancelled");
        }
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
        done += n as u64;
        progress(done, total);
    }
    log::debug!("{} of {}: {done} bytes ({} ms)", a.name(), path.display(), start.elapsed().as_millis());
    Ok(h.finish())
}

/// The digest part of a pasted hash: the first word (so a SHA256SUMS line "hash  file" works),
/// without ':' or '-' separators, in lower case.
fn normalize_digest(s: &str) -> String {
    s.split_whitespace().next().unwrap_or("").chars().filter(|c| *c != ':' && *c != '-').collect::<String>().to_ascii_lowercase()
}

/// Compare two hex digests: takes the first word of each, ignores ':' and '-' separators and case, constant time.
pub fn compare(a: &str, b: &str) -> bool {
    use subtle::ConstantTimeEq;
    let a = normalize_digest(a);
    let b = normalize_digest(b);
    if a.is_empty() || a.len() != b.len() {
        return false;
    }
    a.as_bytes().ct_eq(b.as_bytes()).into()
}

/// Whether both digests are as long: those of different lengths are of different algorithms.
pub fn same_length(a: &str, b: &str) -> bool {
    normalize_digest(a).len() == normalize_digest(b).len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vectors() {
        let d = b"abc";
        assert!(!same_length(&hash_bytes(Algorithm::Md5, d), &hash_bytes(Algorithm::Sha256, d)));
        assert!(same_length("AA:BB file.png", "ccdd"));
        assert_eq!(hash_bytes(Algorithm::Crc32, d), "352441c2");
        assert_eq!(hash_bytes(Algorithm::Md5, d), "900150983cd24fb0d6963f7d28e17f72");
        assert_eq!(hash_bytes(Algorithm::Sha1, d), "a9993e364706816aba3e25717850c26c9cd0d89d");
        assert_eq!(hash_bytes(Algorithm::Sha256, d), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        assert!(hash_bytes(Algorithm::Sha384, d).starts_with("cb00753f45a35e8b"));
        assert!(hash_bytes(Algorithm::Sha512, d).starts_with("ddaf35a193617aba"));
        assert_eq!(hash_bytes(Algorithm::Blake3, d), "6437b3ac38465133ffb63b75273a8db548c558465d79db03fd359c6cd5bd9d85");
    }

    #[test]
    fn file_matches_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("f");
        let data: Vec<u8> = (0..3_000_000u32).map(|i| (i % 251) as u8).collect();
        std::fs::write(&p, &data).unwrap();
        let calls = std::cell::Cell::new(0);
        let cancel = AtomicBool::new(false);
        for a in Algorithm::all() {
            let h = hash_file(*a, &p, &|_, _| calls.set(calls.get() + 1), &cancel).unwrap();
            assert_eq!(h, hash_bytes(*a, &data));
        }
        assert!(calls.get() >= 3);
        cancel.store(true, Ordering::Relaxed);
        assert!(hash_file(Algorithm::Md5, &p, &|_, _| {}, &cancel).is_err());
        assert!(hash_file(Algorithm::Md5, dir.path(), &|_, _| {}, &AtomicBool::new(false)).is_err());
    }

    #[test]
    fn compare_works() {
        assert!(compare(" ABCdef\n", "abcdef"));
        assert!(!compare("abc", "abd"));
        assert!(!compare("", ""));
        assert!(!compare("abc", "abcd"));
    }

    #[test]
    fn compare_accepts_sums_lines_and_separators() {
        assert!(compare("abcdef  photo.png", "ABCDEF"));
        assert!(compare("abcdef *photo.png", "abcdef"));
        assert!(compare("AB:CD:EF", "abcdef"));
        assert!(compare("ab-cd-ef", "ab:cd:ef"));
        assert!(!compare("abcdef  photo.png", "abcdee"));
        assert!(!compare("  photo.png", ""));
        assert!(!compare(":-:", ""));
    }
}
