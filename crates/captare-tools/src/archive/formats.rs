//! Writing and reading the archive formats. Every file is hashed (BLAKE3) as it is written
//! and again when the archive is read back, so an archive is only trusted once every
//! file in it reads back identical.

use std::collections::HashMap;
use std::fs::File;
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{anyhow, bail, Context, Result};
use captare_core::config::{ArchiveFormat, ArchiveLevel};

use super::Member;

/// Name, length and hash of a file as it went into an archive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Hashed {
    pub name: String,
    pub len: u64,
    pub hash: blake3::Hash,
}

/// Reads at most `limit` bytes and hashes what it reads.
struct HashRead<R> {
    inner: io::Take<R>,
    hasher: blake3::Hasher,
    len: u64,
}

impl<R: Read> HashRead<R> {
    fn new(inner: R, limit: u64) -> Self {
        Self { inner: inner.take(limit), hasher: blake3::Hasher::new(), len: 0 }
    }
}

impl<R: Read> Read for HashRead<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.hasher.update(&buf[..n]);
        self.len += n as u64;
        Ok(n)
    }
}

pub(crate) fn hash_all(r: &mut dyn Read) -> io::Result<(u64, blake3::Hash)> {
    let mut hasher = blake3::Hasher::new();
    let mut buf = vec![0u8; 256 * 1024];
    let mut len = 0u64;
    loop {
        let n = r.read(&mut buf)?;
        if n == 0 {
            return Ok((len, hasher.finalize()));
        }
        hasher.update(&buf[..n]);
        len += n as u64;
    }
}

/// Remembers whether anything was read.
struct Noted<'a> {
    inner: &'a mut dyn Read,
    read: bool,
}

impl Read for Noted<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.read = true;
        self.inner.read(buf)
    }
}

fn threads() -> u32 {
    let n = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(2) as u32;
    (n / 2).clamp(1, 8)
}

fn check_cancel(cancel: &AtomicBool) -> Result<()> {
    if cancel.load(Ordering::Relaxed) {
        bail!("cancelled");
    }
    Ok(())
}

/// Open a member's file and check it is still the size it was when planned. `None`: it is
/// gone, and may be.
fn open_member(m: &Member) -> Result<Option<File>> {
    let f = match File::open(&m.path) {
        Err(e) if m.may_go && e.kind() == io::ErrorKind::NotFound => {
            log::debug!("{} is gone; left out", m.path.display());
            return Ok(None);
        }
        f => f.with_context(|| format!("can't read {}", m.path.display()))?,
    };
    let len = f.metadata()?.len();
    if len != m.size {
        bail!("{} changed while archiving", m.path.display());
    }
    Ok(Some(f))
}

fn finish_hash(m: &Member, r: HashRead<impl Read>) -> Result<Hashed> {
    if r.len != m.size {
        bail!("{} changed while archiving", m.path.display());
    }
    Ok(Hashed { name: m.name.clone(), len: r.len, hash: r.hasher.finalize() })
}

/// Write `members` to a new archive at `out`. `password` locks 7z and zip archives with
/// their own AES-256 (tar archives are locked by wrapping them in age instead).
pub(crate) fn write(format: ArchiveFormat, level: ArchiveLevel, password: Option<&str>, members: &[Member], out: &Path, cancel: &AtomicBool) -> Result<Vec<Hashed>> {
    let file = captare_core::fsutil::create_private_file(out).with_context(|| format!("can't create {}", out.display()))?;
    let mut hashed = Vec::with_capacity(members.len());
    match format {
        ArchiveFormat::SevenZ => {
            use sevenz_rust2::encoder_options::Lzma2Options;
            use sevenz_rust2::{ArchiveEntry, ArchiveWriter, EncoderConfiguration};
            let preset = match level {
                ArchiveLevel::Fast => 1,
                ArchiveLevel::Normal => 5,
                ArchiveLevel::Best => 9,
            };
            let mut w = ArchiveWriter::new(BufWriter::new(file)).map_err(|e| anyhow!("7z: {e}"))?;
            let mut methods: Vec<EncoderConfiguration> = Vec::new();
            if let Some(pw) = password {
                methods.push(seven_zip_aes(pw).into());
                // File names are locked too.
                w.set_encrypt_header(true);
            } else {
                w.set_encrypt_header(false);
            }
            methods.push(Lzma2Options::from_level_mt(preset, threads(), 0).into());
            w.set_content_methods(methods);
            for m in members {
                check_cancel(cancel)?;
                let Some(f) = open_member(m)? else { continue };
                let mut r = HashRead::new(f, m.size);
                // One block per file: a single file is quick to take out again.
                w.push_archive_entry(ArchiveEntry::from_path(&m.path, m.name.clone()), Some(&mut r)).map_err(|e| anyhow!("7z: {e}"))?;
                hashed.push(finish_hash(m, r)?);
            }
            let out = w.finish().map_err(|e| anyhow!("7z: {e}"))?;
            out.into_inner().map_err(|e| e.into_error())?.sync_all()?;
        }
        ArchiveFormat::Zip => {
            use zip::write::SimpleFileOptions;
            let level = match level {
                ArchiveLevel::Fast => 1,
                ArchiveLevel::Normal => 6,
                ArchiveLevel::Best => 9,
            };
            let mut w = zip::ZipWriter::new(BufWriter::new(file));
            for m in members {
                check_cancel(cancel)?;
                let Some(f) = open_member(m)? else { continue };
                let mut opts = SimpleFileOptions::default()
                    .compression_method(zip::CompressionMethod::Deflated)
                    .compression_level(Some(level))
                    .large_file(m.size >= u32::MAX as u64)
                    .last_modified_time(zip_time(m.modified));
                if let Some(pw) = password {
                    opts = opts.with_aes_encryption(zip::AesMode::Aes256, pw);
                }
                w.start_file(m.name.as_str(), opts)?;
                let mut r = HashRead::new(f, m.size);
                io::copy(&mut r, &mut w)?;
                hashed.push(finish_hash(m, r)?);
            }
            let out = w.finish()?;
            out.into_inner().map_err(|e| e.into_error())?.sync_all()?;
        }
        ArchiveFormat::TarZst => {
            let level = match level {
                ArchiveLevel::Fast => 3,
                ArchiveLevel::Normal => 9,
                ArchiveLevel::Best => 19,
            };
            let mut enc = zstd::Encoder::new(BufWriter::new(file), level)?;
            enc.include_checksum(true)?;
            enc.multithread(threads())?;
            let enc = write_tar(enc, members, cancel, &mut hashed)?;
            enc.finish()?.into_inner().map_err(|e| e.into_error())?.sync_all()?;
        }
        ArchiveFormat::TarXz => {
            use lzma_rust2::{XzOptions, XzWriter};
            let preset = match level {
                ArchiveLevel::Fast => 1,
                ArchiveLevel::Normal => 6,
                ArchiveLevel::Best => 9,
            };
            let w = XzWriter::new(BufWriter::new(file), XzOptions::with_preset(preset))?;
            let w = write_tar(w, members, cancel, &mut hashed)?;
            w.finish()?.into_inner().map_err(|e| e.into_error())?.sync_all()?;
        }
        ArchiveFormat::TarLz => {
            use lzma_rust2::{LzipOptions, LzipWriter};
            let preset = match level {
                ArchiveLevel::Fast => 1,
                ArchiveLevel::Normal => 6,
                ArchiveLevel::Best => 9,
            };
            let w = LzipWriter::new(BufWriter::new(file), LzipOptions::with_preset(preset));
            let w = write_tar(w, members, cancel, &mut hashed)?;
            w.finish()?.into_inner().map_err(|e| e.into_error())?.sync_all()?;
        }
        ArchiveFormat::TarGz => {
            let level = match level {
                ArchiveLevel::Fast => 1,
                ArchiveLevel::Normal => 6,
                ArchiveLevel::Best => 9,
            };
            let w = flate2::write::GzEncoder::new(BufWriter::new(file), flate2::Compression::new(level));
            let w = write_tar(w, members, cancel, &mut hashed)?;
            w.finish()?.into_inner().map_err(|e| e.into_error())?.sync_all()?;
        }
        ArchiveFormat::TarBz2 => {
            let level = match level {
                ArchiveLevel::Fast => 1,
                ArchiveLevel::Normal => 6,
                ArchiveLevel::Best => 9,
            };
            let w = bzip2::write::BzEncoder::new(BufWriter::new(file), bzip2::Compression::new(level));
            let w = write_tar(w, members, cancel, &mut hashed)?;
            w.finish()?.into_inner().map_err(|e| e.into_error())?.sync_all()?;
        }
        ArchiveFormat::TarLz4 => {
            let info = lz4_flex::frame::FrameInfo::new().content_checksum(true);
            let w = lz4_flex::frame::FrameEncoder::with_frame_info(info, BufWriter::new(file));
            let w = write_tar(w, members, cancel, &mut hashed)?;
            w.finish()?.into_inner().map_err(|e| e.into_error())?.sync_all()?;
        }
        ArchiveFormat::TarBr => {
            let level = match level {
                ArchiveLevel::Fast => 3,
                ArchiveLevel::Normal => 6,
                ArchiveLevel::Best => 11,
            };
            let w = brotli::CompressorWriter::new(BufWriter::new(file), 64 * 1024, level, 22);
            let w = write_tar(w, members, cancel, &mut hashed)?;
            w.into_inner().into_inner().map_err(|e| e.into_error())?.sync_all()?;
        }
        ArchiveFormat::Tar => {
            let w = write_tar(BufWriter::new(file), members, cancel, &mut hashed)?;
            w.into_inner().map_err(|e| e.into_error())?.sync_all()?;
        }
    }
    Ok(hashed)
}

/// The key is stretched 2^19 rounds, as 7-Zip itself does; the library default of 2^8 makes
/// guessing passwords cheap. Readers take the count from the archive, so old ones still open.
pub(crate) const SEVEN_ZIP_KEY_ROUNDS_POWER: u8 = 19;

fn seven_zip_aes(password: &str) -> sevenz_rust2::encoder_options::AesEncoderOptions {
    let mut aes = sevenz_rust2::encoder_options::AesEncoderOptions::new(password.into());
    aes.num_cycles_power = SEVEN_ZIP_KEY_ROUNDS_POWER;
    aes
}

fn write_tar<W: Write>(w: W, members: &[Member], cancel: &AtomicBool, hashed: &mut Vec<Hashed>) -> Result<W> {
    let mut b = tar::Builder::new(w);
    for m in members {
        check_cancel(cancel)?;
        let Some(f) = open_member(m)? else { continue };
        let meta = f.metadata()?;
        let mut h = tar::Header::new_gnu();
        h.set_metadata(&meta);
        h.set_size(m.size);
        h.set_mode(0o644);
        let mut r = HashRead::new(f, m.size);
        b.append_data(&mut h, &m.name, &mut r)?;
        hashed.push(finish_hash(m, r)?);
    }
    Ok(b.into_inner()?)
}

fn zip_time(t: std::time::SystemTime) -> zip::DateTime {
    use chrono::{Datelike, Timelike};
    let d: chrono::DateTime<chrono::Local> = t.into();
    zip::DateTime::from_date_and_time(d.year().clamp(1980, 2107) as u16, d.month() as u8, d.day() as u8, d.hour() as u8, d.minute() as u8, d.second().min(59) as u8)
        .unwrap_or_default()
}

/// Call `f` with each file in a 7z or zip archive (or any format, when it is a file).
/// `f` returns `false` to stop early.
pub(crate) fn read_file(format: ArchiveFormat, path: &Path, password: Option<&str>, f: &mut dyn FnMut(&str, &mut dyn Read) -> Result<bool>) -> Result<()> {
    match format {
        ArchiveFormat::SevenZ => {
            use sevenz_rust2::EntryDecision;
            let pw = password.map(sevenz_rust2::Password::from).unwrap_or_else(sevenz_rust2::Password::empty);
            let mut r = sevenz_rust2::ArchiveReader::open(path, pw).map_err(seven_zip_error)?;
            let mut failed = None;
            // Captare's own: each file can be left out without decoding it.
            let one_per_block = !r.archive().is_solid;
            r.for_each_entries_with_decision(|entry, data| {
                if entry.is_directory() {
                    return Ok(EntryDecision::Continue);
                }
                let mut data = Noted { inner: data, read: false };
                Ok(match f(entry.name(), &mut data) {
                    Ok(true) if one_per_block && !data.read => EntryDecision::SkipBlock,
                    Ok(true) => EntryDecision::Continue,
                    Ok(false) => EntryDecision::Stop,
                    Err(e) => {
                        failed = Some(e);
                        EntryDecision::Stop
                    }
                })
            })
            .map_err(seven_zip_error)?;
            if let Some(e) = failed {
                return Err(e);
            }
        }
        ArchiveFormat::Zip => {
            let mut a = zip::ZipArchive::new(BufReader::new(File::open(path)?))?;
            for i in 0..a.len() {
                let mut file = match password {
                    Some(pw) => a.by_index_decrypt(i, pw.as_bytes()).map_err(zip_error)?,
                    None => a.by_index(i).map_err(zip_error)?,
                };
                if file.is_dir() {
                    continue;
                }
                let name = file.name().map_err(zip_error)?.to_string();
                if !f(&name, &mut file)? {
                    break;
                }
            }
        }
        _ => read_stream(format, Box::new(BufReader::new(File::open(path)?)), f)?,
    }
    Ok(())
}

/// Call `f` with each file of a tar archive read from `input` (which may be an age stream).
pub(crate) fn read_stream(format: ArchiveFormat, input: Box<dyn Read + '_>, f: &mut dyn FnMut(&str, &mut dyn Read) -> Result<bool>) -> Result<()> {
    let decoded: Box<dyn Read> = match format {
        ArchiveFormat::TarZst => Box::new(zstd::Decoder::new(input)?),
        ArchiveFormat::TarXz => Box::new(lzma_rust2::XzReader::new(input, true)),
        ArchiveFormat::TarLz => Box::new(lzma_rust2::LzipReader::new(input)),
        ArchiveFormat::TarGz => Box::new(flate2::read::MultiGzDecoder::new(input)),
        ArchiveFormat::TarBz2 => Box::new(bzip2::read::MultiBzDecoder::new(input)),
        ArchiveFormat::TarLz4 => Box::new(lz4_flex::frame::FrameDecoder::new(input)),
        ArchiveFormat::TarBr => Box::new(brotli::Decompressor::new(input, 64 * 1024)),
        ArchiveFormat::Tar => input,
        ArchiveFormat::SevenZ | ArchiveFormat::Zip => bail!("{} archives can't be read as a stream", format.extension()),
    };
    let mut a = tar::Archive::new(decoded);
    for entry in a.entries()? {
        let mut entry = entry?;
        if !entry.header().entry_type().is_file() {
            continue;
        }
        let name = entry.path()?.to_string_lossy().into_owned();
        // Elsewhere a backslash is part of the name.
        let name = if cfg!(windows) { name.replace('\\', "/") } else { name };
        if !f(&name, &mut entry)? {
            break;
        }
    }
    Ok(())
}

fn seven_zip_error(e: sevenz_rust2::Error) -> anyhow::Error {
    match e {
        sevenz_rust2::Error::PasswordRequired => anyhow!(super::NEEDS_PASSWORD),
        sevenz_rust2::Error::MaybeBadPassword(_) => anyhow!(super::WRONG_PASSWORD),
        e => anyhow!("7z: {e}"),
    }
}

fn zip_error(e: zip::result::ZipError) -> anyhow::Error {
    match e {
        zip::result::ZipError::UnsupportedArchive(m) if m.contains("assword") => anyhow!(super::NEEDS_PASSWORD),
        zip::result::ZipError::InvalidPassword => anyhow!(super::WRONG_PASSWORD),
        e => anyhow!("zip: {e}"),
    }
}

/// Read every file back and check it matches what was written, with nothing missing or extra.
pub(crate) fn verify(expected: &[Hashed], read: impl FnOnce(&mut dyn FnMut(&str, &mut dyn Read) -> Result<bool>) -> Result<()>) -> Result<()> {
    let mut want: HashMap<&str, &Hashed> = expected.iter().map(|h| (h.name.as_str(), h)).collect();
    if want.len() != expected.len() {
        bail!("two files have the same name in the archive");
    }
    read(&mut |name, data| {
        let Some(h) = want.remove(name) else { bail!("unexpected file {name} in the archive") };
        let (len, hash) = hash_all(data)?;
        if len != h.len || hash != h.hash {
            bail!("{name} doesn't match the original in the archive");
        }
        Ok(true)
    })?;
    if let Some(name) = want.keys().next() {
        bail!("{name} is missing from the archive");
    }
    Ok(())
}
