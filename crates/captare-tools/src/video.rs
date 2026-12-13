//! Video conversion, probing and thumbnail extraction via `ffmpeg`.
//!
//! Security notes: inputs/outputs are passed with the `file:` protocol prefix so names
//! such as `-i`, `concat:…` or `http://…` are never interpreted as options or other
//! protocols, and `-protocol_whitelist file,pipe` blocks network access from crafted
//! playlists.

use std::path::{Path, PathBuf};

use std::sync::atomic::AtomicBool;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use image::{imageops, Rgba, RgbaImage};

use crate::proc;

pub fn ffmpeg_available() -> bool {
    proc::has("ffmpeg")
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct ProbeInfo {
    pub duration_secs: f64,
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    pub codec: String,
    pub has_audio: bool,
}

/// `file:` + the absolute path, so a name like `concat:x` or `-y` is never read as a
/// protocol or an option. Errors on a path that is not valid UTF-8 rather than mangling it.
pub fn file_arg(p: &Path) -> Result<String> {
    let abs = if p.is_absolute() { p.to_path_buf() } else { std::env::current_dir()?.join(p) };
    let s = abs.to_str().context("path is not valid UTF-8")?;
    Ok(format!("file:{s}"))
}

fn input_arg(p: &Path) -> Result<String> {
    proc::require_file(p)?;
    file_arg(&p.canonicalize()?)
}

/// The ffmpeg to run; see [`captare_core::programs::ffmpeg`].
pub fn ffmpeg() -> Result<PathBuf> {
    captare_core::programs::ffmpeg().map_err(anyhow::Error::msg)
}

#[cfg(test)]
fn parse_rate(s: &str) -> f64 {
    match s.split_once('/') {
        Some((n, d)) => {
            let (n, d) = (n.parse::<f64>().unwrap_or(0.0), d.parse::<f64>().unwrap_or(0.0));
            if d > 0.0 { n / d } else { 0.0 }
        }
        None => s.parse().unwrap_or(0.0),
    }
}

pub fn probe(path: &Path) -> Result<ProbeInfo> {
    let input = input_arg(path)?;
    // Captare's own copy is ffmpeg alone, without ffprobe.
    let info = probe_with_ffmpeg(&ffmpeg()?, &input)?;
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

/// What `ffmpeg -i` prints about a file.
fn probe_with_ffmpeg(ffmpeg: &Path, input: &str) -> Result<ProbeInfo> {
    let mut c = proc::tool_command(ffmpeg);
    c.args(["-hide_banner", "-nostdin", "-protocol_whitelist", "file,pipe", "-i", input]);
    // It exits with an error, as there is no output file: only the summary matters.
    let out = proc::run(c, None, Duration::from_secs(30), None, None)?;
    let mut info = parse_summary(&String::from_utf8_lossy(&out.stderr)).ok_or_else(|| anyhow::anyhow!("ffmpeg failed: {}", out.stderr_tail()))?;
    if info.duration_secs <= 0.0 {
        match measure_duration(ffmpeg, input) {
            Ok(d) => info.duration_secs = d,
            Err(e) => log::debug!("the duration can't be measured: {e:#}"),
        }
    }
    Ok(info)
}

/// The duration of a file whose header has none (a browser's recordings): read through it,
/// without decoding, and see where it ends.
fn measure_duration(ffmpeg: &Path, input: &str) -> Result<f64> {
    let mut c = proc::tool_command(ffmpeg);
    c.args(["-hide_banner", "-nostdin", "-v", "error", "-protocol_whitelist", "file,pipe", "-i", input]);
    c.args(["-map", "0:v?", "-map", "0:a?", "-c", "copy", "-progress", "pipe:1", "-f", "null", "-"]);
    let out = proc::run(c, None, Duration::from_secs(120), None, None)?;
    last_time(&String::from_utf8_lossy(&out.stdout)).ok_or_else(|| anyhow::anyhow!("ffmpeg failed: {}", out.stderr_tail()))
}

/// The last position in what `-progress` prints, in seconds.
fn last_time(progress: &str) -> Option<f64> {
    let us = progress.lines().rev().find_map(|l| l.trim().strip_prefix("out_time_us=")?.parse::<f64>().ok())?;
    (us > 0.0).then_some(us / 1e6)
}

/// Read ffmpeg's summary of its input; `None` when it lists no stream. The size is the one
/// ffmpeg's pictures have: phones store upright videos lying down, with a rotation.
fn parse_summary(text: &str) -> Option<ProbeInfo> {
    let mut info = ProbeInfo::default();
    let (mut video, mut audio, mut turned) = (false, false, false);
    for line in text.lines().map(str::trim) {
        if let Some(d) = line.strip_prefix("Duration: ") {
            let hms: Vec<f64> = d.split(',').next().unwrap_or("").split(':').filter_map(|p| p.trim().parse().ok()).collect();
            if let [h, m, s] = hms[..] {
                info.duration_secs = h * 3600.0 + m * 60.0 + s;
            }
        } else if let Some((_, r)) = line.split_once(" rotation of ").filter(|(what, _)| video && !turned && matches!(*what, "displaymatrix:" | "Display Matrix:")) {
            turned = true;
            let degrees: f64 = r.split(' ').next().and_then(|d| d.parse().ok()).unwrap_or(0.0);
            if (degrees.abs() % 180.0 - 90.0).abs() < 1.0 {
                (info.width, info.height) = (info.height, info.width);
            }
        } else if line.starts_with("Stream #") {
            if let Some((_, v)) = line.split_once(" Video: ").filter(|_| !video) {
                video = true;
                info.codec = v.split([' ', ',']).next().unwrap_or("").to_string();
                for part in split_fields(v) {
                    let size = part.split(' ').next().unwrap_or("").split_once('x').and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?)));
                    if let Some((w, h)) = size.filter(|_| info.width == 0) {
                        (info.width, info.height) = (w, h);
                    }
                    if let Some(f) = part.strip_suffix(" fps") {
                        info.fps = f.parse().unwrap_or(0.0);
                    } else if let Some(f) = part.strip_suffix(" tbr").filter(|_| info.fps == 0.0) {
                        info.fps = f.parse().unwrap_or(0.0);
                    }
                }
            } else if let Some((_, a)) = line.split_once(" Audio: ") {
                if !video && !audio {
                    info.codec = a.split([' ', ',']).next().unwrap_or("").to_string();
                }
                audio = true;
            }
        }
    }
    info.has_audio = audio;
    (video || audio).then_some(info)
}

/// `s` split at its commas, except those in parentheses ("yuv420p(tv, bt709)").
fn split_fields(s: &str) -> Vec<&str> {
    let (mut out, mut depth, mut from) = (Vec::new(), 0i32, 0);
    for (i, c) in s.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => depth -= 1,
            ',' if depth <= 0 => {
                out.push(s[from..i].trim());
                from = i + 1;
            }
            _ => {}
        }
    }
    out.push(s[from..].trim());
    out
}

/// What ffprobe says, to check [`parse_summary`] against.
#[cfg(test)]
fn probe_with_ffprobe(ffprobe: &Path, input: &str) -> Result<ProbeInfo> {
    let mut c = proc::tool_command(ffprobe);
    c.args(["-v", "error", "-protocol_whitelist", "file,pipe", "-of", "json", "-show_format", "-show_streams"]);
    c.arg(input);
    let out = proc::run(c, None, Duration::from_secs(30), None, None)?;
    if !out.status.success() {
        bail!("ffprobe failed: {}", out.stderr_tail());
    }
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).context("ffprobe returned invalid JSON")?;
    let mut info = ProbeInfo::default();
    let streams = v["streams"].as_array().cloned().unwrap_or_default();
    if let Some(vs) = streams.iter().find(|s| s["codec_type"] == "video") {
        info.width = vs["width"].as_u64().unwrap_or(0) as u32;
        info.height = vs["height"].as_u64().unwrap_or(0) as u32;
        info.codec = vs["codec_name"].as_str().unwrap_or("").to_string();
        info.fps = parse_rate(vs["avg_frame_rate"].as_str().unwrap_or("0/0"));
        if info.fps == 0.0 {
            info.fps = parse_rate(vs["r_frame_rate"].as_str().unwrap_or("0/0"));
        }
    } else if let Some(a) = streams.iter().find(|s| s["codec_type"] == "audio") {
        info.codec = a["codec_name"].as_str().unwrap_or("").to_string();
    }
    info.has_audio = streams.iter().any(|s| s["codec_type"] == "audio");
    info.duration_secs = v["format"]["duration"]
        .as_str()
        .and_then(|d| d.parse().ok())
        .unwrap_or(0.0);
    Ok(info)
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

fn vaapi_device() -> Option<PathBuf> {
    (128..136).map(|i| PathBuf::from(format!("/dev/dri/renderD{i}"))).find(|p| p.exists())
}

/// An ffmpeg filter that trims an odd width or height down to even (no change otherwise),
/// for encoders that need even sizes.
pub const EVEN_SIZE: &str = "scale=trunc(iw/2)*2:trunc(ih/2)*2";

/// Build the ffmpeg argv (excluding the program) for a conversion. Public for testing.
pub fn build_convert_args(input: &str, output: &str, o: &ConvertOptions, hw: Option<&Path>) -> Vec<String> {
    let q = o.quality.min(51);
    let mut a: Vec<String> = ["-hide_banner", "-nostdin", "-y", "-v", "error", "-nostats", "-progress", "pipe:1", "-protocol_whitelist", "file,pipe"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    if let Some(dev) = hw {
        a.extend(["-vaapi_device".into(), dev.to_string_lossy().into_owned()]);
    }
    if let Some(s) = o.start_secs.filter(|s| *s > 0.0) {
        a.extend(["-ss".into(), format!("{s:.3}")]);
    }
    a.extend(["-i".into(), input.to_string()]);
    if let Some(e) = o.end_secs {
        let start = o.start_secs.unwrap_or(0.0).max(0.0);
        if e > start {
            a.extend(["-t".into(), format!("{:.3}", e - start)]);
        }
    }
    let mut vf: Vec<String> = Vec::new();
    if let Some(f) = o.fps.filter(|f| *f > 0 && *f <= 240) {
        vf.push(format!("fps={f}"));
    }
    // The MP4 and WebM encoders store colour at half size (yuv420p / nv12), so they reject
    // an odd width or height: keep both even. A region capture is often an odd size.
    let even = matches!(o.preset, ConvertPreset::Mp4H264 | ConvertPreset::Mp4H265 | ConvertPreset::WebmVp9 | ConvertPreset::WebmAv1);
    match o.width.filter(|w| *w >= 16 && *w <= 16384) {
        Some(w) => vf.push(format!("scale={}:-2:flags=lanczos", if even { w & !1 } else { w })),
        None if even => vf.push(EVEN_SIZE.into()),
        None => {}
    }
    let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
    match o.preset {
        ConvertPreset::Mp4H264 | ConvertPreset::Mp4H265 => {
            let h265 = o.preset == ConvertPreset::Mp4H265;
            if hw.is_some() {
                vf.push("format=nv12".into());
                vf.push("hwupload".into());
                a.extend(["-vf".into(), vf.join(",")]);
                a.extend(s(&["-c:v", if h265 { "hevc_vaapi" } else { "h264_vaapi" }, "-qp"]));
                a.push(q.to_string());
            } else {
                if !vf.is_empty() {
                    a.extend(["-vf".into(), vf.join(",")]);
                }
                a.extend(s(&["-c:v", if h265 { "libx265" } else { "libx264" }, "-preset", "medium", "-crf"]));
                a.push(q.to_string());
                a.extend(s(&["-pix_fmt", "yuv420p"]));
            }
            if h265 {
                a.extend(s(&["-tag:v", "hvc1"]));
            }
            a.extend(s(&["-c:a", "aac", "-b:a", "160k", "-movflags", "+faststart"]));
        }
        ConvertPreset::WebmVp9 | ConvertPreset::WebmAv1 => {
            if !vf.is_empty() {
                a.extend(["-vf".into(), vf.join(",")]);
            }
            if o.preset == ConvertPreset::WebmVp9 {
                a.extend(s(&["-c:v", "libvpx-vp9", "-b:v", "0", "-row-mt", "1", "-deadline", "good", "-cpu-used", "2", "-crf"]));
                a.push((q + 8).min(63).to_string());
            } else {
                a.extend(s(&["-c:v", "libsvtav1", "-preset", "8", "-crf"]));
                a.push((q + 10).min(63).to_string());
            }
            a.extend(s(&["-pix_fmt", "yuv420p", "-c:a", "libopus", "-b:a", "128k"]));
        }
        ConvertPreset::Gif => {
            let pre = if vf.is_empty() { String::new() } else { format!("{},", vf.join(",")) };
            a.extend([
                "-filter_complex".into(),
                format!("[0:v]{pre}split[a][b];[a]palettegen=stats_mode=diff[p];[b][p]paletteuse=dither=bayer:bayer_scale=5:diff_mode=rectangle"),
            ]);
            a.extend(s(&["-an", "-loop", "0", "-f", "gif"]));
        }
        ConvertPreset::Webp => {
            if !vf.is_empty() {
                a.extend(["-vf".into(), vf.join(",")]);
            }
            let wq = (100.0 - q as f32 * 1.4).clamp(10.0, 100.0) as u32;
            a.extend(s(&["-an", "-c:v", "libwebp_anim", "-loop", "0", "-q:v"]));
            a.push(wq.to_string());
            a.extend(s(&["-f", "webp"]));
        }
        ConvertPreset::Apng => {
            if !vf.is_empty() {
                a.extend(["-vf".into(), vf.join(",")]);
            }
            a.extend(s(&["-an", "-plays", "0", "-f", "apng"]));
        }
        ConvertPreset::Mp3 => a.extend(s(&["-vn", "-c:a", "libmp3lame", "-q:a", "2", "-f", "mp3"])),
        ConvertPreset::Opus => a.extend(s(&["-vn", "-c:a", "libopus", "-b:a", "128k", "-f", "opus"])),
        ConvertPreset::Wav => a.extend(s(&["-vn", "-c:a", "pcm_s16le", "-f", "wav"])),
    }
    a.push(output.to_string());
    a
}

/// The same conversion with libaom, for an ffmpeg built without SVT-AV1 (the smaller
/// builds, like the one in Captare's Windows installers).
fn with_libaom(mut args: Vec<String>) -> Vec<String> {
    if let Some(i) = args.iter().position(|a| a == "libsvtav1") {
        args[i] = "libaom-av1".into();
        if let Some(p) = args.iter().position(|a| a == "-preset") {
            args.splice(p..p + 2, ["-cpu-used", "6", "-row-mt", "1", "-b:v", "0"].map(String::from));
        }
    }
    args
}

/// Convert `input` to `output`. `progress` receives 0.0-1.0.
pub fn convert(input: &Path, output: &Path, opts: &ConvertOptions, progress: &dyn Fn(f32), cancel: &AtomicBool) -> Result<()> {
    let started = std::time::Instant::now();
    let in_arg = input_arg(input)?;
    let parent = output.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    if !parent.is_dir() {
        bail!("output directory {} does not exist", parent.display());
    }
    if output.canonicalize().ok() == input.canonicalize().ok() {
        bail!("output must differ from input");
    }
    let out_arg = file_arg(output)?;
    let total = {
        let d = probe(input).map(|p| p.duration_secs).unwrap_or_else(|e| {
            log::warn!("{}: its length is unknown, so there is no progress: {e:#}", input.display());
            0.0
        });
        let start = opts.start_secs.unwrap_or(0.0).max(0.0);
        let end = opts.end_secs.filter(|e| *e > start).unwrap_or(d);
        (end - start).max(0.0)
    };
    let ffmpeg = ffmpeg()?;
    let hw = if opts.hardware && matches!(opts.preset, ConvertPreset::Mp4H264 | ConvertPreset::Mp4H265) { vaapi_device() } else { None };
    log::info!("converting {} to {} ({:?})", input.display(), output.display(), opts.preset);
    if opts.hardware {
        match &hw {
            Some(d) => log::debug!("converting with the graphics card ({})", d.display()),
            None => log::debug!("converting without the graphics card: not for this format, or no VA-API device"),
        }
    }

    let attempt = |hw: Option<&Path>, aom: bool| -> Result<proc::Output> {
        let mut c = proc::tool_command(&ffmpeg);
        let args = build_convert_args(&in_arg, &out_arg, opts, hw);
        c.args(if aom { with_libaom(args) } else { args });
        let cb = |line: &str| {
            if let Some(v) = line.strip_prefix("out_time_us=").or_else(|| line.strip_prefix("out_time_ms=")) {
                if let (Ok(us), true) = (v.trim().parse::<f64>(), total > 0.0) {
                    progress(((us / 1e6) / total).clamp(0.0, 1.0) as f32);
                }
            } else if line == "progress=end" {
                progress(1.0);
            }
        };
        proc::run(c, None, Duration::from_secs(6 * 3600), Some(cancel), Some(&cb))
    };

    let mut out = attempt(hw.as_deref(), false)?;
    if !out.status.success() && opts.preset == ConvertPreset::WebmAv1 && String::from_utf8_lossy(&out.stderr).contains("Unknown encoder") {
        log::warn!("this ffmpeg has no SVT-AV1; using libaom");
        out = attempt(None, true)?;
    }
    if !out.status.success() && hw.is_some() {
        log::warn!("VA-API encode failed, retrying in software: {}", out.stderr_tail());
        out = attempt(None, false)?;
    }
    if !out.status.success() {
        let _ = std::fs::remove_file(output);
        bail!("ffmpeg failed: {}", out.stderr_tail());
    }
    log::info!("converted to {}: {} bytes ({} ms)", output.display(), std::fs::metadata(output).map(|m| m.len()).unwrap_or(0), started.elapsed().as_millis());
    progress(1.0);
    Ok(())
}

#[derive(Clone, Debug, PartialEq)]
pub struct ThumbnailOptions {
    pub count: u32,
    pub columns: u32,
    /// Width of each frame (height keeps the aspect ratio).
    pub width: u32,
    pub add_timestamps: bool,
    pub padding: u32,
}

impl Default for ThumbnailOptions {
    fn default() -> Self {
        Self { count: 9, columns: 3, width: 512, add_timestamps: true, padding: 8 }
    }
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
    let in_arg = input_arg(input)?;
    let ffmpeg = ffmpeg()?;
    let dur = info.duration_secs.max(0.0);
    let mut frames = Vec::with_capacity(count as usize);
    let mut times: Vec<f64> = (0..count).map(|i| dur * (i as f64 + 0.5) / count as f64).collect();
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
        let mut c = proc::tool_command(&ffmpeg);
        c.args(["-hide_banner", "-nostdin", "-v", "error", "-protocol_whitelist", "file,pipe", "-ss"]);
        c.arg(format!("{t:.3}"));
        c.args(["-i", &in_arg, "-frames:v", "1", "-vf"]);
        c.arg(format!("scale={width}:-2:flags=bicubic"));
        c.args(["-f", "image2pipe", "-vcodec", "png", "pipe:1"]);
        let out = proc::run(c, None, Duration::from_secs(60), Some(cancel), None)?;
        progress(((i + 1) as f32 / count as f32).min(1.0));
        if !out.status.success() || out.stdout.is_empty() {
            log::warn!("frame at {t:.2}s failed: {}", out.stderr_tail());
            continue;
        }
        let mut reader = image::ImageReader::with_format(std::io::Cursor::new(&out.stdout), image::ImageFormat::Png);
        let mut limits = image::Limits::default();
        limits.max_image_width = Some(16_384);
        limits.max_image_height = Some(16_384);
        limits.max_alloc = Some(1 << 30);
        reader.limits(limits);
        let img = reader.decode()?.to_rgba8();
        frames.push((t, img));
    }
    if frames.is_empty() {
        bail!("could not extract any frames");
    }
    log::debug!("{} of {count} frames taken from {}", frames.len(), input.display());
    Ok(frames)
}

/// Arrange frames into a grid.
pub fn contact_sheet(frames: &[(f64, RgbaImage)], columns: u32, padding: u32, background: [u8; 4]) -> RgbaImage {
    if frames.is_empty() {
        return RgbaImage::from_pixel(1, 1, Rgba(background));
    }
    let cols = columns.clamp(1, frames.len() as u32);
    let rows = (frames.len() as u32).div_ceil(cols);
    let cw = frames.iter().map(|f| f.1.width()).max().unwrap_or(1);
    let ch = frames.iter().map(|f| f.1.height()).max().unwrap_or(1);
    let w = cols * cw + (cols + 1) * padding;
    let h = rows * ch + (rows + 1) * padding;
    let mut sheet = RgbaImage::from_pixel(w, h, Rgba(background));
    for (i, (_, img)) in frames.iter().enumerate() {
        let (c, r) = (i as u32 % cols, i as u32 / cols);
        let x = padding + c * (cw + padding) + (cw - img.width()) / 2;
        let y = padding + r * (ch + padding) + (ch - img.height()) / 2;
        imageops::overlay(&mut sheet, img, x as i64, y as i64);
    }
    sheet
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

    fn scratch() -> Option<PathBuf> {
        if !ffmpeg_available() {
            eprintln!("ffmpeg missing, skipping");
            return None;
        }
        let d = tempfile::tempdir().unwrap().keep();
        let vid = d.join("test video -i.mp4");
        let st = std::process::Command::new(ffmpeg().unwrap())
            .args(["-hide_banner", "-v", "error", "-f", "lavfi", "-i", "testsrc=duration=2:size=320x240:rate=25", "-f", "lavfi", "-i", "sine=duration=2", "-c:v", "libx264", "-pix_fmt", "yuv420p", "-c:a", "aac", "-shortest"])
            .arg(&vid)
            .status()
            .unwrap();
        assert!(st.success());
        Some(vid)
    }

    #[test]
    fn args_are_safe() {
        let o = ConvertOptions { preset: ConvertPreset::Gif, fps: Some(10), width: Some(320), ..Default::default() };
        let a = build_convert_args("file:/x/-y.mp4", "file:/o.gif", &o, None);
        assert!(a.contains(&"file:/x/-y.mp4".to_string()));
        assert!(a.iter().any(|x| x.contains("palettegen") && x.contains("fps=10,scale=320")));
        assert_eq!(a.last().unwrap(), "file:/o.gif");
        // Always `file:` + an absolute path (`file:/a/…`, or `file:C:\a\…` on Windows), so
        // `concat:` in a name is never read as a protocol.
        let arg = file_arg(Path::new("/a/concat:b")).unwrap();
        assert!(arg.starts_with("file:") && Path::new(&arg["file:".len()..]).is_absolute(), "{arg}");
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
        let sheet = contact_sheet(&frames, 2, 4, [0, 0, 0, 255]);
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
        let mut c = proc::tool_command(ffmpeg().unwrap());
        c.args(["-v", "error", "-y", "-f", "lavfi", "-i", "testsrc=size=64x64:rate=5:duration=1", "-f", "lavfi", "-i", "sine=duration=4", "-c:v", "libx264", "-pix_fmt", "yuv420p", "-c:a", "aac"]).arg(&v);
        assert!(c.status().unwrap().success());
        let one = ThumbnailOptions { count: 1, width: 64, ..Default::default() };
        assert_eq!(extract_frames(&v, &one).unwrap().len(), 1);
        let _ = std::fs::remove_dir_all(vid.parent().unwrap());
    }

    #[test]
    fn reads_ffmpegs_summary() {
        let text = "Input #0, mov,mp4,m4a,3gp,3g2,mj2, from 'C:\\Video: x\\a 1x2, b.mp4':\n  Metadata:\n    encoder         : Lavf62\n  Duration: 01:02:03.50, start: 0.000000, bitrate: 134 kb/s\n  Stream #0:0[0x1](und): Video: h264 (High) (avc1 / 0x31637661), yuv420p(tv, bt709, progressive), 1920x1080 [SAR 1:1 DAR 16:9], 42 kb/s, 29.97 fps, 29.97 tbr, 30k tbn (default)\n  Stream #0:1[0x2](und): Audio: aac (LC) (mp4a / 0x6134706D), 44100 Hz, mono, fltp, 70 kb/s (default)\nAt least one output file must be specified\n";
        let i = parse_summary(text).unwrap();
        assert_eq!((i.width, i.height, i.codec.as_str(), i.has_audio), (1920, 1080, "h264", true));
        assert!((i.duration_secs - 3723.5).abs() < 1e-6 && (i.fps - 29.97).abs() < 1e-6, "{i:?}");
        // Sound only, no known duration.
        let i = parse_summary("  Duration: N/A, bitrate: N/A\n  Stream #0:0: Audio: mp3 (mp3float), 44100 Hz, stereo, fltp, 128 kb/s\n").unwrap();
        assert_eq!((i.width, i.codec.as_str(), i.has_audio, i.duration_secs), (0, "mp3", true, 0.0));
        // A phone's upright video.
        for matrix in ["displaymatrix: rotation of -90.00 degrees", "Display Matrix: rotation of 90.00 degrees"] {
            let i = parse_summary(&format!("  Stream #0:0: Video: hevc (Main), yuv420p(tv), 1920x1080, 30 fps, 30 tbr
    Side data:
      {matrix}
")).unwrap();
            assert_eq!((i.width, i.height), (1080, 1920));
        }
        assert!(parse_summary("a.txt: Invalid data found when processing input\n").is_none());
    }

    #[test]
    fn duration_missing_in_the_header() {
        assert_eq!(last_time("out_time_us=N/A\nprogress=continue\nout_time_us=2500000\nout_time=00:00:02.500000\nprogress=end\n"), Some(2.5));
        assert_eq!(last_time("out_time_us=0\nprogress=end\n"), None);
        assert_eq!(last_time(""), None);
        if !ffmpeg_available() {
            return eprintln!("ffmpeg missing, skipping");
        }
        // Written to a pipe, as browsers do: the duration can't be filled in at the end.
        let mut c = proc::tool_command(ffmpeg().unwrap());
        c.args(["-v", "error", "-f", "lavfi", "-i", "testsrc=duration=3:size=64x48:rate=10", "-c:v", "mpeg4", "-f", "matroska", "pipe:1"]);
        let video = proc::run(c, None, Duration::from_secs(30), None, None).unwrap().stdout;
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("recorded.mkv");
        std::fs::write(&f, video).unwrap();
        let d = probe(&f).unwrap().duration_secs;
        assert!((d - 3.0).abs() < 0.2, "{d}");
    }

    #[test]
    fn both_probes_agree() {
        let Some(vid) = scratch() else { return };
        let Some(ffprobe) = proc::find_executable("ffprobe") else { return };
        let input = input_arg(&vid).unwrap();
        let (a, b) = (probe_with_ffprobe(&ffprobe, &input).unwrap(), probe_with_ffmpeg(&ffmpeg().unwrap(), &input).unwrap());
        assert_eq!((a.width, a.height, &a.codec, a.has_audio, a.fps), (b.width, b.height, &b.codec, b.has_audio, b.fps));
        assert!((a.duration_secs - b.duration_secs).abs() < 0.02, "{a:?} {b:?}");
    }

    #[test]
    fn even_sizes_for_yuv420_encoders() {
        let vf = |o: &ConvertOptions| {
            let a = build_convert_args("file:/i", "file:/o", o, None);
            a.iter().position(|x| x == "-vf").map(|i| a[i + 1].clone())
        };
        for preset in [ConvertPreset::Mp4H264, ConvertPreset::Mp4H265, ConvertPreset::WebmVp9, ConvertPreset::WebmAv1] {
            assert_eq!(vf(&ConvertOptions { preset, ..Default::default() }).as_deref(), Some(EVEN_SIZE));
            assert_eq!(vf(&ConvertOptions { preset, width: Some(321), ..Default::default() }).as_deref(), Some("scale=320:-2:flags=lanczos"));
        }
        // With the graphics card the trim comes before the upload.
        let a = build_convert_args("file:/i", "file:/o", &ConvertOptions::default(), Some(Path::new("/dev/dri/renderD128"))).join(" ");
        assert!(a.contains(&format!("-vf {EVEN_SIZE},format=nv12,hwupload")), "{a}");
        // Formats that take any size are left alone.
        assert_eq!(vf(&ConvertOptions { preset: ConvertPreset::Webp, ..Default::default() }), None);
        assert_eq!(vf(&ConvertOptions { preset: ConvertPreset::Webp, width: Some(321), ..Default::default() }).as_deref(), Some("scale=321:-2:flags=lanczos"));
    }

    #[test]
    fn av1_without_svt() {
        let o = ConvertOptions { preset: ConvertPreset::WebmAv1, ..Default::default() };
        let a = with_libaom(build_convert_args("file:/i", "file:/o", &o, None)).join(" ");
        assert!(a.contains("-c:v libaom-av1 -cpu-used 6 -row-mt 1 -b:v 0 -crf 33"), "{a}");
        assert!(!a.contains("-preset"), "{a}");
    }

    #[test]
    fn timestamps() {
        assert_eq!(format_timestamp(65.4), "1:05");
        assert_eq!(format_timestamp(3725.0), "1:02:05");
    }
}
