//! Files brought in from outside the app (drag & drop, file dialogs, clipboard, watch
//! folders, CLI) before they are uploaded as-is.
//!
//! Images carrying private metadata (GPS location, camera details, dates, names) are
//! either cleaned automatically, left alone, or the user is asked - per
//! `general.import_metadata`. Cleaning works on a private copy; the user's original file
//! is never modified. Images Captare made itself never carry metadata, so re-uploading
//! them never asks. An image that can't be checked or cleaned is asked about like one that
//! carries metadata, and never sent when the metadata is to be removed.

use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};

use captare_core::config::ImportMetadata;
use captare_core::fsutil;
use captare_image::metadata::{self, Report};
use gpui::{App, AppContext as _};

use crate::i18n::tr;
use crate::state::AppState;
use crate::trail::{self, Task};
use crate::ui::confirm::{self, Confirm};

/// Largest image read through; bigger ones are reported as unchecked.
const MAX_SCAN: u64 = 256 * 1024 * 1024;
/// Clean copies older than this are removed at startup.
const KEEP_SECS: u64 = 24 * 3600;

/// A file ready to upload: `path` is what gets sent (a clean copy, or the original),
/// `original` is the user's file (recorded in history).
#[derive(Debug, Clone)]
pub struct Prepared {
    pub path: PathBuf,
    pub original: PathBuf,
}

impl Prepared {
    fn same(p: PathBuf) -> Self {
        Prepared { path: p.clone(), original: p }
    }

    /// Delete the clean copy (if this is one) once it has been sent.
    pub fn cleanup(&self) {
        if self.path != self.original
            && let Some(dir) = self.path.parent()
            && dir.starts_with(clean_root())
            && let Err(e) = std::fs::remove_dir_all(dir)
        {
            log::debug!("{}clean copy {} not removed yet: {e}", trail::current(), self.path.display());
        }
    }
}

fn clean_root() -> PathBuf {
    captare_core::paths::cache_dir().join("clean")
}

/// The private metadata `p` carries, or that it couldn't be checked, if it is an image of
/// a format that may carry any.
pub fn scan(p: &Path) -> Option<Report> {
    let t = trail::current();
    let unread = |e: std::io::Error| log::debug!("{t}{} not checked for metadata: {e}", p.display());
    let meta = std::fs::metadata(p).map_err(unread).ok()?;
    if !meta.is_file() {
        return None;
    }
    // Sniff the header first: videos and archives are not read whole.
    let unchecked = Report { unchecked: true, ..Report::default() };
    let mut head = Vec::new();
    // A file that can't be read now may be readable when it is uploaded.
    if std::fs::File::open(p).and_then(|f| f.take(4096).read_to_end(&mut head)).map_err(unread).is_err() {
        return Some(unchecked);
    }
    if !metadata::can_strip(&head) {
        return None;
    }
    if meta.len() > MAX_SCAN {
        log::debug!("{t}{} not checked for metadata: {} bytes is over the limit", p.display(), meta.len());
        return Some(unchecked);
    }
    let Ok(bytes) = std::fs::read(p).map_err(unread) else { return Some(unchecked) };
    let found = Some(metadata::inspect(&bytes)).filter(Report::any);
    if let Some(r) = &found {
        log::debug!("{t}{} carries metadata: {}", p.display(), r.summary());
    }
    found
}

/// Write a metadata-free copy of `p` into a fresh private directory, same file name.
fn clean_copy(p: &Path) -> anyhow::Result<PathBuf> {
    if std::fs::metadata(p)?.len() > MAX_SCAN {
        anyhow::bail!("too large to be checked (over {} MB)", MAX_SCAN >> 20);
    }
    let bytes = std::fs::read(p)?;
    let clean = metadata::try_strip(&bytes).map_err(anyhow::Error::msg)?;
    let root = clean_root();
    fsutil::ensure_private_dir(&root)?;
    let dir = root.join(format!("{:016x}", rand::random::<u64>()));
    fsutil::ensure_private_dir(&dir)?;
    let name = fsutil::sanitize_file_name(&p.file_name().unwrap_or_default().to_string_lossy());
    let out = dir.join(if name.is_empty() { "image".to_string() } else { name });
    let mut f = fsutil::create_private_file(&out)?;
    f.write_all(&clean)?;
    f.sync_all()?;
    Ok(out)
}

/// Resolve scanned files to what gets sent: with `strip`, every flagged image is
/// replaced by a clean copy (a file that cannot be cleaned is reported in the second
/// list and never sent with its metadata); otherwise everything is sent as-is.
pub fn resolve(scanned: Vec<(PathBuf, Option<Report>)>, strip: bool) -> (Vec<Prepared>, Vec<String>) {
    if !strip {
        return (scanned.into_iter().map(|(p, _)| Prepared::same(p)).collect(), Vec::new());
    }
    let mut ok = Vec::new();
    let mut failed = Vec::new();
    for (p, r) in scanned {
        match r {
            // Never send a file the user asked to clean with its metadata intact.
            Some(_) => match clean_copy(&p) {
                Ok(c) => {
                    log::debug!("{}{} is sent as a copy without metadata", trail::current(), p.display());
                    ok.push(Prepared { path: c, original: p })
                }
                Err(e) => failed.push(format!("{}: {e:#}", p.display())),
            },
            None => ok.push(Prepared::same(p)),
        }
    }
    (ok, failed)
}

/// Remove clean copies left over from earlier sessions.
pub fn cleanup_old() {
    let Ok(rd) = std::fs::read_dir(clean_root()) else {
        return;
    };
    for e in rd.flatten() {
        let old = e.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_none_or(|age| age.as_secs() > KEEP_SECS);
        if old && e.file_type().is_ok_and(|t| t.is_dir() && !t.is_symlink()) {
            let _ = std::fs::remove_dir_all(e.path());
        }
    }
}

/// Check `paths` for metadata and resolve the user's choice, then call `then` with the
/// files to send. `then` is not called when the user dismisses the question.
pub fn prepare(paths: Vec<PathBuf>, cx: &mut App, then: impl FnOnce(Vec<Prepared>, &mut App) + 'static) {
    let mode = AppState::config(cx).general.import_metadata;
    if mode == ImportMetadata::Keep || paths.is_empty() {
        then(paths.into_iter().map(Prepared::same).collect(), cx);
        return;
    }
    let t = Task::current_or_new();
    t.spawn(cx, async move |cx| {
        let scanned: Vec<(PathBuf, Option<Report>)> = cx
            .background_spawn(t.follow(async move {
                paths
                    .into_iter()
                    .map(|p| {
                        let r = scan(&p);
                        (p, r)
                    })
                    .collect()
            }))
            .await;
        let flagged: Vec<(&PathBuf, Report)> = scanned.iter().filter_map(|(p, r)| r.map(|r| (p, r))).collect();
        let strip = if flagged.is_empty() {
            false
        } else if mode == ImportMetadata::Strip {
            true
        } else {
            let mut all = Report::default();
            for (_, r) in &flagged {
                all.gps |= r.gps;
                all.camera |= r.camera;
                all.date |= r.date;
                all.author |= r.author;
                all.other |= r.other;
                all.unchecked |= r.unchecked;
            }
            let one = flagged.len() == 1;
            let heading = if one { tr("Remove metadata from this image?").to_string() } else { trn!("Remove metadata from {n} image?", "Remove metadata from {n} images?", flagged.len()) };
            let message = match (one, all.only_unchecked()) {
                (true, true) => tr("It could not be checked, so a location or other private data could be uploaded with it. Your original files are not changed.").to_string(),
                (true, false) => trf!("It contains {metadata} that would be uploaded with it. Your original files are not changed.", metadata = summary(&all)),
                (false, true) => tr("They could not be checked, so a location or other private data could be uploaded with them. Your original files are not changed.").to_string(),
                (false, false) => trf!("They contain {metadata} that would be uploaded with them. Your original files are not changed.", metadata = summary(&all)),
            };
            let details = flagged
                .iter()
                .map(|(p, r)| {
                    let mut found = summary(r);
                    if r.unchecked && !r.only_unchecked() {
                        found = [found.as_str(), tr("could not be checked")].join(tr(", "));
                    }
                    format!("{} - {found}", p.file_name().unwrap_or_default().to_string_lossy())
                })
                .collect();
            let warning = if all.unchecked { vec![tr("If you choose Remove Metadata, a file that can't be cleaned is not uploaded.").to_string()] } else { Vec::new() };
            let answer = confirm::ask(
                Confirm {
                    title: tr("Image Metadata").into(),
                    heading,
                    warning,
                    message,
                    details,
                    changes: Vec::new(),
                    confirm: tr("Remove Metadata").into(),
                    cancel: tr("Keep").into(),
                    danger: false,
                    checkbox: Some(tr("Always do this for files from outside").into()),
                    type_to_confirm: None,
                },
                cx,
            )
            .await;
            if answer.dismissed {
                return log::info!("{t}nothing is uploaded: the question about metadata was closed");
            }
            if answer.checked {
                let mode = if answer.confirmed { ImportMetadata::Strip } else { ImportMetadata::Keep };
                cx.update(|cx| AppState::update_config(cx, |c| c.general.import_metadata = mode));
            }
            answer.confirmed
        };
        if !flagged.is_empty() {
            log::info!("{t}{} of {} files carry metadata or couldn't be checked: it is {} ({})", flagged.len(), scanned.len(), if strip { "removed" } else { "kept" }, if mode == ImportMetadata::Strip { "from the settings" } else { "as answered" });
        }
        let (prepared, failed) = cx.background_spawn(t.follow(async move { resolve(scanned, strip) })).await;
        cx.update(|cx| {
            if !failed.is_empty() {
                crate::pipeline::error(tr("Could not remove metadata"), &anyhow::anyhow!("{}\n{}", tr("Not uploaded:"), failed.join("\n")), cx);
            }
            if !prepared.is_empty() {
                then(prepared, cx);
            }
        });
    })
    .detach();
}

/// Translated [`Report::summary`]: "GPS location, camera details".
fn summary(r: &Report) -> String {
    let mut parts = Vec::new();
    if r.gps {
        parts.push(tr("GPS location"));
    }
    if r.camera {
        parts.push(tr("camera details"));
    }
    if r.date {
        parts.push(tr("date taken"));
    }
    if r.author {
        parts.push(tr("author names"));
    }
    // "Other" only matters when nothing more specific was found.
    if parts.is_empty() && r.other {
        parts.push(tr("other metadata"));
    }
    if parts.is_empty() && r.unchecked {
        parts.push(tr("could not be checked"));
    }
    // TRANSLATORS: separator between list items ("GPS location, camera details")
    parts.join(tr(", "))
}

/// A real JPEG that carries an EXIF block with a GPS position, for tests.
#[cfg(test)]
pub(crate) fn jpeg_with_gps() -> Vec<u8> {
    let img = image::RgbaImage::from_pixel(8, 8, image::Rgba([200, 10, 10, 255]));
    let jpeg = captare_image::encode::encode(&img, &captare_image::encode::EncodeOptions { format: captare_core::config::ImageFormat::Jpeg, ..Default::default() }).unwrap();
    // APP1 "Exif" with a TIFF (big endian) IFD0 holding only a GPS IFD pointer, and a
    // GPS IFD with GPSLatitude.
    let mut t: Vec<u8> = b"MM\0\x2a\0\0\0\x08".to_vec();
    let gps_off = 8 + 2 + 12 + 4;
    t.extend_from_slice(&1u16.to_be_bytes());
    t.extend_from_slice(&[0x88, 0x25, 0, 4, 0, 0, 0, 1]);
    t.extend_from_slice(&(gps_off as u32).to_be_bytes());
    t.extend_from_slice(&0u32.to_be_bytes());
    let lat_off = gps_off + 2 + 12 + 4;
    t.extend_from_slice(&1u16.to_be_bytes());
    t.extend_from_slice(&[0x00, 0x02, 0, 5, 0, 0, 0, 3]);
    t.extend_from_slice(&(lat_off as u32).to_be_bytes());
    t.extend_from_slice(&0u32.to_be_bytes());
    for v in [40u32, 1, 26, 1, 0, 1] {
        t.extend_from_slice(&v.to_be_bytes());
    }
    let mut exif = vec![0xFF, 0xE1];
    exif.extend_from_slice(&((2 + 6 + t.len()) as u16).to_be_bytes());
    exif.extend_from_slice(b"Exif\0\0");
    exif.extend_from_slice(&t);
    let mut with_gps = jpeg[..2].to_vec();
    with_gps.extend_from_slice(&exif);
    with_gps.extend_from_slice(&jpeg[2..]);
    with_gps
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEIC: &[u8] = include_bytes!("../../captare-image/testdata/gps.heic");
    const AVIF: &[u8] = include_bytes!("../../captare-image/testdata/gps.avif");

    #[test]
    fn removing_metadata_never_sends_the_location() {
        let dir = tempfile::tempdir().unwrap();
        let place: Vec<u8> = [47u32, 1, 37, 1, 3123, 100].iter().flat_map(|v| v.to_be_bytes()).collect();
        for (name, data) in [("a.heic", HEIC), ("b.avif", AVIF)] {
            let p = dir.path().join(name);
            std::fs::write(&p, data).unwrap();
            let found = scan(&p);
            assert!(found.is_some_and(|r| r.gps), "{name}: {found:?}");
            let (sent, failed) = resolve(vec![(p.clone(), found)], true);
            assert!(failed.is_empty(), "{failed:?}");
            let body = std::fs::read(&sent[0].path).unwrap();
            assert!(!body.windows(place.len()).any(|w| w == place), "{name}");
            assert_eq!(sent[0].path.file_name(), p.file_name());
            sent[0].cleanup();
            assert_eq!(std::fs::read(&p).unwrap(), data, "the original is never changed");
        }
    }

    #[test]
    fn what_cannot_be_checked_is_not_sent_as_clean() {
        let dir = tempfile::tempdir().unwrap();
        // Cut off, BigTIFF, and too large to be read (a sparse file).
        let cut = dir.path().join("cut.heic");
        std::fs::write(&cut, &HEIC[..HEIC.len() - 100]).unwrap();
        let big = dir.path().join("big.tif");
        std::fs::write(&big, b"II+\0\x08\0\0\0\x10\0\0\0\0\0\0\0").unwrap();
        let huge = dir.path().join("huge.jpg");
        std::fs::write(&huge, jpeg_with_gps()).unwrap();
        std::fs::File::options().write(true).open(&huge).unwrap().set_len(MAX_SCAN + 1).unwrap();
        for p in [&cut, &big, &huge] {
            let found = scan(p);
            assert!(found.is_some_and(|r| r.unchecked), "{}: {found:?}", p.display());
            let (sent, failed) = resolve(vec![(p.clone(), found)], true);
            assert!(sent.is_empty() && failed.len() == 1, "{}: {sent:?} {failed:?}", p.display());
            // Keeping metadata sends the file as it is.
            let (sent, failed) = resolve(vec![(p.clone(), found)], false);
            assert!(failed.is_empty() && sent[0].path == *p);
        }
        // Videos and other files are not looked at, whatever their size.
        let video = dir.path().join("v.mp4");
        std::fs::write(&video, b"\0\0\0\x18ftypmp42\0\0\0\0isommp42").unwrap();
        std::fs::File::options().write(true).open(&video).unwrap().set_len(MAX_SCAN + 1).unwrap();
        assert_eq!(scan(&video), None);
    }
}
