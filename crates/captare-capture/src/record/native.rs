//! Windows (gdigrab) and macOS (avfoundation) recording through ffmpeg. On Windows the
//! sound (system and microphone) is recorded with WASAPI beside the video and muxed in
//! when the recording stops (see [`super::wasapi`]).

use std::process::{Command, Stdio};

use anyhow::{anyhow, bail, Context, Result};
use captare_core::config::{VideoEncoder, VideoFormat};
#[cfg(target_os = "macos")]
use captare_core::Rect;

use super::{even, ffmpeg, is_animated_image, Recorder, RecordingOptions, StopMode};
use crate::Backend;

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
    let target = opts.region.or(window);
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
    let intermediate = if is_animated_image(opts.format) {
        let dir = crate::util::runtime_dir()?;
        Some(dir.join(format!("rec-{}.ts", std::process::id())))
    } else {
        None
    };
    // macOS: the microphone through avfoundation (system sound needs a loopback driver).
    #[cfg(target_os = "macos")]
    let audio = !is_animated_image(opts.format) && opts.microphone;
    #[cfg(windows)]
    let audio = false;
    // Windows: WASAPI tracks beside the video, which then goes to a temporary file.
    #[cfg(windows)]
    let win_audio = (!is_animated_image(opts.format) && (opts.system_audio || opts.microphone))
        .then(|| -> Result<std::path::PathBuf> {
            let ext = match opts.format {
                VideoFormat::Mkv => "mkv",
                VideoFormat::Webm => "webm",
                _ => "mp4",
            };
            Ok(crate::util::runtime_dir()?.join(format!("rec-{}-video.{ext}", std::process::id())))
        })
        .transpose()?;
    let fps = opts.fps.to_string();
    let q = opts.quality.min(51).to_string();

    let mut c = Command::new(ffmpeg()?);
    c.args(["-hide_banner", "-loglevel", "error", "-y"]);

    #[cfg(windows)]
    {
        // gdigrab takes physical virtual-screen pixels.
        let region = crate::win::to_screen_pixels(region);
        c.args(["-f", "gdigrab", "-framerate", &fps, "-draw_mouse", if opts.show_cursor { "1" } else { "0" }]);
        c.args(["-offset_x", &region.x.to_string(), "-offset_y", &region.y.to_string()]);
        c.args(["-video_size", &format!("{}x{}", even(region.w), even(region.h)), "-i", "desktop"]);
    }
    #[cfg(target_os = "macos")]
    {
        let idx = layout.monitors.iter().position(|m| m.name == monitor.name).unwrap_or(0);
        let input = if audio { format!("Capture screen {idx}:0") } else { format!("Capture screen {idx}:none") };
        c.args(["-f", "avfoundation", "-capture_cursor", if opts.show_cursor { "1" } else { "0" }, "-framerate", &fps, "-i", &input]);
        // Crop in the display's physical pixels.
        let s = monitor.scale_xy().0;
        let crop = Rect::new(
            ((region.x - monitor.logical.x) as f64 * s).round() as i32,
            ((region.y - monitor.logical.y) as f64 * s).round() as i32,
            even((region.w as f64 * s).round() as i32),
            even((region.h as f64 * s).round() as i32),
        );
        c.args(["-vf", &format!("crop={}:{}:{}:{}", crop.w, crop.h, crop.x, crop.y)]);
    }

    let hw = match opts.encoder {
        VideoEncoder::Nvenc => Some("h264_nvenc"),
        #[cfg(target_os = "macos")]
        VideoEncoder::Auto => Some("h264_videotoolbox"),
        _ => None,
    };
    if intermediate.is_some() {
        c.args(["-c:v", "libx264", "-qp", "0", "-preset", "ultrafast", "-f", "mpegts"]);
    } else {
        match (opts.format, hw) {
            (VideoFormat::Webm, _) => {
                c.args(["-c:v", "libvpx-vp9", "-b:v", "0", "-crf", &q, "-deadline", "realtime", "-cpu-used", "8", "-row-mt", "1"]);
                if audio {
                    c.args(["-c:a", "libopus"]);
                }
            }
            (_, Some(enc)) => {
                c.args(["-c:v", enc, "-q:v", &q]);
            }
            _ => {
                c.args(["-c:v", "libx264", "-crf", &q, "-preset", "veryfast", "-pix_fmt", "yuv420p"]);
            }
        }
        if audio && opts.format != VideoFormat::Webm {
            c.args(["-c:a", "aac", "-b:a", "160k"]);
        }
        match opts.format {
            VideoFormat::Mp4 => c.args(["-movflags", "+faststart", "-f", "mp4"]),
            VideoFormat::Mkv => c.args(["-f", "matroska"]),
            VideoFormat::Webm => c.args(["-f", "webm"]),
            _ => &mut c,
        };
    }
    #[cfg(windows)]
    let video_out = intermediate.as_ref().or(win_audio.as_ref()).unwrap_or(&opts.output);
    #[cfg(target_os = "macos")]
    let video_out = intermediate.as_ref().unwrap_or(&opts.output);
    c.arg(super::path_arg(video_out));
    c.stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        c.creation_flags(CREATE_NO_WINDOW);
    }
    let child = c.spawn().context("starting ffmpeg")?;
    #[cfg(windows)]
    let tracks = if win_audio.is_some() { super::wasapi::start_tracks(opts.system_audio, opts.microphone) } else { Vec::new() };
    let mut rec = Recorder::from_parts(vec![child], opts, intermediate, None, StopMode::FfmpegQ);
    #[cfg(windows)]
    if let Some(video) = win_audio {
        rec.audio = Some(super::wasapi::AudioMux { video, tracks });
    }
    std::thread::sleep(std::time::Duration::from_millis(500));
    if !rec.is_running() {
        rec.abort();
        bail!("ffmpeg exited immediately");
    }
    Ok(rec)
}
