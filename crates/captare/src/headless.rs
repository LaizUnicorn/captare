//! GUI-free building blocks shared by the app's task pipeline ([`crate::pipeline`]) and
//! the command line ([`crate::cli`]): encoding and naming captures, preparing file
//! uploads, uploading/shortening with the configured destinations, and recording
//! history. Everything here is blocking; the app calls it on background threads.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use anyhow::Context as _;
use captare_core::config::{HistorySettings, ImageFormat, Secrets, UploadSettings};
use captare_core::history::{EntryKind, History, HistoryEntry};
use captare_core::naming::{self, NameContext};
use captare_core::{Config, TaskSettings, fsutil, paths};
use captare_upload::{DataKind, Registry, UploadContext, UploadData, UploadResult};
use image::RgbaImage;

/// Encoded image ready to save/upload.
pub struct Encoded {
    pub bytes: Arc<Vec<u8>>,
    pub format: ImageFormat,
}

/// Encode with the configured format (switching to the "large image" format above the
/// size threshold).
pub fn encode(img: &RgbaImage, config: &Config) -> anyhow::Result<Encoded> {
    let o = &config.output;
    let mut opts = captare_image::encode::EncodeOptions { format: o.format, jpeg_quality: o.jpeg_quality, png_compression: o.png_compression };
    let mut bytes = captare_image::encode::encode(img, &opts)?;
    if o.large_image_threshold_kib > 0 && bytes.len() as u64 > o.large_image_threshold_kib as u64 * 1024 && o.large_image_format != o.format {
        opts.format = o.large_image_format;
        bytes = captare_image::encode::encode(img, &opts)?;
    }
    Ok(Encoded { bytes: Arc::new(bytes), format: opts.format })
}

/// Encode in a given format with the configured quality settings.
pub fn encode_as(img: &RgbaImage, config: &Config, format: ImageFormat) -> anyhow::Result<Vec<u8>> {
    let o = &config.output;
    captare_image::encode::encode(img, &captare_image::encode::EncodeOptions { format, jpeg_quality: o.jpeg_quality, png_compression: o.png_compression })
}

/// Build the output path from the task's subfolder + filename templates.
pub fn output_path(task: &TaskSettings, ctx: &NameContext, ext: &str, base: &Path) -> anyhow::Result<PathBuf> {
    let sub = naming::expand(&task.subfolder_template, ctx);
    let name = naming::file_name(&task.filename_template, ctx);
    let rel = if sub.trim().is_empty() { format!("{name}.{ext}") } else { format!("{sub}/{name}.{ext}") };
    Ok(fsutil::safe_join(base, &rel)?)
}

/// The image format for a file extension.
pub fn format_for_ext(ext: &str) -> Option<ImageFormat> {
    Some(match ext.to_ascii_lowercase().as_str() {
        "png" => ImageFormat::Png,
        "jpg" | "jpeg" | "jpe" => ImageFormat::Jpeg,
        "webp" => ImageFormat::Webp,
        "bmp" => ImageFormat::Bmp,
        "tif" | "tiff" => ImageFormat::Tiff,
        "gif" => ImageFormat::Gif,
        _ => return None,
    })
}

pub fn thumbnail_path(id: i64) -> PathBuf {
    paths::thumbnails_dir().join(format!("{id}.png"))
}

/// Delete every cached history thumbnail (used by "Clear History").
pub fn remove_all_thumbnails() {
    let Ok(rd) = std::fs::read_dir(paths::thumbnails_dir()) else {
        return;
    };
    for e in rd.flatten() {
        let p = e.path();
        if p.extension().is_some_and(|x| x == "png") && e.file_type().is_ok_and(|t| t.is_file()) {
            let _ = std::fs::remove_file(p);
        }
    }
}

/// Add `entry` to the history (honouring "history off" and the entry limit) and write
/// its local thumbnail. Returns the entry id.
pub fn record_history(hist: &std::sync::Mutex<History>, settings: &HistorySettings, entry: &HistoryEntry, image: Option<&RgbaImage>) -> Option<i64> {
    if !settings.enabled {
        return None;
    }
    let id = {
        let h = hist.lock().ok()?;
        let id = h.add(entry).ok()?;
        let trimmed = h.trim(settings.max_entries).unwrap_or_default();
        for old in trimmed {
            let _ = std::fs::remove_file(thumbnail_path(old));
        }
        id
    };
    // Videos (recordings, uploaded videos) get a frame from their middle as thumbnail.
    let frame;
    let image = match image {
        Some(i) => Some(i),
        None if settings.keep_thumbnails => {
            frame = entry.file_path.as_deref().filter(|p| is_video(p)).and_then(video_frame);
            frame.as_ref()
        }
        None => None,
    };
    if let Some(img) = image.filter(|_| settings.keep_thumbnails) {
        let dir = paths::thumbnails_dir();
        if fsutil::ensure_private_dir(&dir).is_ok() {
            let t = captare_image::encode::thumbnail(img, 320, 200);
            if let Ok(png) = captare_image::encode::encode_png(&t) {
                let _ = fsutil::atomic_write(&dir.join(format!("{id}.png")), &png, 0o600);
            }
        }
    }
    Some(id)
}

/// Video files that get a frame as their history thumbnail.
pub fn is_video(p: &Path) -> bool {
    const EXT: &[&str] = &["mp4", "mkv", "webm", "mov", "avi", "m4v", "wmv", "flv", "ts", "mpg", "mpeg", "3gp"];
    p.extension().and_then(|e| e.to_str()).is_some_and(|e| EXT.iter().any(|x| x.eq_ignore_ascii_case(e))) && p.is_file()
}

/// One frame from the middle of a video (ffmpeg), or `None` without ffmpeg or a
/// readable video stream.
fn video_frame(p: &Path) -> Option<RgbaImage> {
    let opts = captare_tools::video::ThumbnailOptions { count: 1, columns: 1, width: 640, add_timestamps: false, padding: 0 };
    match captare_tools::video::extract_frames(p, &opts) {
        Ok(mut frames) => frames.pop().map(|(_, img)| img),
        Err(e) => {
            log::debug!("no thumbnail for {}: {e:#}", p.display());
            None
        }
    }
}

/// The task's destination for a kind of data.
pub fn destination(task: &TaskSettings, kind: DataKind) -> String {
    match kind {
        DataKind::Image => task.image_destination.clone(),
        DataKind::Text => task.text_destination.clone(),
        DataKind::File => task.file_destination.clone(),
        DataKind::Url => task.url_shortener.clone(),
    }
}

/// Everything needed to send one file.
pub struct FileUpload {
    pub kind: DataKind,
    pub entry: HistoryEntry,
    pub data: UploadData,
}

/// The most files one upload batch takes from folders (a dropped home folder must not
/// start ten thousand uploads).
pub const FOLDER_UPLOAD_LIMIT: usize = 1000;

/// Files to upload from `paths`, with folders replaced by the files in them (all levels;
/// links are not followed). Sorted per folder, so a batch cut at `limit` is predictable.
/// Returns the files and how many there were in all (counting stops at 100 000).
pub fn expand_folders(paths: &[std::path::PathBuf], limit: usize) -> (Vec<std::path::PathBuf>, usize) {
    const COUNT_CAP: usize = 100_000;
    let mut out = Vec::new();
    let mut total = 0usize;
    // Depth first, in name order: a stack popped from the end gets reversed listings.
    let mut stack: Vec<std::path::PathBuf> = paths.iter().rev().cloned().collect();
    while let Some(p) = stack.pop() {
        if total >= COUNT_CAP {
            break;
        }
        let Ok(meta) = std::fs::symlink_metadata(&p) else {
            // Kept, so the upload reports it as missing.
            total += 1;
            if out.len() < limit {
                out.push(p);
            }
            continue;
        };
        if meta.is_dir() {
            if let Ok(rd) = std::fs::read_dir(&p) {
                let mut children: Vec<_> = rd.filter_map(|e| e.ok()).map(|e| e.path()).collect();
                children.sort();
                stack.extend(children.into_iter().rev());
            }
        } else if meta.is_file() || meta.file_type().is_symlink() && paths.contains(&p) {
            total += 1;
            if out.len() < limit {
                out.push(p);
            }
        }
    }
    (out, total)
}

/// Classify a file for upload: images go to the image host, small text files to the
/// text host, everything else to the file host. `path` is what is sent (maybe a
/// metadata-free copy), `original` the user's file (named in history).
pub fn plan_file(path: &Path, original: &Path) -> anyhow::Result<FileUpload> {
    let meta = match std::fs::metadata(path) {
        Ok(m) if m.is_file() => m,
        _ => anyhow::bail!("{} is not a regular file", original.display()),
    };
    let mime = captare_upload::mime_for_path(path).to_string();
    let kind = if mime.starts_with("image/") {
        DataKind::Image
    } else if mime.starts_with("text/") {
        DataKind::Text
    } else {
        DataKind::File
    };
    let name = original.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let entry_kind = if kind == DataKind::Image {
        EntryKind::Image
    } else if mime.starts_with("video/") {
        EntryKind::Video
    } else {
        EntryKind::File
    };
    let mut entry = HistoryEntry::new(entry_kind, name.clone());
    entry.file_path = Some(original.to_path_buf());
    entry.size = Some(meta.len());
    // Text files go to the text host only when they are small.
    let kind = if kind == DataKind::Text && meta.len() > 512 * 1024 { DataKind::File } else { kind };
    Ok(FileUpload { kind, entry, data: UploadData::File { path: path.to_path_buf(), name, mime } })
}

/// A history entry for uploaded text.
pub fn text_upload(text: String) -> (HistoryEntry, UploadData) {
    let mut entry = HistoryEntry::new(EntryKind::Text, "Text");
    entry.size = Some(text.len() as u64);
    let data = UploadData::Text { text, name: format!("{}.txt", naming::expand("%y%mo%d_%h%mi%s", &NameContext::default())) };
    (entry, data)
}

/// Text uploaded as a `.txt` file to the file destination (`upload.clipboard_text_as_file`).
pub fn text_file_upload(text: String) -> (HistoryEntry, UploadData) {
    let name = format!("{}.txt", naming::expand("%y%mo%d_%h%mi%s", &NameContext::default()));
    let mut entry = HistoryEntry::new(EntryKind::File, name.clone());
    entry.size = Some(text.len() as u64);
    let data = UploadData::Bytes { data: std::sync::Arc::new(text.into_bytes()), name, mime: "text/plain".into() };
    (entry, data)
}

/// Copy an upload's links into its history entry.
pub fn fill_urls(entry: &mut HistoryEntry, r: &UploadResult) {
    entry.url = r.url.clone();
    entry.thumbnail_url = r.thumbnail_url.clone();
    entry.deletion_url = r.deletion_url.clone();
    entry.short_url = r.short_url.clone();
    entry.host = Some(r.host.clone());
}

/// The user's uploaders, options and secrets, as needed to upload outside the app.
pub struct Uploads<'a> {
    pub registry: &'a Registry,
    pub config: &'a Config,
    pub secrets: &'a Secrets,
    pub settings: &'a UploadSettings,
    pub progress: &'a (dyn Fn(u64, u64) + Sync),
    pub cancel: &'a AtomicBool,
}

impl Uploads<'_> {
    pub fn upload(&self, dest: &str, data: &UploadData) -> anyhow::Result<UploadResult> {
        let options = self.config.uploader_options(dest);
        let ctx = UploadContext { options: &options, secrets: self.secrets, settings: self.settings, progress: self.progress, cancel: self.cancel, interact: None };
        captare_upload::upload(self.registry, dest, &ctx, data)
    }

    pub fn shorten(&self, dest: &str, url: &str) -> anyhow::Result<String> {
        let options = self.config.uploader_options(dest);
        let noop = |_: u64, _: u64| {};
        let ctx = UploadContext { options: &options, secrets: self.secrets, settings: self.settings, progress: &noop, cancel: self.cancel, interact: None };
        captare_upload::shorten(self.registry, dest, &ctx, url)
    }
}

/// Persist secrets an uploader refreshed (OAuth tokens) into `secrets.toml`, re-reading
/// it first so values changed meanwhile by the app are kept.
pub fn store_updated_secrets(updated: &[(String, String)]) -> anyhow::Result<()> {
    if updated.is_empty() {
        return Ok(());
    }
    let mut s = Secrets::load();
    for (k, v) in updated {
        s.set(k.clone(), v.clone());
    }
    s.save().context("saving refreshed credentials")
}

/// Write an image file the user asked for (`-o FILE`): atomically, replacing an existing
/// file (never writing through a symlink planted at that path).
pub fn write_output(path: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        anyhow::ensure!(parent.is_dir(), "folder {} does not exist", parent.display());
    }
    fsutil::atomic_write(path, bytes, 0o644).with_context(|| format!("writing {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plans_files_by_type() {
        let dir = tempfile::tempdir().unwrap();
        let png = dir.path().join("a.png");
        std::fs::write(&png, b"x").unwrap();
        let txt = dir.path().join("n.txt");
        std::fs::write(&txt, b"hello").unwrap();
        let big = dir.path().join("big.txt");
        std::fs::write(&big, vec![b'a'; 600 * 1024]).unwrap();
        assert_eq!(plan_file(&png, &png).unwrap().kind, DataKind::Image);
        assert_eq!(plan_file(&txt, &txt).unwrap().kind, DataKind::Text);
        assert_eq!(plan_file(&big, &big).unwrap().kind, DataKind::File);
        let p = plan_file(&png, Path::new("/home/u/orig.png")).unwrap();
        assert_eq!(p.entry.file_name, "orig.png");
        assert_eq!(p.entry.kind, EntryKind::Image);
        assert!(plan_file(dir.path(), dir.path()).is_err());
    }

    #[test]
    fn records_history_with_limit() {
        let h = std::sync::Mutex::new(History::open_in_memory().unwrap());
        let mut s = HistorySettings { max_entries: 2, ..HistorySettings::default() };
        for i in 0..3 {
            assert!(record_history(&h, &s, &HistoryEntry::new(EntryKind::File, format!("f{i}")), None).is_some());
        }
        assert_eq!(h.lock().unwrap().count().unwrap(), 2);
        s.enabled = false;
        assert!(record_history(&h, &s, &HistoryEntry::new(EntryKind::File, "x"), None).is_none());
    }

    #[test]
    fn output_path_uses_templates() {
        let mut task = TaskSettings { subfolder_template: "%y".into(), ..TaskSettings::default() };
        let ctx = NameContext { process_name: Some("org.kde.dolphin".into()), ..NameContext::default() };
        let p = output_path(&task, &ctx, "png", Path::new("/base")).unwrap();
        assert!(p.starts_with("/base/"), "{p:?}");
        let name = p.file_name().unwrap().to_string_lossy().into_owned();
        assert!(name.ends_with(".png") && !name.contains('%'), "{name}");
        task.subfolder_template.clear();
        task.filename_template = "../../etc/x".into();
        let p = output_path(&task, &ctx, "png", Path::new("/base")).unwrap();
        assert!(p.starts_with("/base"), "{p:?}");
    }

    #[test]
    fn formats_from_extensions() {
        for f in [ImageFormat::Png, ImageFormat::Jpeg, ImageFormat::Webp, ImageFormat::Bmp, ImageFormat::Tiff, ImageFormat::Gif] {
            assert_eq!(format_for_ext(f.extension()), Some(f));
        }
        assert_eq!(format_for_ext("JPEG"), Some(ImageFormat::Jpeg));
        assert_eq!(format_for_ext("exe"), None);
    }
}
