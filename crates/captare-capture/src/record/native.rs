//! Windows and macOS recording through ffmpeg.
//!
//! * Windows: Desktop Duplication (`ddagrab`, on the graphics card) for a region inside
//!   one monitor, GDI (`gdigrab`) for the rest or when Desktop Duplication fails. The
//!   video goes to a hardware encoder (NVIDIA NVENC, AMD AMF, Intel Quick Sync) when
//!   one works on this computer (found once by a short test encode), else to x264/x265.
//!   The sound (system and microphone) is recorded with WASAPI beside the video and
//!   muxed in when the recording stops (see [`super::wasapi`]).
//! * macOS: `avfoundation` with VideoToolbox.
//!
//! Each way of recording is tried in turn: one whose ffmpeg exits at once (a driver
//! without the encoder, a rotated or protected screen) falls through to the next.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use captare_core::config::{VideoCodec, VideoEncoder, VideoFormat};
use captare_core::Rect;

use super::area::{monitor_of, on_screen};
use super::{even, ffmpeg, is_animated_image, no_window, path_arg, Recorder, RecordingOptions, StopMode};
use crate::Backend;

/// A hardware video encoder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Hw {
    #[cfg_attr(not(windows), allow(dead_code))]
    Nvenc,
    #[cfg_attr(not(windows), allow(dead_code))]
    Amf,
    #[cfg_attr(not(windows), allow(dead_code))]
    Qsv,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    VideoToolbox,
}

impl Hw {
    fn encoder(self, codec: VideoCodec) -> &'static str {
        let hevc = codec == VideoCodec::Hevc;
        match self {
            Hw::Nvenc => if hevc { "hevc_nvenc" } else { "h264_nvenc" },
            Hw::Amf => if hevc { "hevc_amf" } else { "h264_amf" },
            Hw::Qsv => if hevc { "hevc_qsv" } else { "h264_qsv" },
            Hw::VideoToolbox => if hevc { "hevc_videotoolbox" } else { "h264_videotoolbox" },
        }
    }

    fn name(self) -> &'static str {
        match self {
            Hw::Nvenc => "NVIDIA NVENC",
            Hw::Amf => "AMD AMF",
            Hw::Qsv => "Intel Quick Sync",
            Hw::VideoToolbox => "VideoToolbox",
        }
    }
}

/// Where the frames come from.
#[derive(Debug, Clone, PartialEq)]
enum Source {
    /// Desktop Duplication of one output of the first graphics adapter. `rect` is in the
    /// output's physical pixels; `gpu`: the frames stay on the graphics card and go to
    /// the encoder as they are.
    #[cfg(windows)]
    Dda { output: usize, rect: Rect, gpu: bool },
    /// GDI; `rect` in physical virtual-screen pixels.
    #[cfg(windows)]
    Gdi { rect: Rect },
    /// avfoundation screen `screen`, cropped to `crop` (the display's physical pixels).
    #[cfg(target_os = "macos")]
    Avf { screen: usize, crop: Rect },
}

/// Everything needed to start ffmpeg (again, after a pause).
#[derive(Debug, Clone)]
struct Plan {
    source: Source,
    hw: Option<Hw>,
    codec: VideoCodec,
    format: VideoFormat,
    fps: u32,
    quality: u32,
    cursor: bool,
    /// macOS: the microphone through avfoundation.
    audio: bool,
    /// Animated formats: a near-lossless MPEG-TS intermediate.
    intermediate: bool,
    /// The recording's own file (other files ffmpeg writes are temporary).
    output: PathBuf,
    /// ffmpeg's messages, read when it fails.
    log: PathBuf,
}

pub(super) fn start(opts: RecordingOptions) -> Result<Recorder> {
    #[cfg(windows)]
    let backend = crate::win::WinBackend::new()?;
    #[cfg(target_os = "macos")]
    let backend = crate::macos::MacBackend::new()?;
    let layout = backend.layout()?;
    // "Record Active Window": the focused window's frame, kept on screen.
    // A region is kept to the desktop too (a part off every screen would be black).
    let target = if let Some(r) = opts.region {
        Some(on_screen(&layout, r, "the region")?)
    } else if opts.window {
        let w = backend.active_window()?.filter(|w| !w.logical.is_empty()).ok_or_else(|| anyhow!("no active window to record"))?;
        Some(on_screen(&layout, w.logical, "the active window")?)
    } else {
        None
    };
    let monitor = target
        .and_then(|r| monitor_of(&layout, r).cloned())
        .or_else(|| opts.monitor.as_ref().and_then(|n| layout.monitors.iter().find(|m| &m.name == n).cloned()))
        .or_else(|| layout.primary().cloned())
        .ok_or_else(|| anyhow!("no monitor"))?;
    // Nothing chosen: every monitor (the whole virtual screen) on Windows; avfoundation
    // records one display, so macOS records the primary one (or the named monitor).
    #[cfg(windows)]
    let region = target.unwrap_or_else(|| if opts.monitor.is_some() { monitor.logical } else { layout.bounds() });
    #[cfg(windows)]
    let pixels = if target.is_none() && opts.monitor.is_none() { crate::win::virtual_screen() } else { crate::win::to_screen_pixels(region) };
    #[cfg(target_os = "macos")]
    let region = target.and_then(|r| r.intersect(&monitor.logical)).unwrap_or(monitor.logical);

    let animated = is_animated_image(opts.format);
    let dir = crate::util::runtime_dir()?;
    let id = super::temp_id();
    let intermediate = animated.then(|| dir.join(format!("rec-{id}.ts")));
    // macOS: the microphone through avfoundation (system sound needs a loopback driver).
    #[cfg(target_os = "macos")]
    let audio = !animated && opts.microphone;
    #[cfg(windows)]
    let audio = false;
    // Windows: WASAPI tracks beside the video, which then goes to a temporary file.
    #[cfg(windows)]
    let win_audio = (!animated && (opts.system_audio || opts.microphone)).then(|| {
        let ext = match opts.format {
            VideoFormat::Mkv => "mkv",
            VideoFormat::Webm => "webm",
            _ => "mp4",
        };
        dir.join(format!("rec-{id}-video.{ext}"))
    });
    #[cfg(windows)]
    let video_out = intermediate.clone().or(win_audio.clone()).unwrap_or_else(|| opts.output.clone());
    #[cfg(target_os = "macos")]
    let video_out = intermediate.clone().unwrap_or_else(|| opts.output.clone());

    let hw = if animated || opts.format == VideoFormat::Webm { None } else { resolve_hw(opts.encoder, opts.codec)? };
    #[cfg(windows)]
    let find = |hw| sources(pixels, &crate::win::dxgi_outputs(), hw);
    #[cfg(target_os = "macos")]
    let find = |_| sources(region, &layout, &monitor);
    #[cfg(windows)]
    log::debug!("recording {} (pixels {})", crate::util::rect_text(&region), crate::util::rect_text(&pixels));
    #[cfg(target_os = "macos")]
    log::debug!("recording {} of {}", crate::util::rect_text(&region), monitor.name);
    let attempts = attempts(opts.encoder, hw, find);
    log::debug!("ways to record, in order: {attempts:?}");
    let base = Plan {
        source: attempts[0].0.clone(),
        hw,
        codec: opts.codec,
        format: opts.format,
        fps: opts.fps,
        quality: opts.quality.min(51),
        cursor: opts.show_cursor,
        audio,
        intermediate: animated,
        output: opts.output.clone(),
        log: dir.join(format!("rec-{id}-ffmpeg.log")),
    };

    let mut last_err = anyhow!("nothing to record");
    for (source, hw) in attempts {
        let plan = Plan { source, hw, ..base.clone() };
        let mut child = match spawn(&plan, &video_out) {
            Ok(c) => c,
            Err(e) => {
                log::debug!("{:?} did not start: {e:#}", plan.source);
                last_err = e;
                continue;
            }
        };
        // The sound starts with the video, so the two stay in step.
        #[cfg(windows)]
        let (tracks, missing) = if win_audio.is_some() { super::wasapi::start_tracks(opts.system_audio, opts.microphone, &id) } else { Default::default() };
        std::thread::sleep(Duration::from_millis(500));
        if !matches!(child.try_wait(), Ok(None)) {
            let _ = child.kill();
            let _ = child.wait();
            #[cfg(windows)]
            drop(tracks);
            let _ = std::fs::remove_file(&video_out);
            last_err = anyhow!("ffmpeg: {}", last_line(&plan.log));
            log::info!("recording with {:?} failed ({last_err:#}); trying the next way", (&plan.source, plan.hw));
            continue;
        }
        log::info!("recording with {:?}, encoder {}", plan.source, plan.hw.map(|h| h.name()).unwrap_or("software"));
        let mut rec = Recorder::from_parts(vec![child], opts.clone(), intermediate.clone(), None, StopMode::FfmpegQ);
        rec.id = id;
        rec.messages = Some(plan.log.clone());
        #[cfg(windows)]
        {
            rec.missing_sound = missing;
        }
        #[cfg(windows)]
        if let Some(video) = win_audio.clone() {
            rec.audio = Some(super::wasapi::AudioMux { video, tracks });
        }
        let again = plan.clone();
        rec.set_respawn(video_out.clone(), Box::new(move |out: &Path| spawn(&again, out)));
        rec.remove_at_end(plan.log.clone());
        return Ok(rec);
    }
    let _ = std::fs::remove_file(&base.log);
    Err(last_err)
}

/// The ways to record, best first: each source with the hardware encoder, then, when the
/// encoder was chosen automatically, in software. (The test encode is small; a graphics
/// card can still refuse this size, e.g. H.264 wider than 4096 pixels.)
fn attempts(enc: VideoEncoder, hw: Option<Hw>, sources: impl Fn(Option<Hw>) -> Vec<Source>) -> Vec<(Source, Option<Hw>)> {
    let mut v: Vec<_> = sources(hw).into_iter().map(|s| (s, hw)).collect();
    if hw.is_some() && matches!(enc, VideoEncoder::Auto | VideoEncoder::Vaapi) {
        v.extend(sources(None).into_iter().map(|s| (s, None)));
    }
    v
}

/// The ways to grab `p` (physical virtual-screen pixels, as gdigrab and ddagrab take
/// them), best first. `outputs`: the first graphics adapter's.
#[cfg(windows)]
fn sources(p: Rect, outputs: &[Rect], hw: Option<Hw>) -> Vec<Source> {
    let p = Rect::new(p.x, p.y, even(p.w).max(2), even(p.h).max(2));
    let mut v = Vec::new();
    let inside = |o: &Rect| o.w > 0 && p.x >= o.x && p.y >= o.y && p.x + p.w <= o.x + o.w && p.y + p.h <= o.y + o.h;
    if let Some((i, o)) = outputs.iter().enumerate().find(|(_, o)| inside(o)) {
        let rect = Rect::new(p.x - o.x, p.y - o.y, p.w, p.h);
        // NVENC takes the graphics card's frames directly (no copy to memory and back).
        if hw == Some(Hw::Nvenc) {
            v.push(Source::Dda { output: i, rect, gpu: true });
        }
        v.push(Source::Dda { output: i, rect, gpu: false });
    }
    v.push(Source::Gdi { rect: p });
    v
}

#[cfg(target_os = "macos")]
fn sources(region: Rect, layout: &captare_core::Layout, monitor: &captare_core::Monitor) -> Vec<Source> {
    let screen = layout.monitors.iter().position(|m| m.name == monitor.name).unwrap_or(0);
    // Crop in the display's physical pixels.
    let s = monitor.scale_xy().0;
    let crop = Rect::new(
        ((region.x - monitor.logical.x) as f64 * s).round() as i32,
        ((region.y - monitor.logical.y) as f64 * s).round() as i32,
        even((region.w as f64 * s).round() as i32),
        even((region.h as f64 * s).round() as i32),
    );
    vec![Source::Avf { screen, crop }]
}

/// The hardware encoder to use, `None` for software. An encoder chosen by name that does
/// not work here is an error (the user asked for it); Auto takes the first that works.
fn resolve_hw(enc: VideoEncoder, codec: VideoCodec) -> Result<Option<Hw>> {
    #[cfg(windows)]
    {
        let named = match enc {
            VideoEncoder::Software => return Ok(None),
            VideoEncoder::Nvenc => Some(Hw::Nvenc),
            VideoEncoder::Amf => Some(Hw::Amf),
            VideoEncoder::Qsv => Some(Hw::Qsv),
            // VA-API is Linux's: here it means Auto.
            VideoEncoder::Auto | VideoEncoder::Vaapi => None,
        };
        if let Some(h) = named {
            return if works(h, codec)? { Ok(Some(h)) } else { bail!("{} is not available on this computer (pick Auto or Software)", h.name()) };
        }
        for h in [Hw::Nvenc, Hw::Amf, Hw::Qsv] {
            if works(h, codec)? {
                return Ok(Some(h));
            }
        }
        Ok(None)
    }
    #[cfg(target_os = "macos")]
    {
        if enc == VideoEncoder::Software {
            return Ok(None);
        }
        Ok(works(Hw::VideoToolbox, codec)?.then_some(Hw::VideoToolbox))
    }
}

/// Test the hardware encoders in the background, so the first recording starts at once.
pub(super) fn warm_up(enc: VideoEncoder, codec: VideoCodec) {
    // A test alone is no reason to download ffmpeg.
    if enc == VideoEncoder::Software || captare_core::programs::own_ffmpeg().is_none() {
        return;
    }
    let _ = std::thread::Builder::new().name("captare-encoder-probe".into()).spawn(move || {
        match resolve_hw(enc, codec) {
            Ok(hw) => log::debug!("video encoder for recordings ({enc:?}, {codec:?}): {}", hw.map(|h| h.name()).unwrap_or("software")),
            Err(e) => log::debug!("video encoder for recordings ({enc:?}, {codec:?}): {e:#}"),
        }
    });
}

type Seen = Mutex<Vec<(&'static str, bool)>>;

/// Whether `hw` encodes `codec` here: a three-frame test encode, remembered (between
/// starts too, while ffmpeg and the graphics driver stay the same). An error when ffmpeg
/// itself could not run.
fn works(hw: Hw, codec: VideoCodec) -> Result<bool> {
    static SEEN: Seen = Mutex::new(Vec::new());
    let name = hw.encoder(codec);
    remembered(&SEEN, name, || {
        let ffmpeg = ffmpeg()?;
        let key = saved::identity(&ffmpeg);
        if let Some(ok) = key.as_deref().and_then(|k| saved::get(k, name)) {
            log::debug!("{name} was tested on an earlier start with this ffmpeg and graphics driver");
            return Ok(ok);
        }
        let mut c = Command::new(&ffmpeg);
        c.args(["-hide_banner", "-loglevel", "error", "-nostdin", "-f", "lavfi", "-i", "color=black:s=256x256:r=30", "-frames:v", "3"]);
        c.args(video_args(Some(hw), codec, 23, 30, false));
        c.args(["-f", "null", "-"]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped());
        no_window(&mut c);
        let t = std::time::Instant::now();
        let out = c.output().context("starting ffmpeg")?;
        log::debug!("test of {}: {} ({} ms) {}", hw.encoder(codec), out.status, t.elapsed().as_millis(), crate::util::last_lines(&String::from_utf8_lossy(&out.stderr)));
        let ok = out.status.success();
        if let Some(k) = key {
            saved::put(&k, name, ok);
        }
        Ok(ok)
    })
}

/// Encoder test results kept in the cache folder, so that a start doesn't run the test
/// encodes again. They hold while ffmpeg (path, size, date) and the graphics adapters
/// and their driver versions are the same; anything else tests again.
mod saved {
    use std::path::{Path, PathBuf};

    fn file() -> PathBuf {
        captare_core::paths::cache_dir().join("video-encoders.txt")
    }

    /// What the results depend on, or `None` when it can't be told (then nothing is kept).
    pub(super) fn identity(ffmpeg: &Path) -> Option<String> {
        let m = std::fs::metadata(ffmpeg).ok()?;
        let modified = m.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs();
        Some(format!("{} {} {modified} {}", ffmpeg.display(), m.len(), gpu_identity()?))
    }

    /// Every graphics adapter with its driver version.
    #[cfg(windows)]
    fn gpu_identity() -> Option<String> {
        use windows::core::Interface;
        use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIDevice, IDXGIFactory1};
        let mut parts = Vec::new();
        // SAFETY: plain DXGI enumeration; every interface is released when dropped.
        unsafe {
            let factory = CreateDXGIFactory1::<IDXGIFactory1>().ok()?;
            let mut i = 0;
            while let Ok(a) = factory.EnumAdapters1(i) {
                i += 1;
                let d = a.GetDesc1().ok()?;
                let driver = a.CheckInterfaceSupport(&IDXGIDevice::IID).unwrap_or(0);
                parts.push(format!("{:04x}:{:04x}:{:08x}:{}:{driver:x}", d.VendorId, d.DeviceId, d.SubSysId, d.Revision));
            }
        }
        (!parts.is_empty()).then(|| parts.join(","))
    }

    /// Not told here: tested at every start, as before.
    #[cfg(not(windows))]
    fn gpu_identity() -> Option<String> {
        None
    }

    pub(super) fn get(key: &str, name: &str) -> Option<bool> {
        parse(&std::fs::read_to_string(file()).ok()?, key).into_iter().find(|(n, _)| n == name).map(|(_, ok)| ok)
    }

    pub(super) fn put(key: &str, name: &str, ok: bool) {
        let mut all = std::fs::read_to_string(file()).map(|t| parse(&t, key)).unwrap_or_default();
        all.retain(|(n, _)| n != name);
        all.push((name.to_string(), ok));
        let write = || -> anyhow::Result<()> {
            captare_core::fsutil::ensure_private_dir(&captare_core::paths::cache_dir())?;
            Ok(captare_core::fsutil::atomic_write(&file(), format(key, &all).as_bytes(), 0o600)?)
        };
        if let Err(e) = write() {
            log::debug!("encoder test results not kept: {e:#}");
        }
    }

    /// The results saved for `key`; none when they were saved for something else.
    pub(super) fn parse(text: &str, key: &str) -> Vec<(String, bool)> {
        let mut lines = text.lines();
        if lines.next() != Some(key) {
            return Vec::new();
        }
        lines.filter_map(|l| l.rsplit_once(' ')).map(|(n, ok)| (n.to_string(), ok == "1")).collect()
    }

    pub(super) fn format(key: &str, all: &[(String, bool)]) -> String {
        let mut s = format!("{key}\n");
        for (n, ok) in all {
            s.push_str(&format!("{n} {}\n", if *ok { 1 } else { 0 }));
        }
        s
    }
}

/// `probe`'s answer for `name`, asked once. An error is not remembered: ffmpeg may be
/// installed while Captare runs.
fn remembered(seen: &Seen, name: &'static str, probe: impl FnOnce() -> Result<bool>) -> Result<bool> {
    if let Some(ok) = seen.lock().ok().and_then(|s| s.iter().find(|(n, _)| *n == name).map(|(_, ok)| *ok)) {
        return Ok(ok);
    }
    let ok = probe()?;
    log::info!("video encoder {name}: {}", if ok { "works" } else { "not available" });
    if let Ok(mut s) = seen.lock() {
        s.push((name, ok));
    }
    Ok(ok)
}

/// The video encoder's arguments. `gpu_frames`: the input is the graphics card's frames
/// (no pixel format conversion on the way).
fn video_args(hw: Option<Hw>, codec: VideoCodec, quality: u32, fps: u32, gpu_frames: bool) -> Vec<String> {
    let q = quality.min(51);
    let hevc = codec == VideoCodec::Hevc;
    let mut a: Vec<String> = Vec::new();
    let mut push = |v: &[&str]| a.extend(v.iter().map(|s| s.to_string()));
    match hw {
        None if hevc => push(&["-c:v", "libx265", "-crf", &q.to_string(), "-preset", "veryfast", "-x265-params", "log-level=error"]),
        None => push(&["-c:v", "libx264", "-crf", &q.to_string(), "-preset", "veryfast"]),
        Some(h @ Hw::Nvenc) => push(&["-c:v", h.encoder(codec), "-preset", "p4", "-tune", "ll", "-rc", "vbr", "-cq", &q.max(1).to_string(), "-b:v", "0"]),
        Some(h @ Hw::Amf) => {
            push(&["-c:v", h.encoder(codec), "-usage", "transcoding", "-quality", "balanced", "-rc", "cqp", "-qp_i", &q.to_string(), "-qp_p", &q.to_string()]);
            if !hevc {
                push(&["-qp_b", &q.to_string()]);
            }
        }
        Some(h @ Hw::Qsv) => push(&["-c:v", h.encoder(codec), "-preset", "veryfast", "-global_quality", &q.max(1).to_string()]),
        // VideoToolbox quality runs 1-100, higher is better.
        Some(h @ Hw::VideoToolbox) => push(&["-c:v", h.encoder(codec), "-q:v", &(100 - q * 99 / 51).clamp(1, 100).to_string()]),
    }
    push(&["-g", &(fps * 2).max(2).to_string()]);
    if !gpu_frames {
        push(&["-pix_fmt", if matches!(hw, Some(Hw::Amf | Hw::Qsv)) { "nv12" } else { "yuv420p" }]);
    }
    a
}

/// ffmpeg's command line for `p`, writing `out`.
fn command(p: &Plan, out: &Path) -> Result<Command> {
    let mut c = Command::new(ffmpeg()?);
    c.args(["-hide_banner", "-loglevel", "error", "-y"]);
    let fps = p.fps.to_string();
    #[allow(unused_mut)]
    let mut gpu_frames = false;
    match &p.source {
        #[cfg(windows)]
        Source::Dda { output, rect, gpu } => {
            let mut graph = format!(
                "ddagrab=output_idx={output}:framerate={fps}:draw_mouse={}:offset_x={}:offset_y={}:video_size={}x{}",
                u8::from(p.cursor),
                rect.x,
                rect.y,
                rect.w,
                rect.h
            );
            if *gpu {
                gpu_frames = true;
            } else {
                graph.push_str(",hwdownload,format=bgra");
            }
            c.args(["-f", "lavfi", "-i", &graph]);
        }
        #[cfg(windows)]
        Source::Gdi { rect } => {
            c.args(["-f", "gdigrab", "-framerate", &fps, "-draw_mouse", if p.cursor { "1" } else { "0" }]);
            c.args(["-offset_x", &rect.x.to_string(), "-offset_y", &rect.y.to_string()]);
            c.args(["-video_size", &format!("{}x{}", rect.w, rect.h), "-i", "desktop"]);
        }
        #[cfg(target_os = "macos")]
        Source::Avf { screen, crop } => {
            let input = if p.audio { format!("Capture screen {screen}:0") } else { format!("Capture screen {screen}:none") };
            c.args(["-f", "avfoundation", "-capture_cursor", if p.cursor { "1" } else { "0" }, "-framerate", &fps, "-i", &input]);
            c.args(["-vf", &format!("crop={}:{}:{}:{}", crop.w, crop.h, crop.x, crop.y)]);
        }
    }
    if p.intermediate {
        c.args(["-c:v", "libx264", "-qp", "0", "-preset", "ultrafast", "-f", "mpegts"]);
    } else {
        if p.format == VideoFormat::Webm {
            let q = p.quality.to_string();
            c.args(["-c:v", "libvpx-vp9", "-b:v", "0", "-crf", &q, "-deadline", "realtime", "-cpu-used", "8", "-row-mt", "1", "-pix_fmt", "yuv420p"]);
            if p.audio {
                c.args(["-c:a", "libopus"]);
            }
        } else {
            c.args(video_args(p.hw, p.codec, p.quality, p.fps, gpu_frames));
            if p.codec == VideoCodec::Hevc && p.format == VideoFormat::Mp4 {
                // The tag Apple's and most other players look for.
                c.args(["-tag:v", "hvc1"]);
            }
            if p.audio {
                c.args(["-c:a", "aac", "-b:a", "160k"]);
            }
        }
        match p.format {
            // The index goes to the front of the finished file only: that rewrites it.
            VideoFormat::Mp4 if out == p.output => c.args(["-movflags", "+faststart", "-f", "mp4"]),
            VideoFormat::Mp4 => c.args(["-f", "mp4"]),
            VideoFormat::Mkv => c.args(["-f", "matroska"]),
            VideoFormat::Webm => c.args(["-f", "webm"]),
            _ => &mut c,
        };
    }
    c.arg(path_arg(out));
    Ok(c)
}

/// Start ffmpeg for `p`, writing `out`.
fn spawn(p: &Plan, out: &Path) -> Result<Child> {
    let mut c = command(p, out)?;
    let log = std::fs::File::create(&p.log).map(Stdio::from).unwrap_or_else(|_| Stdio::null());
    c.stdin(Stdio::piped()).stdout(Stdio::null()).stderr(log);
    no_window(&mut c);
    log::debug!("running {}", crate::util::command_text(&c));
    let child = c.spawn().context("starting ffmpeg")?;
    #[cfg(windows)]
    super::end_with_us(&child);
    Ok(child)
}

fn last_line(log: &Path) -> String {
    std::fs::read_to_string(log)
        .ok()
        .and_then(|s| s.lines().rev().find(|l| !l.trim().is_empty()).map(|l| l.trim().to_string()))
        .unwrap_or_else(|| "exited immediately".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_encoder_results_hold_only_for_the_same_ffmpeg_and_driver() {
        let all = vec![("h264_nvenc".to_string(), true), ("h264_amf".to_string(), false)];
        let text = saved::format("ffmpeg 1 2 10de:2204", &all);
        assert_eq!(saved::parse(&text, "ffmpeg 1 2 10de:2204"), all);
        // Another ffmpeg or a driver update: tested again.
        assert!(saved::parse(&text, "ffmpeg 1 3 10de:2204").is_empty());
        assert!(saved::parse("", "k").is_empty());
    }

    #[test]
    fn a_missing_ffmpeg_is_not_remembered() {
        let seen = Seen::default();
        assert!(remembered(&seen, "h264_nvenc", || bail!("ffmpeg not found")).is_err());
        assert!(remembered(&seen, "h264_nvenc", || Ok(true)).unwrap());
        // Now it is known.
        assert!(remembered(&seen, "h264_nvenc", || unreachable!()).unwrap());
    }

    #[cfg(windows)]
    #[test]
    fn auto_falls_back_to_software() {
        let screens = [Rect::new(0, 0, 2560, 1440), Rect::new(2560, 0, 2560, 1440)];
        let both = |hw| sources(Rect::new(0, 0, 5120, 1440), &screens, hw);
        let gdi = Source::Gdi { rect: Rect::new(0, 0, 5120, 1440) };
        assert_eq!(attempts(VideoEncoder::Auto, Some(Hw::Nvenc), both), [(gdi.clone(), Some(Hw::Nvenc)), (gdi.clone(), None)]);
        // An encoder chosen by name is not replaced, and software is tried once.
        assert_eq!(attempts(VideoEncoder::Nvenc, Some(Hw::Nvenc), both), [(gdi.clone(), Some(Hw::Nvenc))]);
        assert_eq!(attempts(VideoEncoder::Auto, None, both), [(gdi, None)]);
        // Software never gets frames that stay on the graphics card.
        let one = attempts(VideoEncoder::Auto, Some(Hw::Nvenc), |hw| sources(Rect::new(2600, 10, 64, 64), &screens, hw));
        assert_eq!(one.len(), 5);
        assert!(one.iter().all(|(s, hw)| hw.is_some() || !matches!(s, Source::Dda { gpu: true, .. })));
    }

    #[test]
    fn encoder_arguments() {
        let a = video_args(Some(Hw::Nvenc), VideoCodec::Hevc, 0, 30, true);
        assert!(a.contains(&"hevc_nvenc".to_string()) && a.contains(&"1".to_string()) && !a.contains(&"-pix_fmt".to_string()));
        let a = video_args(Some(Hw::Qsv), VideoCodec::H264, 23, 60, false);
        assert!(a.contains(&"h264_qsv".to_string()) && a.contains(&"nv12".to_string()) && a.contains(&"120".to_string()));
        let a = video_args(None, VideoCodec::Hevc, 28, 30, false);
        assert!(a.contains(&"libx265".to_string()) && a.contains(&"yuv420p".to_string()));
        let a = video_args(Some(Hw::VideoToolbox), VideoCodec::H264, 0, 30, false);
        assert!(a.contains(&"100".to_string()));
    }
}
