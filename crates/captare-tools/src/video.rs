//! Video conversion, probing and thumbnail extraction, through Captare's media helper
//! (`captare-media`) and its pure-Rust containers.
//!
//! Security notes: the helper reads only the files named on its command line (never a
//! network address or a playlist), and every input comes after `--`, so a name such as
//! `-i` is never an option.

use std::path::{Path, PathBuf};

use std::sync::atomic::AtomicBool;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use image::{imageops, Rgba, RgbaImage};

use crate::proc;

#[derive(Clone, Debug, PartialEq, Default)]
pub struct ProbeInfo {
    pub duration_secs: f64,
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    pub codec: String,
    pub has_audio: bool,
}

/// Captare's media helper; see [`captare_core::programs::media`].
pub fn media() -> Result<PathBuf> {
    captare_core::programs::media().map_err(anyhow::Error::msg)
}

/// Captare's media helper, which decodes, probes and converts videos, is there.
pub fn media_available() -> bool {
    captare_core::programs::media().is_ok()
}

/// What a video or sound file holds, as `ffmpeg -i` printed it. MP4/MOV and Matroska/WebM
/// are read here ([`captare_media::remux::probe`]); other files (AVI, WMV, MPEG-TS…) by the
/// media helper with the system's own decoders.
pub fn probe(path: &Path) -> Result<ProbeInfo> {
    proc::require_file(path)?;
    let info = match captare_media::remux::probe(path) {
        Ok(p) => ProbeInfo { duration_secs: p.duration_secs, width: p.width, height: p.height, fps: p.fps, codec: p.codec, has_audio: p.has_audio },
        Err(e) if captare_media::remux::can_copy(path) => return Err(e),
        Err(_) => probe_with_helper(path)?,
    };
    log::debug!(
        "{}: {}×{}, {:.2} fps, {:.2} s, {}, {}",
        path.display(),
        info.width,
        info.height,
        info.fps,
        info.duration_secs,
        info.codec,
        if info.has_audio { "with sound" } else { "no sound" }
    );
    Ok(info)
}

/// `captare-media probe`: `key=value` lines.
fn probe_with_helper(path: &Path) -> Result<ProbeInfo> {
    let mut c = proc::tool_command(media()?);
    c.args(["probe", "--"]).arg(std::path::absolute(path)?);
    let out = proc::run(c, None, Duration::from_secs(60), None, None)?;
    if !out.status.success() {
        bail!("{} can't be read: {}", path.display(), out.stderr_tail());
    }
    parse_probe(&String::from_utf8_lossy(&out.stdout)).with_context(|| format!("{} has nothing to play", path.display()))
}

fn parse_probe(text: &str) -> Option<ProbeInfo> {
    let mut info = ProbeInfo::default();
    let mut any = false;
    for (k, v) in text.lines().filter_map(|l| l.split_once('=')) {
        let v = v.trim();
        match k.trim() {
            "duration" => info.duration_secs = v.parse().unwrap_or(0.0),
            "width" => info.width = v.parse().unwrap_or(0),
            "height" => info.height = v.parse().unwrap_or(0),
            "fps" => info.fps = v.parse().unwrap_or(0.0),
            "codec" => info.codec = v.to_string(),
            "audio" => info.has_audio = v == "1",
            _ => continue,
        }
        any = true;
    }
    (any && (info.width > 0 || info.has_audio)).then_some(info)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ConvertPreset {
    Mp4H264,
    Mp4H265,
    WebmVp9,
    WebmAv1,
    Gif,
    Webp,
    Apng,
    Mp3,
    Opus,
    Wav,
}

impl ConvertPreset {
    pub fn all() -> &'static [ConvertPreset] {
        use ConvertPreset::*;
        &[Mp4H264, Mp4H265, WebmVp9, WebmAv1, Gif, Webp, Apng, Mp3, Opus, Wav]
    }

    pub fn name(self) -> &'static str {
        match self {
            ConvertPreset::Mp4H264 => "MP4 (H.264)",
            ConvertPreset::Mp4H265 => "MP4 (H.265/HEVC)",
            ConvertPreset::WebmVp9 => "WebM (VP9)",
            ConvertPreset::WebmAv1 => "WebM (AV1)",
            ConvertPreset::Gif => "GIF",
            ConvertPreset::Webp => "Animated WebP",
            ConvertPreset::Apng => "Animated PNG",
            ConvertPreset::Mp3 => "MP3 (Audio)",
            ConvertPreset::Opus => "Opus (Audio)",
            ConvertPreset::Wav => "WAV (Audio)",
        }
    }

    pub fn extension(self) -> &'static str {
        match self {
            ConvertPreset::Mp4H264 | ConvertPreset::Mp4H265 => "mp4",
            ConvertPreset::WebmVp9 | ConvertPreset::WebmAv1 => "webm",
            ConvertPreset::Gif => "gif",
            ConvertPreset::Webp => "webp",
            ConvertPreset::Apng => "apng",
            ConvertPreset::Mp3 => "mp3",
            ConvertPreset::Opus => "opus",
            ConvertPreset::Wav => "wav",
        }
    }

    /// Whether [`ConvertOptions::quality`] changes anything.
    pub fn has_quality(self) -> bool {
        use ConvertPreset::*;
        matches!(self, Mp4H264 | Mp4H265 | WebmVp9 | WebmAv1 | Webp)
    }

    pub fn is_audio(self) -> bool {
        matches!(self, ConvertPreset::Mp3 | ConvertPreset::Opus | ConvertPreset::Wav)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ConvertOptions {
    pub preset: ConvertPreset,
    /// CRF-like quality, 0 (best) - 51 (worst).
    pub quality: u32,
    pub fps: Option<u32>,
    pub width: Option<u32>,
    pub start_secs: Option<f64>,
    pub end_secs: Option<f64>,
    /// Try VA-API hardware encoding for H.264/H.265 (falls back to software).
    pub hardware: bool,
}

impl Default for ConvertOptions {
    fn default() -> Self {
        Self { preset: ConvertPreset::Mp4H264, quality: 23, fps: None, width: None, start_secs: None, end_secs: None, hardware: false }
    }
}

impl ConvertPreset {
    /// The helper's `--preset` name.
    fn helper_name(self) -> &'static str {
        match self {
            ConvertPreset::Mp4H264 => "mp4-h264",
            ConvertPreset::Mp4H265 => "mp4-h265",
            ConvertPreset::WebmVp9 => "webm-vp9",
            ConvertPreset::WebmAv1 => "webm-av1",
            ConvertPreset::Gif => "gif",
            ConvertPreset::Webp => "webp",
            ConvertPreset::Apng => "apng",
            ConvertPreset::Mp3 => "mp3",
            ConvertPreset::Opus => "opus",
            ConvertPreset::Wav => "wav",
        }
    }
}

/// `captare-media convert`'s arguments, which make what ffmpeg made with Captare's
/// arguments for each preset (x264/x265 `medium` at the quality as CRF, VP9 `good` at
/// cpu-used 2 and CRF quality + 8, SVT-AV1 preset 8 at CRF quality + 10, AAC 160k / Opus
/// 128k, the two-pass palette GIF...). Public for testing.
pub fn build_convert_args(input: &Path, output: &Path, o: &ConvertOptions) -> Vec<std::ffi::OsString> {
    let mut a: Vec<std::ffi::OsString> = vec!["convert".into(), "--preset".into(), o.preset.helper_name().into(), "--quality".into(), o.quality.min(51).to_string().into()];
    let mut opt = |name: &str, v: String| {
        a.push(format!("--{name}").into());
        a.push(v.into());
    };
    if let Some(f) = o.fps.filter(|f| *f > 0 && *f <= 240) {
        opt("fps", f.to_string());
    }
    if let Some(w) = o.width.filter(|w| *w >= 16 && *w <= 16384) {
        opt("width", w.to_string());
    }
    if let Some(s) = o.start_secs.filter(|s| *s > 0.0) {
        opt("start", format!("{s:.3}"));
    }
    if let Some(e) = o.end_secs.filter(|e| *e > o.start_secs.unwrap_or(0.0).max(0.0)) {
        opt("end", format!("{e:.3}"));
    }
    a.push("--output".into());
    a.push(output.as_os_str().to_owned());
    // `--` first: a name starting with `-` is never an option.
    a.push("--".into());
    a.push(input.as_os_str().to_owned());
    a
}

/// Convert `input` to `output`. `progress` receives 0.0-1.0.
pub fn convert(input: &Path, output: &Path, opts: &ConvertOptions, progress: &dyn Fn(f32), cancel: &AtomicBool) -> Result<()> {
    let started = std::time::Instant::now();
    proc::require_file(input)?;
    let parent = output.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    if !parent.is_dir() {
        bail!("output directory {} does not exist", parent.display());
    }
    if output.canonicalize().ok() == input.canonicalize().ok() {
        bail!("output must differ from input");
    }
    let total = {
        let d = probe(input).map(|p| p.duration_secs).unwrap_or_else(|e| {
            log::warn!("{}: its length is unknown, so there is no progress: {e:#}", input.display());
            0.0
        });
        let start = opts.start_secs.unwrap_or(0.0).max(0.0);
        let end = opts.end_secs.filter(|e| *e > start).unwrap_or(d);
        (end - start).max(0.0)
    };
    let helper = media()?;
    log::info!("converting {} to {} ({:?})", input.display(), output.display(), opts.preset);
    if opts.hardware {
        log::debug!("converting without the graphics card: the conversions are made in software");
    }
    let (input, output) = (std::path::absolute(input)?, std::path::absolute(output)?);
    let mut c = proc::tool_command(&helper);
    c.args(build_convert_args(&input, &output, opts));
    // The helper prints progress as ffmpeg's `-progress pipe:1` did.
    let cb = |line: &str| {
        if let Some(v) = line.strip_prefix("out_time_us=") {
            if let (Ok(us), true) = (v.trim().parse::<f64>(), total > 0.0) {
                progress(((us / 1e6) / total).clamp(0.0, 1.0) as f32);
            }
        } else if line == "progress=end" {
            progress(1.0);
        }
    };
    let out = proc::run(c, None, Duration::from_secs(6 * 3600), Some(cancel), Some(&cb))?;
    if !out.status.success() {
        let _ = std::fs::remove_file(&output);
        bail!("the conversion failed: {}", out.stderr_tail());
    }
    log::info!("converted to {}: {} bytes ({} ms)", output.display(), std::fs::metadata(&output).map(|m| m.len()).unwrap_or(0), started.elapsed().as_millis());
    progress(1.0);
    Ok(())
}

#[derive(Clone, Debug, PartialEq)]
pub struct ThumbnailOptions {
    pub count: u32,
    /// Width of each frame (height keeps the aspect ratio).
    pub width: u32,
    /// A random moment within each part of the video instead of its middle.
    pub random: bool,
}

impl Default for ThumbnailOptions {
    fn default() -> Self {
        Self { count: 9, width: 512, random: false }
    }
}

/// How [`contact_sheet`] arranges its frames.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SheetLook {
    pub columns: u32,
    pub padding: u32,
    pub spacing: u32,
    pub background: [u8; 4],
    /// Above the frames, cut to the sheet's width.
    pub header: Option<RgbaImage>,
    pub shadow: bool,
    pub border: bool,
}

/// The seconds to take `count` frames at: one in each equal part of `dur`.
fn moments(count: u32, dur: f64, at: impl Fn(u32) -> f64) -> Vec<f64> {
    (0..count).map(|i| dur * (i as f64 + at(i).clamp(0.0, 1.0)) / count as f64).collect()
}

/// 0 to 1, another one in every run.
fn chance(i: u32) -> f64 {
    use std::hash::BuildHasher;
    (std::hash::RandomState::new().hash_one(i) >> 11) as f64 / (1u64 << 53) as f64
}

/// Extract `count` evenly spaced frames, returned with their timestamps (seconds).
pub fn extract_frames(input: &Path, opts: &ThumbnailOptions) -> Result<Vec<(f64, RgbaImage)>> {
    extract_frames_with(input, opts, &|_| {}, &AtomicBool::new(false))
}

/// [`extract_frames`] with `progress` (0.0-1.0) after each frame; stops with an error
/// once `cancel` is set.
pub fn extract_frames_with(input: &Path, opts: &ThumbnailOptions, progress: &dyn Fn(f32), cancel: &AtomicBool) -> Result<Vec<(f64, RgbaImage)>> {
    let info = probe(input)?;
    if info.width == 0 {
        bail!("{} has no video stream", input.display());
    }
    let count = opts.count.clamp(1, 100);
    let width = opts.width.clamp(16, 7680);
    proc::require_file(input)?;
    media()?;
    let dur = info.duration_secs.max(0.0);
    let mut frames = Vec::with_capacity(count as usize);
    let mut times = moments(count, dur, |i| if opts.random { chance(i) } else { 0.5 });
    if dur > 0.0 {
        // Only used when there is nothing else: the pictures can end long before the sound.
        times.push(0.0);
    }
    for (i, t) in times.into_iter().enumerate() {
        if i == count as usize && !frames.is_empty() {
            break;
        }
        if cancel.load(std::sync::atomic::Ordering::Relaxed) {
            bail!("cancelled");
        }
        let got = picture_at(input, t, width, Some(cancel));
        if cancel.load(std::sync::atomic::Ordering::Relaxed) {
            bail!("cancelled");
        }
        progress(((i + 1) as f32 / count as f32).min(1.0));
        match got {
            Ok(img) => frames.push((t, img)),
            Err(e) => log::warn!("frame at {t:.2}s failed: {e:#}"),
        }
    }
    if frames.is_empty() {
        bail!("could not extract any frames");
    }
    log::debug!("{} of {count} frames taken from {}", frames.len(), input.display());
    Ok(frames)
}

/// One picture of `input` at second `t` (the first at or after it), `width` wide with an
/// even height keeping the aspect ratio, as ffmpeg's `-ss T -frames:v 1 -vf
/// scale=W:-2:flags=bicubic` gave it.
pub fn picture_at(input: &Path, t: f64, width: u32, cancel: Option<&AtomicBool>) -> Result<RgbaImage> {
    proc::require_file(input)?;
    let mut c = proc::tool_command(media()?);
    c.args(["picture", "--at", &format!("{:.3}", t.max(0.0)), "--width", &width.clamp(16, 7680).to_string(), "--"]).arg(std::path::absolute(input)?);
    let out = proc::run(c, None, Duration::from_secs(60), cancel, None)?;
    match (out.status.success(), picture(&out.stdout)) {
        (true, Some(img)) => Ok(img),
        _ => bail!("no picture at {t:.2} s: {}", out.stderr_tail()),
    }
}

/// `captare-media picture`'s output: width and height (u32 LE), then the RGBA pixels.
fn picture(out: &[u8]) -> Option<RgbaImage> {
    let (head, px) = out.split_at_checked(8)?;
    let w = u32::from_le_bytes(head[..4].try_into().ok()?);
    let h = u32::from_le_bytes(head[4..].try_into().ok()?);
    if w == 0 || h == 0 || w > 16_384 || h > 16_384 {
        return None;
    }
    RgbaImage::from_raw(w, h, px.to_vec())
}

/// Arrange frames into a grid. An error when the sheet would be larger than a picture can be.
pub fn contact_sheet(frames: &[(f64, RgbaImage)], look: &SheetLook) -> Result<RgbaImage> {
    let background = Rgba(look.background);
    if frames.is_empty() {
        return Ok(RgbaImage::from_pixel(1, 1, background));
    }
    let cols = look.columns.clamp(1, frames.len() as u32);
    let rows = (frames.len() as u32).div_ceil(cols);
    let cw = frames.iter().map(|f| f.1.width()).max().unwrap_or(1);
    let ch = frames.iter().map(|f| f.1.height()).max().unwrap_or(1);
    let (pad, gap) = (look.padding, look.spacing);
    let top = pad + look.header.as_ref().map_or(0, |h| h.height() + pad.max(4));
    let side = |n: u32, one: u32, more: u32| n as u64 * one as u64 + (n as u64 - 1) * gap as u64 + more as u64;
    let (w, h) = (side(cols, cw, 2 * pad), side(rows, ch, top + pad));
    if w > 32_768 || h > 32_768 || w * h > 1 << 29 {
        bail!("the sheet would be too large: {w}×{h}; use fewer or smaller pictures");
    }
    let mut sheet = RgbaImage::from_pixel(w as u32, h as u32, background);
    if let Some(head) = &look.header {
        let fits = imageops::crop_imm(head, 0, 0, head.width().min(w as u32 - pad.min(w as u32)), head.height()).to_image();
        imageops::overlay(&mut sheet, &fits, pad as i64, pad as i64);
    }
    for (i, (_, img)) in frames.iter().enumerate() {
        let (c, r) = (i as u32 % cols, i as u32 / cols);
        let x = (pad + c * (cw + gap) + (cw - img.width()) / 2) as i64;
        let y = (top + r * (ch + gap) + (ch - img.height()) / 2) as i64;
        if look.shadow {
            imageops::overlay(&mut sheet, &RgbaImage::from_pixel(img.width(), img.height(), Rgba([0, 0, 0, 110])), x + 3, y + 3);
        }
        imageops::overlay(&mut sheet, img, x, y);
        if look.border {
            let (x, y) = (x as u32, y as u32);
            for (px, py, _) in img.enumerate_pixels().filter(|(px, py, _)| *px == 0 || *py == 0 || *px + 1 == img.width() || *py + 1 == img.height()) {
                sheet.put_pixel(x + px, y + py, Rgba([0, 0, 0, 255]));
            }
        }
    }
    Ok(sheet)
}

/// Format seconds as `H:MM:SS` / `M:SS`.
pub fn format_timestamp(secs: f64) -> String {
    let s = secs.max(0.0) as u64;
    if s >= 3600 { format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60) } else { format!("{}:{:02}", s / 60, s % 60) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// A reference ffmpeg to make test files with (`CAPTARE_REF_FFMPEG`); Captare itself has none.
    fn ref_ffmpeg() -> Option<PathBuf> {
        std::env::var_os("CAPTARE_REF_FFMPEG").map(PathBuf::from).filter(|p| p.is_file())
    }

    /// A test video, when there is a reference ffmpeg to make it and the media helper to read it.
    fn scratch() -> Option<PathBuf> {
        let Some(ff) = ref_ffmpeg().filter(|_| media_available()) else {
            eprintln!("no reference ffmpeg or no captare-media, skipping");
            return None;
        };
        let d = tempfile::tempdir().unwrap().keep();
        let vid = d.join("test video -i.mp4");
        let st = std::process::Command::new(ff)
            .args(["-hide_banner", "-v", "error", "-f", "lavfi", "-i", "testsrc=duration=2:size=320x240:rate=25", "-f", "lavfi", "-i", "sine=duration=2", "-c:v", "libx264", "-pix_fmt", "yuv420p", "-c:a", "aac", "-shortest"])
            .arg(&vid)
            .status()
            .unwrap();
        assert!(st.success());
        Some(vid)
    }

    #[test]
    fn a_sheet_is_laid_out() {
        let red = Rgba([255, 0, 0, 255]);
        let frames = vec![(0.0, RgbaImage::from_pixel(20, 10, red)); 3];
        let look = SheetLook { columns: 2, padding: 5, spacing: 3, background: [255; 4], ..Default::default() };
        let s = contact_sheet(&frames, &look).unwrap();
        assert_eq!(s.dimensions(), (53, 33));
        assert_eq!((s.get_pixel(5, 5), s.get_pixel(26, 5), s.get_pixel(28, 5)), (&red, &Rgba([255; 4]), &red));
        let s = contact_sheet(&frames, &SheetLook { header: Some(RgbaImage::from_pixel(200, 12, Rgba([0, 0, 255, 255]))), shadow: true, border: true, ..look.clone() }).unwrap();
        assert_eq!(s.dimensions(), (53, 50));
        assert_eq!(s.get_pixel(6, 6).0, [0, 0, 255, 255]);
        assert_eq!((s.get_pixel(5, 22).0, s.get_pixel(6, 23)), ([0, 0, 0, 255], &red));
        assert!(contact_sheet(&vec![(0.0, RgbaImage::new(4000, 10)); 10], &SheetLook { columns: 10, ..look }).is_err());
        let t = moments(4, 8.0, |i| if i == 0 { 0.0 } else { 0.5 });
        assert_eq!(t, [0.0, 3.0, 5.0, 7.0]);
        assert!((0..50).all(|i| (0.0..1.0).contains(&chance(i))));
    }

    #[test]
    fn args_are_safe() {
        let o = ConvertOptions { preset: ConvertPreset::Gif, fps: Some(10), width: Some(320), start_secs: Some(1.5), end_secs: Some(1.0), ..Default::default() };
        let a: Vec<String> = build_convert_args(Path::new("/x/-y.mp4"), Path::new("/o.gif"), &o).iter().map(|a| a.to_string_lossy().into_owned()).collect();
        // The input comes after `--`, so `-y.mp4` is never an option; an end before the start is left out.
        assert_eq!(a, ["convert", "--preset", "gif", "--quality", "23", "--fps", "10", "--width", "320", "--start", "1.500", "--output", "/o.gif", "--", "/x/-y.mp4"]);
    }

    #[test]
    fn live_probe_convert_frames() {
        let Some(vid) = scratch() else { return };
        let info = probe(&vid).unwrap();
        assert_eq!((info.width, info.height), (320, 240));
        assert!((info.duration_secs - 2.0).abs() < 0.2, "{}", info.duration_secs);
        assert!((info.fps - 25.0).abs() < 0.1);
        assert!(info.has_audio);
        assert_eq!(info.codec, "h264");

        let cancel = AtomicBool::new(false);
        for preset in [ConvertPreset::Gif, ConvertPreset::WebmVp9, ConvertPreset::Opus] {
            let out = vid.with_file_name(format!("out.{}", preset.extension()));
            let last = Mutex::new(0.0f32);
            let o = ConvertOptions { preset, fps: Some(10), width: Some(160), quality: 30, ..Default::default() };
            convert(&vid, &out, &o, &|p| *last.lock().unwrap() = p, &cancel).unwrap();
            assert!(std::fs::metadata(&out).unwrap().len() > 100);
            assert_eq!(*last.lock().unwrap(), 1.0);
        }

        let last = Mutex::new(0.0f32);
        let frames = extract_frames_with(&vid, &ThumbnailOptions { count: 4, width: 100, ..Default::default() }, &|p| *last.lock().unwrap() = p, &cancel).unwrap();
        assert_eq!(*last.lock().unwrap(), 1.0);
        assert_eq!(frames.len(), 4);
        assert_eq!(frames[0].1.width(), 100);
        let sheet = contact_sheet(&frames, &SheetLook { columns: 2, padding: 4, spacing: 4, background: [0, 0, 0, 255], ..Default::default() }).unwrap();
        assert_eq!(sheet.width(), 2 * 100 + 3 * 4);

        cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        let out = vid.with_file_name("cancel.mp4");
        assert!(convert(&vid, &out, &ConvertOptions::default(), &|_| {}, &cancel).is_err());
        assert!(extract_frames_with(&vid, &ThumbnailOptions { count: 4, width: 100, ..Default::default() }, &|_| {}, &cancel).is_err());
        let _ = std::fs::remove_dir_all(vid.parent().unwrap());
    }

    /// One picture a second long under four seconds of sound: its middle has no picture.
    #[test]
    fn a_thumbnail_when_the_pictures_end_early() {
        let Some(vid) = scratch() else { return };
        let v = vid.with_file_name("long-sound.mkv");
        let mut c = proc::tool_command(ref_ffmpeg().unwrap());
        c.args(["-v", "error", "-y", "-f", "lavfi", "-i", "testsrc=size=64x64:rate=5:duration=1", "-f", "lavfi", "-i", "sine=duration=4", "-c:v", "libx264", "-pix_fmt", "yuv420p", "-c:a", "aac"]).arg(&v);
        assert!(c.status().unwrap().success());
        let one = ThumbnailOptions { count: 1, width: 64, ..Default::default() };
        assert_eq!(extract_frames(&v, &one).unwrap().len(), 1);
        let _ = std::fs::remove_dir_all(vid.parent().unwrap());
    }

    #[test]
    fn reads_the_helpers_probe() {
        let i = parse_probe("duration=3723.5\nwidth=1920\nheight=1080\nfps=29.97\ncodec=wmv3\naudio=1\n").unwrap();
        assert_eq!((i.width, i.height, i.codec.as_str(), i.has_audio), (1920, 1080, "wmv3", true));
        assert!((i.duration_secs - 3723.5).abs() < 1e-6 && (i.fps - 29.97).abs() < 1e-6, "{i:?}");
        let i = parse_probe("duration=0\ncodec=mp3\naudio=1\n").unwrap();
        assert_eq!((i.width, i.codec.as_str(), i.has_audio), (0, "mp3", true));
        assert!(parse_probe("").is_none() && parse_probe("width=0\naudio=0\n").is_none());
    }

    #[test]
    fn duration_missing_in_the_header() {
        let Some(ff) = ref_ffmpeg() else { return eprintln!("no reference ffmpeg, skipping") };
        // Written to a pipe, as browsers do: the duration can't be filled in at the end.
        let mut c = proc::tool_command(ff);
        c.args(["-v", "error", "-f", "lavfi", "-i", "testsrc=duration=3:size=64x48:rate=10", "-c:v", "mpeg4", "-f", "matroska", "pipe:1"]);
        let video = proc::run(c, None, Duration::from_secs(30), None, None).unwrap().stdout;
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("recorded.mkv");
        std::fs::write(&f, video).unwrap();
        let d = probe(&f).unwrap().duration_secs;
        assert!((d - 3.0).abs() < 0.2, "{d}");
    }

    #[test]
    fn timestamps() {
        assert_eq!(format_timestamp(65.4), "1:05");
        assert_eq!(format_timestamp(3725.0), "1:02:05");
    }
}
