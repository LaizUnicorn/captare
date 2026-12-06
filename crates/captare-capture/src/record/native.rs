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
    let window = if opts.region.is_none() && opts.window {
        let w = backend.active_window()?.filter(|w| !w.logical.is_empty()).ok_or_else(|| anyhow!("no active window to record"))?;
        Some(layout.clamp(&w.logical)).filter(|r| !r.is_empty())
    } else {
        None
    };
    // A region is kept to the desktop (a part off every screen would be black).
    let target = opts.region.map(|r| layout.clamp(&r)).filter(|r| !r.is_empty()).or(window);
    let monitor = target
        .and_then(|r| layout.monitor_at(r.x + r.w / 2, r.y + r.h / 2).cloned())
        .or_else(|| opts.monitor.as_ref().and_then(|n| layout.monitors.iter().find(|m| &m.name == n).cloned()))
        .or_else(|| layout.primary().cloned())
        .ok_or_else(|| anyhow!("no monitor"))?;
    // Nothing chosen: every monitor (the whole virtual screen) on Windows; avfoundation
    // records one display, so macOS records the primary one (or the named monitor).
    #[cfg(windows)]
    let region = target.unwrap_or_else(|| if opts.monitor.is_some() { monitor.logical } else { layout.bounds() });
    #[cfg(target_os = "macos")]
    let region = target.and_then(|r| r.intersect(&monitor.logical)).unwrap_or(monitor.logical);

    let animated = is_animated_image(opts.format);
    let dir = crate::util::runtime_dir()?;
    let pid = std::process::id();
    let intermediate = animated.then(|| dir.join(format!("rec-{pid}.ts")));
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
        dir.join(format!("rec-{pid}-video.{ext}"))
    });
    #[cfg(windows)]
    let video_out = intermediate.clone().or(win_audio.clone()).unwrap_or_else(|| opts.output.clone());
    #[cfg(target_os = "macos")]
    let video_out = intermediate.clone().unwrap_or_else(|| opts.output.clone());

    let hw = if animated || opts.format == VideoFormat::Webm { None } else { resolve_hw(opts.encoder, opts.codec)? };
    let sources = sources(region, &layout, &monitor, hw);
    let base = Plan {
        source: sources[0].clone(),
        hw,
        codec: opts.codec,
        format: opts.format,
        fps: opts.fps,
        quality: opts.quality.min(51),
        cursor: opts.show_cursor,
        audio,
        intermediate: animated,
        log: dir.join(format!("rec-{pid}-ffmpeg.log")),
    };

    let mut last_err = anyhow!("nothing to record");
    for source in sources {
        let plan = Plan { source, ..base.clone() };
        let mut child = match spawn(&plan, &video_out) {
            Ok(c) => c,
            Err(e) => {
                last_err = e;
                continue;
            }
        };
        // The sound starts with the video, so the two stay in step.
        #[cfg(windows)]
        let tracks = if win_audio.is_some() { super::wasapi::start_tracks(opts.system_audio, opts.microphone) } else { Vec::new() };
        std::thread::sleep(Duration::from_millis(500));
        if !matches!(child.try_wait(), Ok(None)) {
            let _ = child.kill();
            let _ = child.wait();
            #[cfg(windows)]
            drop(tracks);
            let _ = std::fs::remove_file(&video_out);
            last_err = anyhow!("ffmpeg: {}", last_line(&plan.log));
            log::info!("recording with {:?} failed ({last_err:#}); trying the next way", plan.source);
            continue;
        }
        log::info!("recording with {:?}, encoder {}", plan.source, plan.hw.map(|h| h.name()).unwrap_or("software"));
        let mut rec = Recorder::from_parts(vec![child], opts.clone(), intermediate.clone(), None, StopMode::FfmpegQ);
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
    Err(last_err.context("cannot start recording"))
}

/// The ways to grab `region`, best first.
#[cfg(windows)]
fn sources(region: Rect, _layout: &captare_core::Layout, _monitor: &captare_core::Monitor, hw: Option<Hw>) -> Vec<Source> {
    // gdigrab and ddagrab take physical pixels.
    let p = crate::win::to_screen_pixels(region);
    let p = Rect::new(p.x, p.y, even(p.w).max(2), even(p.h).max(2));
    let mut v = Vec::new();
    let inside = |o: &Rect| o.w > 0 && p.x >= o.x && p.y >= o.y && p.x + p.w <= o.x + o.w && p.y + p.h <= o.y + o.h;
    if let Some((i, o)) = crate::win::dxgi_outputs().iter().enumerate().find(|(_, o)| inside(o)) {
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
fn sources(region: Rect, layout: &captare_core::Layout, monitor: &captare_core::Monitor, _hw: Option<Hw>) -> Vec<Source> {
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
            return if works(h, codec) { Ok(Some(h)) } else { bail!("{} is not available on this computer (pick Auto or Software)", h.name()) };
        }
        Ok([Hw::Nvenc, Hw::Amf, Hw::Qsv].into_iter().find(|h| works(*h, codec)))
    }
    #[cfg(target_os = "macos")]
    {
        if enc == VideoEncoder::Software {
            return Ok(None);
        }
        Ok(works(Hw::VideoToolbox, codec).then_some(Hw::VideoToolbox))
    }
}

/// Test the hardware encoders in the background, so the first recording starts at once.
pub(super) fn warm_up(enc: VideoEncoder, codec: VideoCodec) {
    if enc == VideoEncoder::Software {
        return;
    }
    let _ = std::thread::Builder::new().name("captare-encoder-probe".into()).spawn(move || {
        let _ = resolve_hw(enc, codec);
    });
}

/// Whether `hw` encodes `codec` here: a three-frame test encode, remembered.
fn works(hw: Hw, codec: VideoCodec) -> bool {
    static SEEN: Mutex<Vec<(&'static str, bool)>> = Mutex::new(Vec::new());
    let name = hw.encoder(codec);
    if let Some(ok) = SEEN.lock().ok().and_then(|s| s.iter().find(|(n, _)| *n == name).map(|(_, ok)| *ok)) {
        return ok;
    }
    let ok = (|| -> Result<bool> {
        let mut c = Command::new(ffmpeg()?);
        c.args(["-hide_banner", "-loglevel", "error", "-nostdin", "-f", "lavfi", "-i", "color=black:s=256x256:r=30", "-frames:v", "3"]);
        c.args(video_args(Some(hw), codec, 23, 30, false));
        c.args(["-f", "null", "-"]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        no_window(&mut c);
        Ok(c.status()?.success())
    })()
    .unwrap_or(false);
    log::info!("video encoder {name}: {}", if ok { "works" } else { "not available" });
    if let Ok(mut s) = SEEN.lock() {
        s.push((name, ok));
    }
    ok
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
            VideoFormat::Mp4 => c.args(["-movflags", "+faststart", "-f", "mp4"]),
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
    c.spawn().context("starting ffmpeg")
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
