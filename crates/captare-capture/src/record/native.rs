//! Windows recording through Captare's media helper (`captare-media record`).
//!
//! * Windows: Desktop Duplication for a region inside one monitor, GDI for the rest or
//!   when Desktop Duplication fails. The video goes to a hardware encoder (NVIDIA, AMD,
//!   Intel, through Media Foundation) when one works on this computer (found once by a
//!   short test encode), else to x264/x265. The sound (system and microphone) is recorded
//!   with WASAPI beside the video and muxed in when the recording stops (see
//!   [`super::wasapi`]).
//! * macOS: recording is not available.
//!
//! Each way of recording is tried in turn: one whose helper exits at once (a driver
//! without the encoder, a rotated or protected screen) falls through to the next.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use captare_core::config::{VideoCodec, VideoEncoder, VideoFormat};
use captare_core::Rect;

use super::area::{monitor_of, on_screen};
use super::{even, is_animated_image, media, no_window, path_arg, Recorder, RecordingOptions, StopMode, Upscale};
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
    /// The name the test results are kept under.
    fn encoder(self, codec: VideoCodec) -> &'static str {
        let hevc = codec == VideoCodec::Hevc;
        match self {
            Hw::Nvenc => if hevc { "hevc_nvenc" } else { "h264_nvenc" },
            Hw::Amf => if hevc { "hevc_amf" } else { "h264_amf" },
            Hw::Qsv => if hevc { "hevc_qsv" } else { "h264_qsv" },
            Hw::VideoToolbox => if hevc { "hevc_videotoolbox" } else { "h264_videotoolbox" },
        }
    }

    /// The helper's `--encoder` name.
    fn helper_name(self) -> &'static str {
        match self {
            Hw::Nvenc => "nvidia",
            Hw::Amf => "amd",
            Hw::Qsv => "intel",
            Hw::VideoToolbox => "videotoolbox",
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
    /// output's physical pixels.
    #[cfg(windows)]
    Dda { output: usize, rect: Rect },
    /// GDI; `rect` in physical virtual-screen pixels.
    #[cfg(windows)]
    Gdi { rect: Rect },
    /// GDI, on a window wherever it is moved; `rect` is where it was at first.
    #[cfg(windows)]
    Window { hwnd: usize, rect: Rect },
    /// Black pictures: only the sound counts.
    #[cfg(windows)]
    Blank,
    /// avfoundation screen `screen`, cropped to `crop` (the display's physical pixels).
    #[cfg(target_os = "macos")]
    Avf { screen: usize, crop: Rect },
}

/// Everything needed to start the helper (again, after a pause).
#[derive(Debug, Clone)]
struct Plan {
    source: Source,
    hw: Option<Hw>,
    codec: VideoCodec,
    format: VideoFormat,
    fps: u32,
    quality: u32,
    cursor: bool,
    /// Animated formats: a lossless intermediate.
    intermediate: bool,
    /// Videos are enlarged while they are encoded (animations when they are made).
    upscale: Upscale,
    /// The recording's own file (other files the helper writes are temporary).
    output: PathBuf,
    /// The helper's messages, read when it fails.
    log: PathBuf,
}

pub(super) fn start(opts: RecordingOptions) -> Result<Recorder> {
    #[cfg(windows)]
    let backend = crate::win::WinBackend::new()?;
    #[cfg(target_os = "macos")]
    let backend = crate::macos::MacBackend::new()?;
    let layout = backend.layout()?;
    // The window the video stays on.
    #[cfg(windows)]
    let mut followed = None;
    // "Record Active Window": the focused window's frame, kept on screen.
    // A region is kept to the desktop too (a part off every screen would be black).
    let target = if opts.audio_only {
        None
    } else if let Some(r) = opts.region {
        Some(on_screen(&layout, r, "the region")?)
    } else if opts.window {
        let chosen = opts.window_id.as_ref().and_then(|id| backend.windows().ok()?.into_iter().find(|w| !w.part && w.id == *id));
        let w = chosen.map_or_else(|| backend.active_window(), |w| Ok(Some(w)))?.filter(|w| !w.logical.is_empty()).ok_or_else(|| anyhow!("no active window to record"))?;
        #[cfg(windows)]
        if opts.follow_window {
            followed = usize::from_str_radix(w.id.trim_start_matches("0x"), 16).ok().map(|hwnd| (hwnd, crate::win::to_screen_pixels(w.logical)));
        }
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
    let intermediate = animated.then(|| dir.join(format!("rec-{id}.cap")));
    // Windows: WASAPI tracks beside the video, which then goes to a temporary file. A
    // recording that begins without sound goes straight to the output.
    #[cfg(windows)]
    let win_audio = (!animated && opts.sound_on()).then(|| {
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
    let find = |hw| match followed {
        _ if opts.audio_only => vec![Source::Blank],
        Some((hwnd, r)) => vec![Source::Window { hwnd, rect: Rect::new(r.x, r.y, even(r.w).max(2), even(r.h).max(2)) }],
        None => sources(pixels, &crate::win::dxgi_outputs(), hw),
    };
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
        intermediate: animated,
        upscale: opts.upscale,
        output: opts.output.clone(),
        log: dir.join(format!("rec-{id}-media.log")),
    };

    let mut last_err = anyhow!("nothing to record");
    for (source, hw) in attempts {
        let plan = Plan { source, hw, ..base.clone() };
        let mut run = match spawn(&plan, &video_out) {
            Ok(c) => c,
            Err(e) => {
                log::debug!("{:?} did not start: {e:#}", plan.source);
                last_err = e;
                continue;
            }
        };
        // The sound devices open meanwhile; the sound counts from the first picture on.
        #[cfg(windows)]
        let mut sound = (!animated).then(|| super::wasapi::AudioMux::start(video_out.clone(), opts.sources(), opts.sound.clone(), &id, opts.sound_on()));
        let since = match run.begun(&plan.log) {
            Ok(t) => t,
            Err(e) => {
                #[cfg(windows)]
                drop(sound);
                let _ = std::fs::remove_file(&video_out);
                last_err = e;
                log::info!("recording with {:?} failed ({last_err:#}); trying the next way", (&plan.source, plan.hw));
                continue;
            }
        };
        #[cfg(windows)]
        if let Some((audio, _)) = &mut sound {
            audio.resume(since);
        }
        log::info!("recording with {:?}, encoder {}", plan.source, plan.hw.map(|h| h.name()).unwrap_or("software"));
        let mut rec = Recorder::from_parts(vec![run.child], opts.clone(), intermediate.clone(), None, StopMode::Quit);
        rec.id = id;
        rec.started = since;
        rec.messages = Some(plan.log.clone());
        #[cfg(windows)]
        if let Some((audio, missing)) = sound {
            rec.missing_sound = missing;
            rec.audio = Some(audio);
        }
        let again = plan.clone();
        rec.set_respawn(video_out.clone(), Box::new(move |out: &Path| {
            let mut run = spawn(&again, out)?;
            let since = run.begun(&again.log)?;
            Ok((run.child, since))
        }));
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

/// The ways to grab `p` (physical virtual-screen pixels), best first. `outputs`: the first
/// graphics adapter's.
#[cfg(windows)]
fn sources(p: Rect, outputs: &[Rect], _hw: Option<Hw>) -> Vec<Source> {
    let p = Rect::new(p.x, p.y, even(p.w).max(2), even(p.h).max(2));
    let mut v = Vec::new();
    let inside = |o: &Rect| o.w > 0 && p.x >= o.x && p.y >= o.y && p.x + p.w <= o.x + o.w && p.y + p.h <= o.y + o.h;
    if let Some((i, o)) = outputs.iter().enumerate().find(|(_, o)| inside(o)) {
        let rect = Rect::new(p.x - o.x, p.y - o.y, p.w, p.h);
        v.push(Source::Dda { output: i, rect });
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
    if enc == VideoEncoder::Software || captare_core::programs::media().is_err() {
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

/// What the helper exits with when Windows has no Media Foundation.
const NO_MEDIA_FOUNDATION: i32 = 3;

/// Whether `hw` encodes `codec` here: a three-frame test encode, remembered (between
/// starts too, while the helper and the graphics driver stay the same). An error when the
/// helper itself could not run.
fn works(hw: Hw, codec: VideoCodec) -> Result<bool> {
    static SEEN: Seen = Mutex::new(Vec::new());
    let name = hw.encoder(codec);
    remembered(&SEEN, name, || {
        let helper = media()?;
        let key = saved::identity(&helper);
        if let Some(ok) = key.as_deref().and_then(|k| saved::get(k, name)) {
            log::debug!("{name} was tested on an earlier start with this helper and graphics driver");
            return Ok(Some(ok));
        }
        let mut c = Command::new(&helper);
        c.args(["test-encoder", "--encoder", hw.helper_name(), "--codec", if codec == VideoCodec::Hevc { "hevc" } else { "h264" }]);
        c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped());
        no_window(&mut c);
        let t = std::time::Instant::now();
        let out = c.output().context("starting captare-media")?;
        log::debug!("test of {}: {} ({} ms) {}", hw.encoder(codec), out.status, t.elapsed().as_millis(), crate::util::last_lines(&String::from_utf8_lossy(&out.stderr)));
        // That says nothing of the encoder, and the user may add it.
        if out.status.code() == Some(NO_MEDIA_FOUNDATION) {
            return Ok(None);
        }
        let ok = out.status.success();
        if let Some(k) = key {
            saved::put(&k, name, ok);
        }
        Ok(Some(ok))
    })
}

/// Encoder test results kept in the cache folder, so that a start doesn't run the test
/// encodes again. They hold while the helper (path, size, date) and the graphics adapters
/// and their driver versions are the same; anything else tests again.
mod saved {
    use std::path::{Path, PathBuf};

    fn file() -> PathBuf {
        captare_core::paths::cache_dir().join("video-encoders.txt")
    }

    /// What the results depend on, or `None` when it can't be told (then nothing is kept).
    pub(super) fn identity(helper: &Path) -> Option<String> {
        let m = std::fs::metadata(helper).ok()?;
        let modified = m.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs();
        Some(format!("{} {} {modified} {}", helper.display(), m.len(), gpu_identity()?))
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

/// `probe`'s answer for `name`, asked once. An error is not remembered: the helper may be
/// put back while Captare runs. Nor is `None`, not to be found out now.
fn remembered(seen: &Seen, name: &'static str, probe: impl FnOnce() -> Result<Option<bool>>) -> Result<bool> {
    if let Some(ok) = seen.lock().ok().and_then(|s| s.iter().find(|(n, _)| *n == name).map(|(_, ok)| *ok)) {
        return Ok(ok);
    }
    let Some(ok) = probe()? else { return Ok(false) };
    log::info!("video encoder {name}: {}", if ok { "works" } else { "not available" });
    if let Ok(mut s) = seen.lock() {
        s.push((name, ok));
    }
    Ok(ok)
}

/// The helper's command line for `p`, writing `out`. The settings are those Captare gave
/// ffmpeg: x264/x265 at the quality as CRF with the `veryfast` preset, VP9 realtime at
/// cpu-used 8 for WebM, a hardware encoder at the quality as its constant QP; a keyframe
/// every two seconds. macOS has no recording yet: its source stops here.
#[cfg_attr(target_os = "macos", allow(unreachable_code, unused_variables))]
fn command(p: &Plan, out: &Path) -> Result<Command> {
    let mut c = Command::new(media()?);
    c.arg("record");
    let rect = |r: &Rect| format!("{},{},{},{}", r.x, r.y, r.w, r.h);
    match &p.source {
        #[cfg(windows)]
        Source::Dda { output, rect: r } => {
            c.args(["--source", "dda", "--output-index", &output.to_string(), "--rect", &rect(r)]);
        }
        #[cfg(windows)]
        Source::Gdi { rect: r } => {
            c.args(["--source", "gdi", "--rect", &rect(r)]);
        }
        #[cfg(windows)]
        Source::Window { hwnd, rect: r } => {
            c.args(["--source", "window", "--window", &hwnd.to_string(), "--rect", &rect(r)]);
        }
        #[cfg(windows)]
        Source::Blank => {
            c.args(["--source", "blank", "--rect", "0,0,32,32"]);
        }
        #[cfg(target_os = "macos")]
        Source::Avf { .. } => bail!("recording is not available on macOS"),
    }
    c.args(["--fps", &p.fps.to_string(), "--cursor", if p.cursor { "1" } else { "0" }]);
    let format = if p.intermediate {
        "lossless"
    } else {
        let codec = if p.codec == VideoCodec::Hevc { "hevc" } else { "h264" };
        let encoder = match (p.format, p.hw) {
            (VideoFormat::Webm, _) => "vp9",
            (_, Some(h)) => h.helper_name(),
            (_, None) if p.codec == VideoCodec::Hevc => "x265",
            (_, None) => "x264",
        };
        let quality = match p.hw {
            Some(_) => p.quality.max(1),
            None => p.quality,
        };
        c.args(["--encoder", encoder, "--codec", codec, "--quality", &quality.to_string()]);
        c.args(p.upscale.args());
        match p.format {
            // The index goes to the front of the finished file only: that rewrites it.
            VideoFormat::Mp4 if out == p.output => "mp4-faststart",
            VideoFormat::Mkv => "mkv",
            VideoFormat::Webm => "webm",
            _ => "mp4",
        }
    };
    c.args(["--format", format, "--"]).arg(path_arg(out));
    Ok(c)
}

/// How long the first picture may take (the encoder starts first).
#[cfg(windows)]
const READY_TIMEOUT: Duration = Duration::from_secs(10);

/// The helper, started.
struct Run {
    child: Child,
    /// The line it writes at the first picture.
    #[cfg(windows)]
    first: std::sync::mpsc::Receiver<String>,
}

impl Run {
    /// Wait for the first picture and give its time. The helper is ended when none comes.
    fn begun(&mut self, log: &Path) -> Result<Instant> {
        #[cfg(windows)]
        let r = match self.first.recv_timeout(READY_TIMEOUT) {
            Ok(line) => return Ok(picture_time(&line)),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => Err(anyhow!("no picture in {} s", READY_TIMEOUT.as_secs())),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => Err(anyhow!("{}", last_line(log))),
        };
        #[cfg(not(windows))]
        let r = {
            std::thread::sleep(Duration::from_millis(500));
            if matches!(self.child.try_wait(), Ok(None)) {
                return Ok(Instant::now());
            }
            Err(anyhow!("{}", last_line(log)))
        };
        let _ = self.child.kill();
        let _ = self.child.wait();
        r
    }
}

/// The time in the helper's `recording <performance counter>`; now if it can't be told.
#[cfg(windows)]
fn picture_time(line: &str) -> Instant {
    use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
    let (mut ticks, mut per_second) = (0i64, 0i64);
    // SAFETY: both numbers are written.
    let _ = unsafe { QueryPerformanceCounter(&mut ticks).and_then(|()| QueryPerformanceFrequency(&mut per_second)) };
    let now = Instant::now();
    let at = line.strip_prefix("recording ").and_then(|n| n.trim().parse::<i64>().ok()).unwrap_or(ticks);
    let ago = ticks.saturating_sub(at).max(0) as f64 / per_second.max(1) as f64;
    // Never longer ago than the wait was.
    now.checked_sub(Duration::from_secs_f64(ago).min(READY_TIMEOUT)).unwrap_or(now)
}

/// Start the helper for `p`, writing `out`.
fn spawn(p: &Plan, out: &Path) -> Result<Run> {
    let mut c = command(p, out)?;
    let log = std::fs::File::create(&p.log).map(Stdio::from).unwrap_or_else(|_| Stdio::null());
    c.stdin(Stdio::piped()).stdout(if cfg!(windows) { Stdio::piped() } else { Stdio::null() }).stderr(log);
    no_window(&mut c);
    log::debug!("running {}", crate::util::command_text(&c));
    #[cfg_attr(not(windows), allow(unused_mut))]
    let mut child = c.spawn().context("starting captare-media")?;
    #[cfg(windows)]
    super::end_with_us(&child);
    #[cfg(windows)]
    let first = {
        let stdout = child.stdout.take().context("no output from captare-media")?;
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::Builder::new().name("captare-rec-ready".into()).spawn(move || {
            use std::io::BufRead;
            if let Some(Ok(line)) = std::io::BufReader::new(stdout).lines().next() {
                let _ = tx.send(line);
            }
        })?;
        rx
    };
    Ok(Run {
        child,
        #[cfg(windows)]
        first,
    })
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
    fn saved_encoder_results_hold_only_for_the_same_helper_and_driver() {
        let all = vec![("h264_nvenc".to_string(), true), ("h264_amf".to_string(), false)];
        let text = saved::format("captare-media 1 2 10de:2204", &all);
        assert_eq!(saved::parse(&text, "captare-media 1 2 10de:2204"), all);
        // Another helper or a driver update: tested again.
        assert!(saved::parse(&text, "captare-media 1 3 10de:2204").is_empty());
        assert!(saved::parse("", "k").is_empty());
    }

    #[cfg(windows)]
    #[test]
    fn the_first_pictures_time_comes_from_the_helper() {
        let mut ticks = 0i64;
        // SAFETY: the number is written.
        unsafe { windows::Win32::System::Performance::QueryPerformanceCounter(&mut ticks) }.unwrap();
        let at = Instant::now();
        std::thread::sleep(Duration::from_millis(120));
        let t = picture_time(&format!("recording {ticks}"));
        let off = t.max(at) - t.min(at);
        assert!(off < Duration::from_millis(5), "{off:?}");
        // Not a time, or a wrong one: about now.
        for line in ["", "recording x", "recording 9223372036854775807"] {
            assert!(picture_time(line).elapsed() < Duration::from_millis(100), "{line}");
        }
        assert!(picture_time("recording -9223372036854775808").elapsed() < READY_TIMEOUT + Duration::from_secs(1));
    }

    #[test]
    fn a_missing_helper_is_not_remembered() {
        let seen = Seen::default();
        assert!(remembered(&seen, "h264_nvenc", || bail!("captare-media not found")).is_err());
        // Nor is a Windows without Media Foundation.
        assert!(!remembered(&seen, "h264_nvenc", || Ok(None)).unwrap());
        assert!(remembered(&seen, "h264_nvenc", || Ok(Some(true))).unwrap());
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
        // Inside one monitor: Desktop Duplication first, GDI after, each with the hardware
        // encoder and then in software.
        let one = attempts(VideoEncoder::Auto, Some(Hw::Nvenc), |hw| sources(Rect::new(2600, 10, 64, 64), &screens, hw));
        let dda = Source::Dda { output: 1, rect: Rect::new(40, 10, 64, 64) };
        let gdi = Source::Gdi { rect: Rect::new(2600, 10, 64, 64) };
        assert_eq!(one, [(dda.clone(), Some(Hw::Nvenc)), (gdi.clone(), Some(Hw::Nvenc)), (dda, None), (gdi, None)]);
    }

    #[cfg(windows)]
    #[test]
    fn helper_arguments() {
        let plan = |hw, codec, format, intermediate| Plan {
            source: Source::Gdi { rect: Rect::new(-10, 20, 640, 360) },
            hw,
            codec,
            format,
            fps: 30,
            quality: 0,
            cursor: true,
            intermediate,
            upscale: Upscale::default(),
            output: PathBuf::from("C:/v/out.mp4"),
            log: PathBuf::from("C:/v/log"),
        };
        let args = |p: &Plan, out: &str| -> Vec<String> {
            let c = command(p, Path::new(out)).unwrap();
            c.get_args().map(|a| a.to_string_lossy().into_owned()).collect()
        };
        let a = args(&plan(Some(Hw::Nvenc), VideoCodec::Hevc, VideoFormat::Mp4, false), "C:/v/out.mp4");
        let out = path_arg(Path::new("C:/v/out.mp4")).to_string_lossy().into_owned();
        assert_eq!(a.join(" "), format!("record --source gdi --rect -10,20,640,360 --fps 30 --cursor 1 --encoder nvidia --codec hevc --quality 1 --format mp4-faststart -- {out}"));
        // A part of a paused recording, or one that gets its sound later: no faststart.
        let a = args(&plan(None, VideoCodec::H264, VideoFormat::Mp4, false), "C:/v/part2.mp4");
        assert!(a.join(" ").contains("--encoder x264 --codec h264 --quality 0 --format mp4 --"));
        let a = args(&plan(Some(Hw::Qsv), VideoCodec::H264, VideoFormat::Webm, false), "C:/v/out.webm");
        assert!(a.join(" ").contains("--encoder vp9"));
        let a = args(&plan(None, VideoCodec::H264, VideoFormat::Gif, true), "C:/v/rec.cap");
        assert!(a.join(" ").contains("--cursor 1 --format lossless -- "), "{a:?}");
    }
}
