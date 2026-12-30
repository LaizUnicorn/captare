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

use crate::trail;

/// Encoded image ready to save/upload.
pub struct Encoded {
    pub bytes: Arc<Vec<u8>>,
    pub format: ImageFormat,
}

/// Encode with the configured format (switching to the "large image" format above the
/// size threshold). An image too long for the format, such as a scrolling capture as WebP,
/// becomes a PNG.
pub fn encode(img: &RgbaImage, config: &Config) -> anyhow::Result<Encoded> {
    let o = &config.output;
    let mut opts = captare_image::encode::EncodeOptions { format: o.format, jpeg_quality: o.jpeg_quality, png_compression: o.png_compression };
    let fits = |f: ImageFormat| img.width().max(img.height()) <= captare_image::encode::max_side(f);
    if !fits(opts.format) {
        log::warn!("{}{}×{} is too large for {}: using png", trail::current(), img.width(), img.height(), o.format.extension());
        opts.format = ImageFormat::Png;
    }
    let t = std::time::Instant::now();
    let mut bytes = captare_image::encode::encode(img, &opts)?;
    if o.large_image_threshold_kib > 0 && bytes.len() as u64 > o.large_image_threshold_kib as u64 * 1024 && o.large_image_format != opts.format && fits(o.large_image_format) {
        log::debug!("{}{} bytes as {} is over the limit of {} KiB: using {}", trail::current(), bytes.len(), opts.format.extension(), o.large_image_threshold_kib, o.large_image_format.extension());
        opts.format = o.large_image_format;
        bytes = captare_image::encode::encode(img, &opts)?;
    }
    log::debug!("{}{}×{} encoded as {}, {} bytes ({} ms)", trail::current(), img.width(), img.height(), opts.format.extension(), bytes.len(), trail::ms(t));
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

/// Save an encoded image in `dir` under the task's names or, when that fails (a drive that
/// is missing, full or read-only), in the first of `spare` that works, so the capture isn't
/// lost. The last of those is Captare's own folder. Returns the file and what went wrong in
/// `dir`.
pub fn save_image(task: &TaskSettings, ctx: &NameContext, ext: &str, bytes: &[u8], dir: &Path, spare: &[PathBuf]) -> (Option<PathBuf>, Option<anyhow::Error>) {
    save_image_tries(task, ctx, ext, bytes, dir, spare, SAVE_RETRIES)
}

/// How long to wait before each new try of a save that failed: a drive waking up, a
/// network folder reconnecting or a file briefly locked by a virus scanner gets a moment.
pub const SAVE_RETRIES: &[std::time::Duration] = &[std::time::Duration::from_millis(250), std::time::Duration::from_millis(1000)];

/// [`save_image`], trying again after each of `retries` before giving up on `dir`.
pub fn save_image_tries(
    task: &TaskSettings,
    ctx: &NameContext,
    ext: &str,
    bytes: &[u8],
    dir: &Path,
    spare: &[PathBuf],
    retries: &[std::time::Duration],
) -> (Option<PathBuf>, Option<anyhow::Error>) {
    let save = |task: &TaskSettings, dir: &Path| -> anyhow::Result<PathBuf> {
        let mut tries = retries.iter();
        loop {
            // A name the templates can't make is the same next time: no point waiting.
            let path = output_path(task, ctx, ext, dir)?;
            match fsutil::write_unique(&path, bytes) {
                Ok(p) => return Ok(p),
                Err(e) => match tries.next() {
                    Some(wait) => {
                        log::warn!("{}saving {} failed, trying again: {e}", trail::current(), path.display());
                        std::thread::sleep(*wait);
                    }
                    None => return Err(e.into()),
                },
            }
        }
    };
    let error = match save(task, dir) {
        Ok(p) => return (Some(p), None),
        Err(e) => e,
    };
    let (flat, spares) = (TaskSettings { subfolder_template: String::new(), ..task.clone() }, spare.len());
    for (i, spare) in spare.iter().enumerate() {
        // The user's second folder is laid out like the first; Captare's own is private.
        let own = i + 1 == spares;
        let copy = if own { fsutil::ensure_private_dir(spare).map_err(anyhow::Error::from).and_then(|_| save(&flat, spare)) } else { save(task, spare) };
        match copy {
            Ok(p) => return (Some(p), Some(error)),
            Err(e) => log::error!("{}no copy in {} either: {e:#}", trail::current(), spare.display()),
        }
    }
    (None, Some(error))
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

/// Where the thumbnail of an entry is: a small JPEG, or a PNG (transparent, or made by an
/// older version).
pub fn thumbnail_path(id: i64) -> PathBuf {
    let dir = paths::thumbnails_dir();
    Some(dir.join(format!("{id}.jpg"))).filter(|p| p.exists()).unwrap_or_else(|| dir.join(format!("{id}.png")))
}

pub fn remove_thumbnail(id: i64) {
    let dir = paths::thumbnails_dir();
    for ext in ["jpg", "png"] {
        let _ = std::fs::remove_file(dir.join(format!("{id}.{ext}")));
    }
}

/// Delete every cached history thumbnail (used by "Clear History").
pub fn remove_all_thumbnails() {
    let Ok(rd) = std::fs::read_dir(paths::thumbnails_dir()) else {
        return;
    };
    for e in rd.flatten() {
        let p = e.path();
        if p.extension().is_some_and(|x| x == "png" || x == "jpg") && e.file_type().is_ok_and(|t| t.is_file()) {
            let _ = std::fs::remove_file(p);
        }
    }
}

/// Add `entry` to the history (honouring "history off" and the entry limit) and write
/// its local thumbnail. Returns the entry id.
pub fn record_history(hist: &std::sync::Mutex<History>, settings: &HistorySettings, entry: &HistoryEntry, image: Option<&RgbaImage>) -> Option<i64> {
    let t = trail::current();
    if !settings.enabled {
        log::debug!("{t}not added to the history: it is turned off");
        return None;
    }
    let missing = |e: &dyn std::fmt::Display| log::log!(trail::level(log::Level::Error), "{t}{} is not in the history: {e:#}", entry.file_name);
    let id = {
        let h = hist.lock().map_err(|e| missing(&e)).ok()?;
        let id = h.add(entry).map_err(|e| missing(&e)).ok()?;
        log::debug!("{t}history entry {id} added");
        let trimmed = h.trim(settings.max_entries).unwrap_or_else(|e| {
            log::log!(trail::level(log::Level::Warn), "{t}old history entries not removed: {e:#}");
            Default::default()
        });
        if !trimmed.is_empty() {
            log::debug!("{t}{} old history entries removed (limit {})", trimmed.len(), settings.max_entries);
        }
        for old in trimmed {
            remove_thumbnail(old);
        }
        id
    };
    // Videos (recordings, uploaded videos) get a frame from their middle as thumbnail,
    // animations and other image files their first.
    let frame;
    let image = match image {
        Some(i) => Some(i),
        None if settings.keep_thumbnails => {
            frame = entry.file_path.as_deref().and_then(|p| if is_video(p) { video_frame(p) } else if entry.kind == EntryKind::Image { image_frame(p) } else { None });
            frame.as_ref()
        }
        None => None,
    };
    if let Some(img) = image.filter(|_| settings.keep_thumbnails)
        && let Err(e) = write_thumbnail(id, img)
    {
        log::log!(trail::level(log::Level::Warn), "{t}history entry {id} has no thumbnail: {e:#}");
    }
    Some(id)
}

/// Save `img`, made small, as the thumbnail of history entry `id`.
fn write_thumbnail(id: i64, img: &RgbaImage) -> anyhow::Result<PathBuf> {
    let dir = paths::thumbnails_dir();
    fsutil::ensure_private_dir(&dir)?;
    let small = captare_image::encode::thumbnail(img, 320, 200);
    // A JPEG is a third of the size of a PNG, but has no transparency.
    let (ext, data) = if small.pixels().all(|p| p[3] == 255) {
        ("jpg", captare_image::encode::encode(&small, &captare_image::encode::EncodeOptions { format: ImageFormat::Jpeg, jpeg_quality: 85, ..Default::default() })?)
    } else {
        ("png", captare_image::encode::encode_png(&small)?)
    };
    let path = dir.join(format!("{id}.{ext}"));
    fsutil::atomic_write(&path, &data, 0o600)?;
    Ok(path)
}

/// The picture an entry shows in the history: its thumbnail, else for an image the file
/// itself when it is small enough to decode for a card. An image or video without one (found
/// in a capture folder, or saved with thumbnails off) gets its thumbnail made now, when
/// thumbnails are kept: once, from its first frame or a video's middle.
pub fn entry_picture(id: i64, kind: EntryKind, file: Option<&Path>, keep_thumbnails: bool) -> Option<PathBuf> {
    let thumb = thumbnail_path(id);
    if thumb.exists() {
        return Some(thumb);
    }
    let file = file.filter(|p| matches!(kind, EntryKind::Image | EntryKind::Video) && p.is_file())?;
    let make = keep_thumbnails && id > 0;
    // Drawing the file itself each time costs more than one small picture made once, unless
    // the file is small too.
    if kind == EntryKind::Image && std::fs::metadata(file).is_ok_and(|m| m.len() < if make { 128 * 1024 } else { 8 * 1024 * 1024 }) {
        return Some(file.to_path_buf());
    }
    // Files no picture can be made of: not tried again at every look.
    static UNREADABLE: std::sync::Mutex<std::collections::BTreeSet<i64>> = std::sync::Mutex::new(std::collections::BTreeSet::new());
    let unreadable = || UNREADABLE.lock().unwrap_or_else(|e| e.into_inner());
    if !make || unreadable().contains(&id) {
        return Some(file.to_path_buf()).filter(|p| kind == EntryKind::Image && small_file(p));
    }
    let made = if kind == EntryKind::Video { video_frame(file) } else { image_frame(file) }.and_then(|img| {
        write_thumbnail(id, &img).inspect_err(|e| log::warn!("{}history entry {id} has no thumbnail: {e:#}", trail::current())).ok()
    });
    if made.is_some() {
        log::debug!("{}thumbnail made for history entry {id} ({})", trail::current(), file.display());
    } else {
        unreadable().insert(id);
    }
    // A format only the window can read, perhaps.
    made.or_else(|| Some(file.to_path_buf()).filter(|p| kind == EntryKind::Image && small_file(p)))
}

/// Image files small enough to decode for a card as they are.
pub fn small_file(p: &Path) -> bool {
    std::fs::metadata(p).map(|m| m.is_file() && m.len() < 8 * 1024 * 1024).unwrap_or(false)
}

/// The picture of an image file, an animation's first frame (only that one is read).
pub fn image_frame(p: &Path) -> Option<RgbaImage> {
    let read = || -> anyhow::Result<RgbaImage> { Ok(image::ImageReader::open(p)?.with_guessed_format()?.decode()?.to_rgba8()) };
    read().inspect_err(|e| log::debug!("{}no thumbnail for {}: {e:#}", trail::current(), p.display())).ok()
}

/// Video files that get a frame as their history thumbnail.
pub fn is_video(p: &Path) -> bool {
    const EXT: &[&str] = &["mp4", "mkv", "webm", "mov", "avi", "m4v", "wmv", "flv", "ts", "mpg", "mpeg", "3gp"];
    p.extension().and_then(|e| e.to_str()).is_some_and(|e| EXT.iter().any(|x| x.eq_ignore_ascii_case(e))) && p.is_file()
}

/// One frame from the middle of a video (Captare's media helper), or `None` without the
/// helper or a readable video stream.
pub fn video_frame(p: &Path) -> Option<RgbaImage> {
    if !captare_tools::video::media_available() {
        log::debug!("{}no thumbnail for {}: Captare's media helper is missing", trail::current(), p.display());
        return None;
    }
    let opts = captare_tools::video::ThumbnailOptions { count: 1, width: 640, random: false };
    match captare_tools::video::extract_frames(p, &opts) {
        Ok(mut frames) => frames.pop().map(|(_, img)| img),
        Err(e) => {
            log::debug!("{}no thumbnail for {}: {e:#}", trail::current(), p.display());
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

/// Where the file `name` goes: the destination set for its type, else the one for `kind`. None
/// while the uploader for `kind` is turned off.
pub fn destination_of(task: &TaskSettings, kind: DataKind, name: &str) -> String {
    let main = destination(task, kind);
    if main.is_empty() || kind == DataKind::Url {
        return main;
    }
    task.route(name).map_or(main, str::to_string)
}

/// The fallback list for `kind`.
pub fn fallbacks(task: &TaskSettings, kind: DataKind) -> &[String] {
    match kind {
        DataKind::Image => &task.fallbacks.image,
        DataKind::Text => &task.fallbacks.text,
        DataKind::File => &task.fallbacks.file,
        DataKind::Url => &task.fallbacks.url,
    }
}

/// Use `dest`, picked for this one upload, for `kind`. A destination other than the
/// configured one is used alone: the fallbacks belong to the configured one, and the file
/// must not end up somewhere the user didn't choose.
pub fn pick_destination(task: &mut TaskSettings, kind: DataKind, dest: String) {
    // Chosen for this file, whatever its type.
    task.by_type.clear();
    if dest == destination(task, kind) {
        return;
    }
    let (d, fallbacks) = match kind {
        DataKind::Image => (&mut task.image_destination, &mut task.fallbacks.image),
        DataKind::Text => (&mut task.text_destination, &mut task.fallbacks.text),
        DataKind::File => (&mut task.file_destination, &mut task.fallbacks.file),
        DataKind::Url => (&mut task.url_shortener, &mut task.fallbacks.url),
    };
    *d = dest;
    fallbacks.clear();
}

/// The user typed the file's name for this upload (the Before Upload window, `--name`):
/// it keeps that name, whatever "Random File Names" says. Only this upload's copy of the
/// workflow changes; `global` fills in the workflow's other upload settings when it has
/// none of its own.
pub fn keep_typed_name(task: &mut TaskSettings, global: &UploadSettings) {
    let mut o = task.upload.clone().unwrap_or_else(|| captare_core::task::UploadOverride::from(global));
    if o.random_file_name {
        log::debug!("{}the typed file name is kept: no random name for this upload", trail::current());
    }
    o.random_file_name = false;
    task.upload = Some(o);
}

/// `dest` with its options, then each fallback for `kind` that exists, is set up and
/// is not already in the list. Empty when the uploader is turned off (`dest` is empty):
/// its fallbacks are not used either.
pub fn upload_chain(registry: &Registry, config: &Config, secrets: &Secrets, task: &TaskSettings, kind: DataKind, dest: &str) -> Vec<(String, toml::Table)> {
    if dest.is_empty() {
        log::info!("{}no {kind:?} uploader is turned on", trail::current());
        return Vec::new();
    }
    let mut chain = vec![(dest.to_string(), config.uploader_options(dest))];
    if dest != destination(task, kind) {
        // One set for the file's type: the fallbacks belong to the other.
        return chain;
    }
    for f in fallbacks(task, kind) {
        if chain.iter().any(|(d, _)| d == f) {
            continue;
        }
        let opts = config.uploader_options(f);
        match registry.get(f) {
            Some(u) if u.is_configured(&opts, secrets) => chain.push((f.clone(), opts)),
            Some(_) => log::debug!("{}fallback {f} left out: it isn't set up", trail::current()),
            None => log::debug!("{}fallback {f} left out: there is no such destination", trail::current()),
        }
    }
    log::debug!("{}{kind:?} destinations in order: {}", trail::current(), chain.iter().map(|(d, _)| d.as_str()).collect::<Vec<_>>().join(", "));
    chain
}

/// What is uploaded, for the log (never its content).
pub fn describe(data: &UploadData) -> String {
    match data {
        UploadData::File { path, name, mime } => match std::fs::metadata(path) {
            Ok(m) => format!("{name} ({mime}, {} bytes)", m.len()),
            Err(e) => format!("{name} ({mime}, unreadable: {e})"),
        },
        UploadData::Bytes { data, name, mime } => format!("{name} ({mime}, {} bytes)", data.len()),
        UploadData::Text { text, .. } => format!("text ({} bytes)", text.len()),
        UploadData::Url(_) => "a link".into(),
    }
}

/// Run the upload of `what` to `dest` and log how it went. The caller reports the error.
pub fn logged(dest: &str, what: &str, f: impl FnOnce() -> anyhow::Result<UploadResult>) -> anyhow::Result<UploadResult> {
    let (t, at) = (trail::current(), std::time::Instant::now());
    log::info!("{t}uploading {what} to {dest}");
    let r = f();
    match &r {
        Ok(r) => log::info!(
            "{t}uploaded to {} in {} ms ({}{})",
            r.host,
            trail::ms(at),
            if r.url.is_some() { "with a link" } else { "without a link" },
            if r.deletion_url.is_some() { " and a deletion link" } else { "" }
        ),
        Err(e) => log::debug!("{t}{dest} failed after {} ms: {e:#}", trail::ms(at)),
    }
    r
}

/// [`logged`] for shortening.
pub fn logged_shorten<T>(dest: &str, f: impl FnOnce() -> anyhow::Result<T>) -> anyhow::Result<T> {
    let (t, at) = (trail::current(), std::time::Instant::now());
    let r = f();
    match &r {
        Ok(_) => log::info!("{t}link shortened with {dest} in {} ms", trail::ms(at)),
        Err(e) => log::debug!("{t}shortening with {dest} failed after {} ms: {e:#}", trail::ms(at)),
    }
    r
}

/// How long to wait before new try number `attempt` (from 1) of an upload: longer each
/// time, so a Wi-Fi dropout or a server that restarts has time to be over.
fn upload_pause(attempt: u32) -> std::time::Duration {
    std::time::Duration::from_secs(match attempt {
        0 | 1 => 2,
        2 => 10,
        _ => 30,
    })
}

/// The names taken where uploads of `names` to `dest` would go. `None` when the destination
/// doesn't store files by name or can't be asked now (the log says why).
pub fn names_there(registry: &Registry, dest: &str, ctx: &UploadContext, names: &[String]) -> Option<captare_upload::browse::There> {
    captare_upload::browse::names_there(registry, dest, ctx, names)
        .inspect_err(|e| log::info!("{}cannot tell which names are taken on {dest} (the folder may not be there yet): {e:#}", trail::current()))
        .ok()
        .flatten()
}

/// [`upload_with_retries`] where nobody can be asked: a file whose name is taken there is
/// stored under one with a number, and the result says so.
pub fn upload_beside(registry: &Registry, dest: &str, ctx: &UploadContext, data: &UploadData) -> anyhow::Result<UploadResult> {
    if ctx.settings.random_file_name || matches!(data, UploadData::Url(_)) {
        return upload_with_retries(registry, dest, ctx, data);
    }
    let name = data.name().to_string();
    let free = names_there(registry, dest, ctx, std::slice::from_ref(&name)).map(|mut t| t.free(&name)).filter(|n| *n != name);
    let Some(free) = free else { return upload_with_retries(registry, dest, ctx, data) };
    log::info!("{}{name} is there already: uploading as {free}", trail::current());
    let mut r = upload_with_retries(registry, dest, ctx, &data.renamed(free.clone()))?;
    r.warning.get_or_insert_with(|| trf!("A file named {name} was there already, so this one is named {new}", name, new = free));
    Ok(r)
}

/// Upload `data` to `dest`, again as often as "Retry Failed Uploads" says.
pub fn upload_with_retries(registry: &Registry, dest: &str, ctx: &UploadContext, data: &UploadData) -> anyhow::Result<UploadResult> {
    let what = describe(data);
    // One random name for all tries: a file that was stored although its answer got lost is
    // replaced, not stored twice.
    let named = ctx.settings.random_file_name.then(|| data.with_random_name());
    let data = named.as_ref().unwrap_or(data);
    let settings = UploadSettings { random_file_name: false, ..ctx.settings.clone() };
    let ctx = UploadContext { settings: &settings, ..*ctx };
    let stopped = || ctx.cancel.load(std::sync::atomic::Ordering::SeqCst);
    let retries = settings.retries.min(5);
    let mut attempt = 0;
    // Stopped before it began ("Stop All Uploads" while it waited for a thread).
    if stopped() {
        return Err(captare_upload::Cancelled("upload cancelled").into());
    }
    loop {
        match logged(dest, &what, || captare_upload::upload(registry, dest, &ctx, data)) {
            Ok(r) => return Ok(r),
            // Cancel in a custom uploader's question.
            Err(e) if captare_upload::is_cancelled(&e) => return Err(e),
            // Another try would end the same way, or store a second copy (the server took
            // the file but its answer was unusable). Only network failures, 5xx, 408 and
            // 429 are tried again.
            Err(e) if captare_upload::is_refused(&e) => return Err(e),
            Err(e) if attempt < retries && !stopped() && captare_upload::is_retryable(&e) => {
                attempt += 1;
                // The failed try's progress goes first (on the command line, before the
                // warning is printed after its percentage).
                (ctx.progress)(0, 0);
                log::warn!("{}upload to {dest} failed, trying again ({attempt}/{retries}): {e:#}", trail::current());
                // A short, growing pause; "Stop all uploads" still ends it at once.
                for _ in 0..upload_pause(attempt).as_millis() / 100 {
                    if stopped() {
                        log::info!("{}uploads were stopped while waiting to try {dest} again", trail::current());
                        return Err(captare_upload::Cancelled("upload cancelled").into());
                    }
                    std::thread::sleep(std::time::Duration::from_millis(100));
                }
            }
            Err(e) if attempt > 0 => return Err(e.context(trf!("failed {n} times", n = attempt + 1))),
            Err(e) => return Err(e),
        }
    }
}

/// Upload through `chain` in order until one destination succeeds; `one` uploads to a
/// single destination (with its own retries). `stopped` ends the chain ("Stop all
/// uploads"), as does the user cancelling a custom uploader's question. The error is the
/// main destination's, naming the fallbacks that failed.
pub fn upload_through(
    chain: &[(String, toml::Table)],
    stopped: &dyn Fn() -> bool,
    one: &mut dyn FnMut(&str, &toml::Table) -> anyhow::Result<UploadResult>,
) -> anyhow::Result<UploadResult> {
    if chain.is_empty() {
        return Err(captare_upload::NoUploader.into());
    }
    let mut first: Option<anyhow::Error> = None;
    let mut failed = Vec::new();
    for (i, (dest, opts)) in chain.iter().enumerate() {
        if i > 0 {
            if stopped() {
                log::debug!("{}uploads were stopped: no fallback is tried", trail::current());
                break;
            }
            log::warn!("{}trying fallback destination {dest}", trail::current());
        }
        match one(dest, opts) {
            Ok(r) => {
                if i > 0 {
                    log::info!("{}uploaded to fallback destination {dest}", trail::current());
                }
                return Ok(r);
            }
            Err(e) if captare_upload::is_cancelled(&e) => return Err(e),
            // The server took the file but its answer was unusable: a fallback would store
            // a second copy. The error shows the server's answer.
            Err(e) if captare_upload::stops_fallbacks(&e) => {
                log::warn!("{}{dest} took the upload but its answer is unusable: no other destination is tried", trail::current());
                if let Some(f) = &first {
                    log::warn!("{}the main destination had failed: {f:#}", trail::current());
                }
                return Err(e);
            }
            Err(e) => {
                if i > 0 {
                    log::warn!("{}fallback {dest} failed: {e:#}", trail::current());
                    failed.push(dest.clone());
                }
                first.get_or_insert(e);
            }
        }
    }
    let e = first.unwrap_or_else(|| anyhow::anyhow!("nothing to upload to"));
    if failed.is_empty() {
        Err(e)
    } else {
        Err(anyhow::anyhow!(trf!("{error} (the fallback destinations failed too: {names})", error = format!("{e:#}"), names = failed.join(", "))))
    }
}

/// [`upload_through`] for shortening: the short link of the first shortener that works.
pub fn shorten_through(
    chain: &[(String, toml::Table)],
    stopped: &dyn Fn() -> bool,
    one: &mut dyn FnMut(&str, &toml::Table) -> anyhow::Result<captare_upload::ShortLink>,
) -> anyhow::Result<captare_upload::ShortLink> {
    let r = upload_through(chain, stopped, &mut |d, o| {
        let s = one(d, o)?;
        Ok(UploadResult { short_url: Some(s.url), uploader: s.uploader, handle: s.handle, ..UploadResult::default() })
    })?;
    Ok(captare_upload::ShortLink { url: r.short_url.unwrap_or_default(), uploader: r.uploader, handle: r.handle })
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
/// links inside them are not followed, but a link given in `paths` itself is, like a folder
/// given by its link or junction). Sorted per folder, so a batch cut at `limit` is predictable.
/// Returns the files and how many there were in all (counting stops at 100 000).
pub fn expand_folders(paths: &[std::path::PathBuf], limit: usize) -> (Vec<std::path::PathBuf>, usize) {
    const COUNT_CAP: usize = 100_000;
    let mut out = Vec::new();
    let mut total = 0usize;
    // Depth first, in name order: a stack popped from the end gets reversed listings.
    // With whether the path was given (rather than found in a folder).
    let mut stack: Vec<(std::path::PathBuf, bool)> = paths.iter().rev().map(|p| (p.clone(), true)).collect();
    while let Some((p, given)) = stack.pop() {
        if total >= COUNT_CAP {
            log::debug!("stopped counting the files at {COUNT_CAP}");
            break;
        }
        let meta = if given { std::fs::metadata(&p) } else { std::fs::symlink_metadata(&p) };
        let Ok(meta) = meta else {
            log::debug!("{} is missing or unreadable", p.display());
            // Kept, so the upload reports it as missing.
            total += 1;
            if out.len() < limit {
                out.push(p);
            }
            continue;
        };
        if meta.is_dir() {
            match std::fs::read_dir(&p) {
                Ok(rd) => {
                    let mut children: Vec<_> = rd.filter_map(|e| e.ok()).map(|e| e.path()).collect();
                    children.sort();
                    stack.extend(children.into_iter().rev().map(|c| (c, false)));
                }
                Err(e) => log::log!(trail::level(log::Level::Warn), "folder {} left out: {e}", p.display()),
            }
        } else if meta.is_file() {
            total += 1;
            if out.len() < limit {
                out.push(p);
            }
        }
    }
    (out, total)
}

/// The folder a new file of a watch folder with "Move to Screenshots Folder" goes to: the
/// screenshots folder, with the subfolder the captures get. `None` when the file stays
/// where it is: its watch folder doesn't move files, or the file would land in a watched
/// folder (it would come back as a new file and be uploaded again).
pub fn watch_move_target(config: &Config, file: &Path) -> Option<PathBuf> {
    let folder = config.watch_folder_of(file)?;
    if !folder.move_to_screenshots_dir {
        return None;
    }
    let dir = save_dir(config, &config.task_for(folder.workflow.as_deref()))?;
    if config.watch_folders.iter().any(|w| w.sees(&dir)) {
        log::warn!("{} is not moved: the screenshots folder {} is a watch folder too", file.display(), dir.display());
        return None;
    }
    Some(dir)
}

/// The folder `task` saves screenshots in now.
pub fn save_dir(config: &Config, task: &TaskSettings) -> Option<PathBuf> {
    let base = task.screenshots_dir.as_ref().filter(|d| !d.as_os_str().is_empty()).unwrap_or(&config.output.screenshots_dir);
    let sub = naming::expand(&task.subfolder_template, &NameContext::default());
    if sub.trim().is_empty() { Some(base.clone()) } else { fsutil::safe_join(base, &sub).ok() }
}

/// Whether a picture uploaded as a file can go through `task`'s after-capture tasks: never
/// when it would be saved into a watch folder, where it would come back as a new file.
pub fn tasks_fit_files(config: &Config, task: &TaskSettings) -> bool {
    use captare_core::task::AfterCaptureTask as T;
    let saves = crate::pipeline::file_needs(&task.after_capture).0 || task.after_capture.contains(&T::SaveThumbnailToFile);
    !saves || save_dir(config, task).is_some_and(|d| !config.watch_folders.iter().any(|w| w.sees(&d)))
}

/// `file` decoded when it is a picture that doesn't move (an animation would lose all but
/// one of its pictures).
pub fn still_picture(file: &Path) -> anyhow::Result<Option<RgbaImage>> {
    let format = file.extension().and_then(|e| format_for_ext(&e.to_string_lossy()));
    if format.is_none_or(|f| f == ImageFormat::Gif) || captare_tools::playback::animation_size(file, &captare_image::encode::limits())?.is_some() {
        return Ok(None);
    }
    captare_image::encode::open(file).map(Some)
}

/// Move `file` into `dir` under its own name, or a free one like "name (1).png" when that
/// is taken. Across drives, where it can't be renamed, it is copied and then deleted.
/// Returns where it is now.
pub fn move_into(file: &Path, dir: &Path) -> anyhow::Result<PathBuf> {
    let name = file.file_name().ok_or_else(|| anyhow::anyhow!("{} has no file name", file.display()))?;
    fsutil::ensure_dir(dir, 0o755)?;
    // Taking the name first: two files with one name never overwrite each other.
    let (dest, placeholder) = fsutil::create_unique(&dir.join(name))?;
    drop(placeholder);
    if let Err(e) = std::fs::rename(file, &dest) {
        log::debug!("{} could not be renamed to {} ({e}): copying it", file.display(), dest.display());
        if let Err(e) = std::fs::copy(file, &dest) {
            let _ = std::fs::remove_file(&dest);
            return Err(anyhow::anyhow!("moving {} to {}: {e}", file.display(), dir.display()));
        }
        if let Err(e) = std::fs::remove_file(file) {
            log::warn!("{} was copied to {}, but it could not be removed: {e}", file.display(), dest.display());
        }
    }
    log::info!("{}{} moved to {}", trail::current(), file.display(), dest.display());
    Ok(dest)
}

/// Which kind of upload a file is, by its name.
pub fn data_kind(path: &Path) -> DataKind {
    let mime = captare_upload::mime_for_path(path);
    if mime.starts_with("image/") {
        DataKind::Image
    } else if mime.starts_with("text/") {
        DataKind::Text
    } else {
        DataKind::File
    }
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
    let kind = data_kind(path);
    let name = original.file_name().unwrap_or_default().to_string_lossy().into_owned();
    // A text file is under Text in History, as text uploaded from the clipboard is.
    let entry_kind = if kind == DataKind::Image {
        EntryKind::Image
    } else if mime.starts_with("video/") {
        EntryKind::Video
    } else if kind == DataKind::Text {
        EntryKind::Text
    } else {
        EntryKind::File
    };
    let mut entry = HistoryEntry::new(entry_kind, name.clone());
    entry.file_path = Some(original.to_path_buf());
    entry.size = Some(meta.len());
    // The size of an uploaded picture, as a capture has it (History's Dimensions); read from
    // the file's header, not decoded.
    if entry_kind == EntryKind::Image
        && let Ok((w, h)) = image::image_dimensions(path)
    {
        entry.width = Some(w);
        entry.height = Some(h);
    }
    // Text files go to the text host only when they are small.
    let kind = if kind == DataKind::Text && meta.len() > 512 * 1024 { DataKind::File } else { kind };
    log::debug!("{}{} ({mime}, {} bytes) is uploaded as {kind:?}", trail::current(), original.display(), meta.len());
    Ok(FileUpload { kind, entry, data: UploadData::File { path: path.to_path_buf(), name, mime } })
}

/// A shortened link, kept in History as a URLs entry: the original link is its name (what
/// a search finds), the short one what is copied and opened.
pub fn url_entry(long: &str, short: &captare_upload::ShortLink, shortener_name: &str) -> HistoryEntry {
    let mut e = HistoryEntry::new(EntryKind::Url, long);
    e.url = Some(long.to_string());
    e.short_url = Some(short.url.clone());
    e.host = Some(shortener_name.to_string());
    e.uploader = Some(short.uploader.clone()).filter(|u| !u.is_empty());
    e.handle = captare_upload::remote::Remote::handle_json(&short.handle);
    e
}

/// Where text and link files go: the captures' folder, or Captare's own when a watch folder
/// sees that one (what was read off the screen must not be uploaded by itself).
fn text_files_dir(config: &Config, task: &TaskSettings, ctx: &NameContext) -> PathBuf {
    let dir = &config.output.screenshots_dir;
    let watched = output_path(task, ctx, "txt", dir).is_ok_and(|p| config.watch_folder_of(&p).is_some());
    if watched {
        log::info!("{}saved in Captare's own folder: a watch folder would upload it", trail::current());
        return paths::data_dir().join("captures");
    }
    dir.clone()
}

/// Save `bytes` as a text or link file under `task`'s names and note its hash.
fn save_text_file(config: &Config, task: &TaskSettings, ctx: &NameContext, hist: &std::sync::Mutex<History>, ext: &str, bytes: anyhow::Result<Vec<u8>>) -> (Option<PathBuf>, Option<anyhow::Error>) {
    let bytes = match bytes {
        Ok(b) => b,
        Err(e) => return (None, Some(e)),
    };
    let (saved, failed) = save_image(task, ctx, ext, &bytes, &text_files_dir(config, task, ctx), &config.output.spare_dirs());
    if let Some(p) = &saved {
        log::info!("{}saved to {}", trail::current(), p.display());
        crate::integrity::record_bytes(hist, &config.integrity, p, &bytes, crate::integrity::stamp_of(p));
    }
    (saved, failed)
}

/// Names for a file that isn't a capture: now, with the next counter number.
pub fn next_name(config: &Config) -> NameContext {
    NameContext { auto_increment: config.output.auto_increment + 1, ..Default::default() }
}

/// Make `path` the file of `entry`.
fn give_file(entry: &mut HistoryEntry, path: Option<PathBuf>) {
    let Some(path) = path else { return };
    if let Some(n) = path.file_name() {
        entry.file_name = n.to_string_lossy().into_owned();
    }
    entry.size = std::fs::metadata(&path).ok().map(|m| m.len()).or(entry.size);
    entry.file_path = Some(path);
}

/// Save `text` as a file of the chosen type and give it to `entry`, when that is on.
/// `config` has `task`'s own settings already. Blocking. Returns what went wrong (a copy may
/// still have been saved in another folder).
pub fn save_text(config: &Config, task: &TaskSettings, ctx: &NameContext, hist: &std::sync::Mutex<History>, text: &str, entry: &mut HistoryEntry) -> Option<anyhow::Error> {
    let s = config.text_files;
    if !s.save_text || text.trim().is_empty() {
        return None;
    }
    let (saved, failed) = save_text_file(config, task, ctx, hist, s.text_type.extension(), captare_tools::textfile::text_file(s.text_type, text));
    give_file(entry, saved);
    failed
}

/// [`save_text`] for a link: a shortcut to `url`, named after its site.
pub fn save_link(config: &Config, task: &TaskSettings, ctx: &NameContext, hist: &std::sync::Mutex<History>, url: &str, entry: &mut HistoryEntry) -> Option<anyhow::Error> {
    let s = config.text_files;
    if !s.save_links {
        return None;
    }
    let mut task = task.clone();
    if let Some(host) = captare_tools::textfile::link_host(entry.url.as_deref().unwrap_or(url)) {
        // Expanded first, which tidies its ends; a "%" left would start a code again.
        let name = naming::file_name(&task.filename_template, ctx);
        task.filename_template = format!("{host}_{name}").replace('%', "");
    }
    let (saved, failed) = save_text_file(config, &task, ctx, hist, s.link_type.extension(), captare_tools::textfile::link_file(s.link_type, url));
    give_file(entry, saved);
    failed
}

/// The History entry of text that was read (recognized, from a QR code), with its file: a
/// link's is a shortcut to it.
pub fn found_entry(config: &Config, task: &TaskSettings, ctx: &NameContext, hist: &std::sync::Mutex<History>, text: &str) -> (HistoryEntry, Option<anyhow::Error>) {
    match captare_tools::textfile::web_link(text) {
        Some(_) => {
            let link = text.trim();
            let mut e = HistoryEntry::new(EntryKind::Url, link);
            e.url = Some(link.to_string());
            let failed = save_link(config, task, ctx, hist, link, &mut e);
            (e, failed)
        }
        None => {
            let mut e = HistoryEntry::for_text(text);
            let failed = save_text(config, task, ctx, hist, text, &mut e);
            (e, failed)
        }
    }
}

/// Whether text sent to `destination` is meant to stay secret (one-time secrets, encrypted
/// pastes): no readable file of it is left on the disk.
pub fn secret_text(destination: &str) -> bool {
    ["onetimesecret", "privatebin"].iter().any(|d| destination.starts_with(d))
}

/// A history entry for uploaded text.
pub fn text_upload(text: String, u: &UploadSettings) -> (HistoryEntry, UploadData) {
    let entry = HistoryEntry::for_text(&text);
    (entry, UploadData::Text { text: wrapped(text, u), name: text_name(u) })
}

/// Names for uploaded files from the file name pattern, each with its file's own extension.
/// None of them twice: a pattern without a counter gets " 2", " 3"…
pub fn names_by_pattern(template: &str, files: &[String], counter: u64) -> Vec<String> {
    let mut used = std::collections::HashSet::new();
    files
        .iter()
        .enumerate()
        .map(|(i, f)| {
            let ctx = NameContext { auto_increment: counter + 1 + i as u64, read_files: true, ..NameContext::default() };
            let base = naming::file_name(template, &ctx);
            let ext = Path::new(f).extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
            let mut name = format!("{base}{ext}");
            let mut n = 2;
            while !used.insert(name.to_lowercase()) {
                name = format!("{base} {n}{ext}");
                n += 1;
            }
            name
        })
        .collect()
}

/// Text uploaded as a file to the file destination (`upload.clipboard_text_as_file`).
pub fn text_file_upload(text: String, u: &UploadSettings) -> (HistoryEntry, UploadData) {
    let name = text_name(u);
    let kept = captare_core::history::kept_text(&text);
    let text = wrapped(text, u);
    let mut entry = HistoryEntry::new(EntryKind::File, name.clone());
    entry.size = Some(text.len() as u64);
    entry.text = kept;
    let mime = if matches!(text_extension(u).as_str(), "html" | "htm") { "text/html" } else { "text/plain" };
    let data = UploadData::Bytes { data: std::sync::Arc::new(text.into_bytes()), name, mime: mime.into() };
    (entry, data)
}

/// The type of uploaded text: what was typed, without a dot, if a file can have it.
fn text_extension(u: &UploadSettings) -> String {
    let e = u.text_extension.trim().trim_start_matches('.').to_lowercase();
    if e.is_empty() || e.len() > 16 || !e.bytes().all(|b| b.is_ascii_alphanumeric()) { "txt".into() } else { e }
}

fn text_name(u: &UploadSettings) -> String {
    format!("{}.{}", naming::expand("%y%mo%d_%h%mi%s", &NameContext::default()), text_extension(u))
}

/// `text` inside the user's wrapper. A wrapper without a place for the text is left out:
/// the text would be lost.
fn wrapped(text: String, u: &UploadSettings) -> String {
    const INPUT: &str = "%input";
    if !u.text_wrapper.contains(INPUT) {
        return text;
    }
    let text = if u.text_wrapper_html {
        text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&#39;")
    } else {
        text
    };
    u.text_wrapper.replace(INPUT, &text)
}

/// Copy an upload's links into its history entry.
pub fn fill_urls(entry: &mut HistoryEntry, r: &UploadResult) {
    entry.url = r.url.clone();
    entry.thumbnail_url = r.thumbnail_url.clone();
    entry.deletion_url = r.deletion_url.clone();
    entry.short_url = r.short_url.clone();
    entry.host = Some(r.host.clone());
    entry.remote_name = r.remote_name.clone();
    entry.uploader = Some(r.uploader.clone()).filter(|u| !u.is_empty());
    entry.handle = captare_upload::remote::Remote::handle_json(&r.handle);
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
        upload_beside(self.registry, dest, &ctx, data)
    }

    /// Upload to the task's destination for `kind`, then to its fallbacks.
    pub fn upload_for(&self, task: &TaskSettings, kind: DataKind, data: &UploadData) -> anyhow::Result<UploadResult> {
        let chain = upload_chain(self.registry, self.config, self.secrets, task, kind, &destination_of(task, kind, data.name()));
        upload_through(&chain, &|| self.cancel.load(std::sync::atomic::Ordering::Relaxed), &mut |d, _| self.upload(d, data))
    }

    pub fn shorten(&self, dest: &str, url: &str) -> anyhow::Result<captare_upload::ShortLink> {
        let options = self.config.uploader_options(dest);
        let noop = |_: u64, _: u64| {};
        let ctx = UploadContext { options: &options, secrets: self.secrets, settings: self.settings, progress: &noop, cancel: self.cancel, interact: None };
        logged_shorten(dest, || captare_upload::shorten_link(self.registry, dest, &ctx, url))
    }
}

/// Persist secrets an uploader refreshed (OAuth tokens) into `secrets.toml`, re-reading
/// it first so values changed meanwhile by the app are kept.
pub fn store_updated_secrets(updated: &[(String, String)]) -> anyhow::Result<()> {
    if updated.is_empty() {
        return Ok(());
    }
    let mut s = Secrets::load();
    let stored = captare_upload::oauth::store_updated(&mut s, updated.to_vec());
    if stored.is_empty() {
        return Ok(());
    }
    s.save().context("saving refreshed credentials")?;
    log::info!("refreshed credentials saved: {}", stored.join(", "));
    Ok(())
}

/// Write an image file the user asked for (`-o FILE`): atomically, replacing an existing
/// file (never writing through a symlink planted at that path).
pub fn write_output(path: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        anyhow::ensure!(parent.is_dir(), "folder {} does not exist", parent.display());
    }
    fsutil::atomic_write(path, bytes, 0o644).with_context(|| format!("writing {}", path.display()))?;
    log::info!("{} bytes written to {}", bytes.len(), path.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_text_and_links_become_files() {
        use captare_core::config::{LinkFileType, TextFileType, WatchFolder};
        let dir = tempfile::tempdir().unwrap();
        let hist = std::sync::Mutex::new(History::open(&dir.path().join("h.db")).unwrap());
        let mut c = Config::default();
        c.output.screenshots_dir = dir.path().join("shots");
        let task = TaskSettings { subfolder_template: String::new(), filename_template: "x".into(), ..Default::default() };
        let ctx = NameContext::default();
        let (e, failed) = found_entry(&c, &task, &ctx, &hist, "Hello\nthere");
        assert!(failed.is_none());
        assert_eq!((e.kind, e.file_name.as_str(), e.text.as_deref()), (EntryKind::Text, "x.txt", Some("Hello\nthere")));
        assert_eq!(std::fs::read_to_string(e.file_path.unwrap()).unwrap(), "Hello\nthere");
        // Never over a file that is there.
        let (e, _) = found_entry(&c, &task, &ctx, &hist, "Second");
        assert_ne!(e.file_name, "x.txt");
        assert_eq!(std::fs::read_to_string(dir.path().join("shots/x.txt")).unwrap(), "Hello\nthere");

        let (e, _) = found_entry(&c, &task, &ctx, &hist, " https://www.example.com/a ");
        assert_eq!((e.kind, e.file_name.as_str(), e.url.as_deref()), (EntryKind::Url, "example.com_x.url", Some("https://www.example.com/a")));
        assert!(std::fs::read_to_string(e.file_path.unwrap()).unwrap().contains("URL=https://www.example.com/a"));

        c.text_files.text_type = TextFileType::Docx;
        c.text_files.link_type = LinkFileType::Html;
        assert_eq!(found_entry(&c, &task, &ctx, &hist, "a").0.file_name, "x.docx");
        // A shortened link's file opens the short one and is named after the long one's site.
        let short = captare_upload::ShortLink { url: "https://is.gd/abc".into(), uploader: "isgd".into(), handle: Default::default() };
        let mut e = url_entry("https://example.org/long", &short, "is.gd");
        assert!(save_link(&c, &task, &ctx, &hist, &short.url, &mut e).is_none());
        assert_eq!(e.file_name, "example.org_x.html");
        assert!(std::fs::read_to_string(e.file_path.unwrap()).unwrap().contains("https://is.gd/abc"));

        // Off: only the entry.
        c.text_files.save_text = false;
        c.text_files.save_links = false;
        assert!(found_entry(&c, &task, &ctx, &hist, "a").0.file_path.is_none());
        assert!(found_entry(&c, &task, &ctx, &hist, "https://a.example/").0.file_path.is_none());

        // Not where a watch folder would upload it.
        c.watch_folders.push(WatchFolder { path: dir.path().join("shots"), filter: String::new(), recursive: false, move_to_screenshots_dir: false, workflow: None });
        assert!(!text_files_dir(&c, &task, &ctx).starts_with(dir.path().join("shots")));
        assert!(secret_text("onetimesecret") && !secret_text("pastebin"));
    }

    #[test]
    fn text_goes_into_its_wrapper() {
        let mut u = UploadSettings::default();
        assert_eq!(wrapped("a < b".into(), &u), "a < b");
        u.text_wrapper = "<pre>%input</pre>".into();
        assert_eq!(wrapped("a < b".into(), &u), "<pre>a < b</pre>");
        u.text_wrapper_html = true;
        assert_eq!(wrapped("a < \"b\" %input".into(), &u), "<pre>a &lt; &quot;b&quot; %input</pre>");
        // Without a place for it the text isn't lost.
        u.text_wrapper = "<pre></pre>".into();
        assert_eq!(wrapped("a".into(), &u), "a");
        for (typed, used) in [("", "txt"), (".MD", "md"), ("../x", "txt"), ("html", "html")] {
            u.text_extension = typed.into();
            assert_eq!(text_extension(&u), used);
        }
    }

    #[test]
    fn a_file_on_the_destination_is_never_replaced_unasked() {
        use captare_upload::mock::{Env, Reply, serve};
        let (base, rx) = serve(2, |r| match r.method.as_str() {
            "PROPFIND" => Reply {
                status: 207,
                headers: vec![],
                body: r#"<d:multistatus xmlns:d="DAV:"><d:response><d:href>/</d:href><d:propstat><d:prop><d:resourcetype><d:collection/></d:resourcetype></d:prop></d:propstat></d:response><d:response><d:href>/shot.png</d:href><d:propstat><d:prop><d:resourcetype/></d:prop></d:propstat></d:response></d:multistatus>"#.into(),
            },
            _ => Reply { status: 201, headers: vec![], body: String::new() },
        });
        let mut env = Env::new();
        for (k, v) in [("url", base.as_str()), ("username", "bob"), ("path", "")] {
            env.options.insert(k.into(), v.into());
        }
        env.secrets.set("webdav.password", "pw-test");
        env.settings.random_file_name = false;
        env.settings.retries = 0;
        let data = UploadData::Bytes { data: b"new".to_vec().into(), name: "shot.png".into(), mime: "image/png".into() };
        let r = upload_beside(&Registry::new(vec![]), "webdav", &env.ctx(), &data).unwrap();
        let (look, put) = (rx.recv().unwrap(), rx.recv().unwrap());
        assert_eq!((look.method.as_str(), put.method.as_str(), put.path.as_str()), ("PROPFIND", "PUT", "/shot%20%281%29.png"));
        assert!(r.warning.is_some_and(|w| w.contains("shot (1).png")));
    }

    #[test]
    fn an_animation_shows_its_first_frame() {
        use image::codecs::gif::GifEncoder;
        use image::{Delay, Frame, Rgba};
        let dir = std::env::temp_dir().join(format!("captare-first-frame-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let gif = dir.join("anim.gif");
        let frame = |c: [u8; 4]| Frame::from_parts(RgbaImage::from_pixel(40, 30, Rgba(c)), 0, 0, Delay::from_numer_denom_ms(100, 1));
        GifEncoder::new(std::fs::File::create(&gif).unwrap()).encode_frames([frame([250, 0, 0, 255]), frame([0, 0, 250, 255])]).unwrap();
        let img = image_frame(&gif).expect("the first frame");
        assert_eq!((img.width(), img.height()), (40, 30));
        let p = img.get_pixel(5, 5);
        assert!(p[0] > 200 && p[2] < 50, "red, the first frame: {p:?}");
        assert!(image_frame(&dir.join("missing.gif")).is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// An uploaded picture's history entry has its size, as a capture's has.
    #[test]
    fn uploaded_pictures_have_their_size() {
        let dir = tempfile::tempdir().unwrap();
        let png = dir.path().join("pic.png");
        image::RgbaImage::new(33, 21).save(&png).unwrap();
        let up = plan_file(&png, &png).unwrap();
        assert_eq!((up.entry.width, up.entry.height), (Some(33), Some(21)));
        let txt = dir.path().join("a.txt");
        std::fs::write(&txt, "hi").unwrap();
        let up = plan_file(&txt, &txt).unwrap();
        assert_eq!((up.entry.width, up.entry.height), (None, None));
    }

    /// A name typed for one upload turns random names off for it alone, keeping the
    /// workflow's other upload settings.
    #[test]
    fn a_pattern_names_uploaded_files_without_repeats() {
        let files = ["Holiday.JPG", "b.jpg", "notes", "c.png"].map(String::from);
        assert_eq!(names_by_pattern("shot-%i{3}", &files, 7), ["shot-008.JPG", "shot-009.jpg", "shot-010", "shot-011.png"]);
        assert_eq!(names_by_pattern("shot", &files, 7), ["shot.JPG", "shot 2.jpg", "shot", "shot.png"]);
    }

    #[test]
    fn a_typed_name_turns_random_names_off() {
        let global = UploadSettings { random_file_name: true, clipboard_text_as_file: true, ..Default::default() };
        let mut task = TaskSettings::default();
        keep_typed_name(&mut task, &global);
        let o = task.upload.clone().unwrap();
        assert!(!o.random_file_name && o.clipboard_text_as_file);
        // A workflow's own settings stay its own.
        let mut task = TaskSettings { upload: Some(captare_core::task::UploadOverride { random_file_name: true, clipboard_text_as_file: false, shorten_clipboard_urls: true, ..Default::default() }), ..Default::default() };
        keep_typed_name(&mut task, &global);
        assert_eq!(task.upload, Some(captare_core::task::UploadOverride { random_file_name: false, clipboard_text_as_file: false, shorten_clipboard_urls: true, ..Default::default() }));
        assert!(!Config::default().with_task(&task).upload.random_file_name);
    }

    #[test]
    fn a_capture_too_long_for_its_format_becomes_a_png() {
        let mut config = Config::default();
        (config.output.format, config.output.large_image_format, config.output.large_image_threshold_kib) = (ImageFormat::Webp, ImageFormat::Webp, 1);
        assert_eq!(encode(&RgbaImage::new(2, 16_384), &config).unwrap().format, ImageFormat::Webp);
        let long = encode(&RgbaImage::from_fn(64, 16_385, |x, y| image::Rgba([x as u8, y as u8, (x * y) as u8, 255])), &config).unwrap();
        assert!(long.format == ImageFormat::Png && long.bytes.len() > 1024);
        assert_eq!(captare_image::encode::decode(&long.bytes).unwrap().height(), 16_385);
    }

    #[test]
    fn folders_are_expanded_in_order() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path().join("shots");
        for f in ["b.png", "a.png", "sub/c.png"] {
            std::fs::create_dir_all(d.join(f).parent().unwrap()).unwrap();
            std::fs::write(d.join(f), b"x").unwrap();
        }
        let missing = dir.path().join("gone.png");
        let (files, total) = expand_folders(&[d.clone(), missing.clone()], 2);
        assert_eq!((files, total), (vec![d.join("a.png"), d.join("b.png")], 4));
        let (files, _) = expand_folders(&[d.clone(), missing.clone()], 10);
        assert_eq!(files, [d.join("a.png"), d.join("b.png"), d.join("sub/c.png"), missing]);
        // A folder given by its link is expanded; links inside folders are not followed.
        #[cfg(unix)]
        {
            let link = dir.path().join("link");
            std::os::unix::fs::symlink(&d, &link).unwrap();
            std::os::unix::fs::symlink(&d, d.join("sub/loop")).unwrap();
            let (files, _) = expand_folders(std::slice::from_ref(&link), 10);
            assert_eq!(files, [link.join("a.png"), link.join("b.png"), link.join("sub/c.png")]);
        }
    }

    #[test]
    fn fallbacks_are_tried_in_order() {
        let chain: Vec<(String, toml::Table)> = ["a", "b", "c"].iter().map(|d| (d.to_string(), toml::Table::new())).collect();
        let mut calls = Vec::new();
        let r = upload_through(&chain, &|| false, &mut |d, _| {
            calls.push(d.to_string());
            if d == "c" { Ok(UploadResult::with_url(d, "https://x/1", "")) } else { anyhow::bail!("{d} down") }
        })
        .unwrap();
        assert_eq!((calls, r.host.as_str()), (vec!["a".to_string(), "b".into(), "c".into()], "c"));

        let e = upload_through(&chain, &|| false, &mut |d, _| anyhow::bail!("{d} down")).unwrap_err();
        let msg = format!("{e:#}");
        assert!(msg.contains("a down") && msg.contains("b, c"), "{msg}");

        let mut n = 0;
        let e = upload_through(&chain, &|| true, &mut |d, _| {
            n += 1;
            anyhow::bail!("{d} down")
        })
        .unwrap_err();
        assert_eq!((n, format!("{e:#}")), (1, "a down".to_string()), "stopped: no fallbacks");
    }

    #[test]
    fn uploads_for_a_task_use_its_fallbacks() {
        use captare_upload::mock::{Reply, serve};
        let (base, rx) = serve(2, |r| if r.path == "/b" { Reply::ok("https://i.example/1") } else { Reply { status: 500, headers: vec![], body: String::new() } });
        let host = |n: &str| captare_upload::sxcu::parse(&format!(r#"{{"Version":"15.0.0","Name":"{n}","DestinationType":"ImageUploader","RequestURL":"{base}/{n}","Body":"Binary"}}"#)).unwrap();
        let registry = Registry::new(vec![host("a"), host("b")]);
        let mut config = Config::default();
        config.upload.retries = 0;
        let mut task = TaskSettings { image_destination: "custom:a".into(), ..TaskSettings::default() };
        task.fallbacks.image = vec!["custom:b".into()];
        let (secrets, cancel) = (Secrets::default(), AtomicBool::new(false));
        let ups = Uploads { registry: &registry, config: &config, secrets: &secrets, settings: &config.upload, progress: &|_, _| {}, cancel: &cancel };
        let png = UploadData::Bytes { data: std::sync::Arc::new(b"PNG".to_vec()), name: "a.png".into(), mime: "image/png".into() };
        assert_eq!(ups.upload_for(&task, DataKind::Image, &png).unwrap().url.as_deref(), Some("https://i.example/1"));
        assert_eq!(rx.try_iter().map(|r| r.path).collect::<Vec<_>>(), ["/a", "/b"]);
    }

    /// Uploads to the hosts "a" and "b" of the mock server (b is a's fallback), with
    /// `retries`; `reply` answers each request by its number (from 0) and path.
    fn upload_to_mock(retries: u32, reply: impl Fn(usize, &str) -> captare_upload::mock::Reply + Send + 'static) -> (anyhow::Result<UploadResult>, Vec<String>) {
        use captare_upload::mock::serve;
        let n = std::sync::atomic::AtomicUsize::new(0);
        let (base, rx) = serve(4, move |r| reply(n.fetch_add(1, std::sync::atomic::Ordering::SeqCst), &r.path));
        let host = |n: &str| captare_upload::sxcu::parse(&format!(r#"{{"Version":"15.0.0","Name":"{n}","DestinationType":"ImageUploader","RequestURL":"{base}/{n}","Body":"Binary"}}"#)).unwrap();
        let registry = Registry::new(vec![host("a"), host("b")]);
        let mut config = Config::default();
        config.upload.retries = retries;
        let mut task = TaskSettings { image_destination: "custom:a".into(), ..TaskSettings::default() };
        task.fallbacks.image = vec!["custom:b".into()];
        let (secrets, cancel) = (Secrets::default(), AtomicBool::new(false));
        let ups = Uploads { registry: &registry, config: &config, secrets: &secrets, settings: &config.upload, progress: &|_, _| {}, cancel: &cancel };
        let png = UploadData::Bytes { data: std::sync::Arc::new(b"PNG".to_vec()), name: "a.png".into(), mime: "image/png".into() };
        let r = ups.upload_for(&task, DataKind::Image, &png);
        (r, rx.try_iter().map(|r| r.path).collect())
    }

    #[test]
    fn a_turned_off_uploader_sends_nothing() {
        let config = Config::default();
        let (registry, secrets) = (Registry::new(vec![]), Secrets::default());
        let mut task = TaskSettings { image_destination: String::new(), ..TaskSettings::default() };
        task.fallbacks.image = vec!["catbox".into()];
        let chain = upload_chain(&registry, &config, &secrets, &task, DataKind::Image, &destination(&task, DataKind::Image));
        assert!(chain.is_empty(), "its fallbacks are off too");
        let e = upload_through(&chain, &|| false, &mut |_, _| panic!("nothing is sent")).unwrap_err();
        // Neither kept nor tried again.
        assert!(captare_upload::is_disabled(&e), "{e:#}");
    }

    #[test]
    fn an_unusable_2xx_answer_is_neither_retried_nor_sent_on() {
        use captare_upload::mock::Reply;
        let (r, paths) = upload_to_mock(2, |_, _| Reply::ok("stored, but here is no link"));
        let e = r.unwrap_err();
        assert!(captare_upload::is_unusable_answer(&e), "{e:#}");
        assert!(format!("{e:#}").contains("stored, but here is no link"), "the answer is shown: {e:#}");
        assert_eq!(paths, ["/a"], "one copy only");
    }

    #[test]
    fn only_server_errors_are_retried() {
        use captare_upload::mock::Reply;
        let status = |s: u16| Reply { status: s, headers: vec![], body: String::new() };
        // 503, then success: tried again.
        let (r, paths) = upload_to_mock(1, move |i, _| if i == 0 { status(503) } else { Reply::ok("https://i.example/1") });
        assert_eq!(r.unwrap().url.as_deref(), Some("https://i.example/1"));
        assert_eq!(paths, ["/a", "/a"]);
        // 403: not tried again, but nothing was stored, so the fallback is.
        let (r, paths) = upload_to_mock(2, move |_, p| if p == "/a" { status(403) } else { Reply::ok("https://i.example/2") });
        assert_eq!(r.unwrap().url.as_deref(), Some("https://i.example/2"));
        assert_eq!(paths, ["/a", "/b"]);
    }

    #[test]
    fn watch_folders_move_files_to_the_screenshots_folder() {
        use captare_core::config::WatchFolder;
        let dir = tempfile::tempdir().unwrap();
        let (watched, shots) = (dir.path().join("in"), dir.path().join("shots"));
        let mut config = Config::default();
        config.output.screenshots_dir = shots.clone();
        config.task.subfolder_template = String::new();
        let folder = |path: &Path, recursive: bool, mv: bool| WatchFolder { path: path.to_path_buf(), filter: String::new(), recursive, move_to_screenshots_dir: mv, workflow: None };
        config.watch_folders = vec![folder(&watched, true, true), folder(&watched.join("keep"), false, false)];
        assert_eq!(watch_move_target(&config, &watched.join("a.png")), Some(shots.clone()));
        assert_eq!(watch_move_target(&config, &watched.join("deep/a.png")), Some(shots.clone()), "recursive");
        assert_eq!(watch_move_target(&config, &watched.join("keep/a.png")), None, "the innermost folder decides");
        assert_eq!(watch_move_target(&config, &dir.path().join("a.png")), None, "not watched");
        // The screenshots folder watched too: the file would come back.
        config.watch_folders.push(folder(dir.path(), true, false));
        assert_eq!(watch_move_target(&config, &watched.join("a.png")), None);
        config.watch_folders.pop();
        config.task.subfolder_template = "sub".into();
        assert_eq!(watch_move_target(&config, &watched.join("a.png")), Some(shots.join("sub")));

        // Moved under a free name; the source is gone.
        std::fs::create_dir_all(&watched).unwrap();
        let src = watched.join("a.png");
        std::fs::write(&src, b"one").unwrap();
        let first = move_into(&src, &shots).unwrap();
        assert_eq!((first.clone(), std::fs::read(&first).unwrap()), (shots.join("a.png"), b"one".to_vec()));
        assert!(!src.exists());
        std::fs::write(&src, b"two").unwrap();
        let second = move_into(&src, &shots).unwrap();
        assert_eq!((second.clone(), std::fs::read(&second).unwrap()), (shots.join("a (1).png"), b"two".to_vec()));
        assert_eq!(std::fs::read(&first).unwrap(), b"one", "the first one is kept");
        assert!(move_into(&watched.join("missing.png"), &shots).is_err());
        assert!(!shots.join("missing.png").exists(), "no empty file is left behind");
    }

    #[test]
    fn a_capture_that_cannot_be_saved_gets_a_copy() {
        let dir = tempfile::tempdir().unwrap();
        let (shots, second, spare) = (dir.path().join("shots"), dir.path().join("second"), dir.path().join("spare"));
        let task = TaskSettings { subfolder_template: "%y".into(), ..TaskSettings::default() };
        let save = || save_image_tries(&task, &NameContext::default(), "png", b"PNG", &shots, &[second.clone(), spare.clone()], &[]);
        let (p, e) = save();
        assert!(p.is_some_and(|p| p.starts_with(&shots)) && e.is_none());
        assert!(!spare.exists());
        std::fs::remove_dir_all(&shots).unwrap();
        // A file where the folder should be, like a drive that isn't there.
        std::fs::write(&shots, b"").unwrap();
        // The second folder comes next, with the same subfolders.
        let (p, e) = save();
        let p = p.unwrap();
        assert!(p.starts_with(&second) && p.parent() != Some(second.as_path()) && e.is_some() && !spare.exists());
        std::fs::remove_dir_all(&second).unwrap();
        std::fs::write(&second, b"").unwrap();
        let (p, e) = save();
        let p = p.unwrap();
        assert_eq!((p.parent(), std::fs::read(&p).unwrap()), (Some(spare.as_path()), b"PNG".to_vec()));
        assert!(e.is_some());
        std::fs::remove_dir_all(&spare).unwrap();
        std::fs::write(&spare, b"").unwrap();
        let (p, e) = save();
        assert!(p.is_none() && e.is_some());
    }

    #[test]
    fn a_folder_back_in_time_gets_the_capture() {
        let dir = tempfile::tempdir().unwrap();
        let (shots, spare) = (dir.path().join("shots"), dir.path().join("spare"));
        // Not there at the first try (a drive waking up), there by the next.
        std::fs::write(&shots, b"").unwrap();
        let back = std::thread::spawn({
            let shots = shots.clone();
            move || {
                std::thread::sleep(std::time::Duration::from_millis(50));
                std::fs::remove_file(&shots).unwrap();
            }
        });
        let retries = [std::time::Duration::from_millis(400)];
        let (p, e) = save_image_tries(&TaskSettings::default(), &NameContext::default(), "png", b"PNG", &shots, std::slice::from_ref(&spare), &retries);
        back.join().unwrap();
        let p = p.unwrap();
        assert!(p.starts_with(&shots) && e.is_none(), "{p:?} {e:?}");
        assert_eq!(std::fs::read(&p).unwrap(), b"PNG");
        assert!(!spare.exists(), "no copy needed");
    }

    #[test]
    fn cancelling_ends_the_chain() {
        let chain: Vec<(String, toml::Table)> = ["a", "b"].iter().map(|d| (d.to_string(), toml::Table::new())).collect();
        let mut n = 0;
        let e = upload_through(&chain, &|| false, &mut |_, _| {
            n += 1;
            Err(anyhow::Error::from(captare_upload::Cancelled("input cancelled")).context("uploading"))
        })
        .unwrap_err();
        assert!(captare_upload::is_cancelled(&e));
        assert_eq!(n, 1, "cancelled: no fallbacks");
    }

    #[test]
    fn shortening_uses_the_fallbacks() {
        let mut task = TaskSettings { url_shortener: "is_gd".into(), ..TaskSettings::default() };
        task.fallbacks.url = vec!["v_gd".into()];
        let chain = upload_chain(&Registry::new(vec![]), &Config::default(), &Secrets::default(), &task, DataKind::Url, "is_gd");
        let link = |d: &str| captare_upload::ShortLink { url: "https://s.example/1".into(), uploader: d.into(), handle: captare_upload::remote::handle([("id", Some("7".into()))]) };
        let s = shorten_through(&chain, &|| false, &mut |d, _| if d == "v_gd" { Ok(link(d)) } else { anyhow::bail!("{d} down") }).unwrap();
        // The fallback that made it is kept, with what it needs to manage the link.
        assert_eq!(s, link("v_gd"));
    }

    #[test]
    fn a_picked_destination_is_used_alone() {
        let mut task = TaskSettings { image_destination: "a".into(), ..TaskSettings::default() };
        task.fallbacks.image = vec!["b".into()];
        task.fallbacks.file = vec!["c".into()];
        pick_destination(&mut task, DataKind::Image, "a".into());
        assert_eq!(task.fallbacks.image, ["b"], "unchanged: the fallbacks stay");
        pick_destination(&mut task, DataKind::Image, "private".into());
        assert_eq!(task.image_destination, "private");
        assert!(task.fallbacks.image.is_empty());
        assert_eq!(task.fallbacks.file, ["c"]);
    }

    #[test]
    fn a_file_type_can_have_its_own_destination() {
        let route = |types: &str, d: &str| captare_core::task::TypeRoute { types: types.into(), destination: d.into() };
        let mut task = TaskSettings { image_destination: "a".into(), file_destination: "b".into(), by_type: vec![route("", "x"), route("mp4, *.MOV;.gif", "v"), route("zip", "")], ..TaskSettings::default() };
        let to = |t: &TaskSettings, k, n: &str| destination_of(t, k, n);
        assert_eq!([to(&task, DataKind::File, "a.mov"), to(&task, DataKind::Image, "b.GIF"), to(&task, DataKind::Image, "c.png"), to(&task, DataKind::File, "d.zip"), to(&task, DataKind::File, "mp4")], ["v", "v", "a", "b", "b"]);
        // Turned off stays off, and one chosen for this upload counts.
        task.image_destination.clear();
        assert_eq!(to(&task, DataKind::Image, "b.gif"), "");
        pick_destination(&mut task, DataKind::File, "b".into());
        assert_eq!(to(&task, DataKind::File, "a.mov"), "b");
    }

    #[test]
    fn upload_chain_skips_unknown_and_duplicates() {
        let registry = Registry::new(vec![]);
        let mut task = TaskSettings::default();
        task.fallbacks.text = vec!["paste_rs".into(), "nosuch".into(), "dpaste".into(), "dpaste".into()];
        let chain = upload_chain(&registry, &Config::default(), &Secrets::default(), &task, DataKind::Text, "paste_rs");
        let ids: Vec<&str> = chain.iter().map(|(d, _)| d.as_str()).collect();
        assert_eq!(ids, vec!["paste_rs", "dpaste"]);
    }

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
        // History's filters: text files under Text (big ones too, though sent as files),
        // videos under Videos, the rest under Files.
        let (mp4, zip) = (dir.path().join("v.mp4"), dir.path().join("a.zip"));
        std::fs::write(&mp4, b"x").unwrap();
        std::fs::write(&zip, b"x").unwrap();
        for (f, kind) in [(&txt, EntryKind::Text), (&big, EntryKind::Text), (&mp4, EntryKind::Video), (&zip, EntryKind::File)] {
            assert_eq!(plan_file(f, f).unwrap().entry.kind, kind, "{}", f.display());
        }
        assert!(plan_file(dir.path(), dir.path()).is_err());
    }

    #[test]
    fn records_history_with_limit() {
        // Removes the thumbnails of the entries it removes, which a backup may be packing.
        let _one = crate::backup::tests::ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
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

    #[test]
    fn after_capture_tasks_never_feed_a_watch_folder() {
        use captare_core::config::WatchFolder;
        use captare_core::task::AfterCaptureTask as T;
        let t = tempfile::tempdir().unwrap();
        let mut c = Config::default();
        c.output.screenshots_dir = t.path().join("shots");
        let task = |tasks: Vec<T>| TaskSettings { after_capture: tasks, ..Default::default() };
        let folder = |path: PathBuf, recursive| WatchFolder { path, filter: String::new(), recursive, move_to_screenshots_dir: false, workflow: None };
        c.watch_folders = vec![folder(t.path().join("in"), true)];
        assert!(tasks_fit_files(&c, &task(vec![T::SaveImageToFile])));
        // Screenshots are saved in a folder per month below it.
        c.watch_folders = vec![folder(t.path().to_path_buf(), true)];
        assert!(!tasks_fit_files(&c, &task(vec![T::SaveImageToFile])));
        assert!(!tasks_fit_files(&c, &task(vec![T::SaveThumbnailToFile])));
        assert!(tasks_fit_files(&c, &task(vec![T::AddImageEffects, T::UploadImage])));
        c.watch_folders = vec![folder(t.path().join("shots"), false)];
        assert!(tasks_fit_files(&c, &task(vec![T::SaveImageToFile])));
        assert!(!tasks_fit_files(&c, &TaskSettings { subfolder_template: String::new(), ..task(vec![T::SaveImageToFile]) }));
    }

    #[test]
    fn only_still_pictures_go_through_the_tasks() {
        let t = tempfile::tempdir().unwrap();
        let png = t.path().join("a.png");
        std::fs::write(&png, captare_image::encode::encode_png(&RgbaImage::new(3, 2)).unwrap()).unwrap();
        assert_eq!(still_picture(&png).unwrap().unwrap().dimensions(), (3, 2));
        for (name, data) in [("b.gif", &b"GIF89a"[..]), ("c.txt", b"x"), ("d", b"x")] {
            let p = t.path().join(name);
            std::fs::write(&p, data).unwrap();
            assert!(still_picture(&p).unwrap().is_none(), "{name}");
        }
        std::fs::write(&png, b"not a picture").unwrap();
        assert!(still_picture(&png).is_err());
    }
}
