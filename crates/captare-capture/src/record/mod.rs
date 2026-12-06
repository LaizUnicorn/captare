//! Screen recording.
//!
//! * Wayland: ScreenCast portal → PipeWire → `gst-launch-1.0` (VA-API / x264 H.264 +
//!   AAC in MPEG-TS) piped into `ffmpeg` for muxing/transcoding. The portal restore token
//!   is persisted so the permission dialog only appears once per source.
//! * X11: `ffmpeg -f x11grab` (+ PulseAudio/PipeWire-pulse audio).
//! * Windows: `ffmpeg -f gdigrab`, sound through WASAPI muxed in at the end. macOS:
//!   `ffmpeg -f avfoundation`.
//!
//! GIF, APNG and animated WebP are produced from a near-lossless intermediate with a
//! two-pass palette conversion when the recording stops.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use captare_core::config::{VideoEncoder, VideoFormat};
use captare_core::Rect;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(any(windows, target_os = "macos"))]
mod native;
#[cfg(windows)]
mod wasapi;

#[derive(Debug, Clone)]
pub struct RecordingOptions {
    /// Logical region to record. `None` records the chosen monitor/window whole.
    pub region: Option<Rect>,
    /// Monitor (connector name) to record when `region` is `None`.
    pub monitor: Option<String>,
    /// Record a window (Wayland: the portal lets the user pick it).
    pub window: bool,
    pub format: VideoFormat,
    pub encoder: VideoEncoder,
    pub fps: u32,
    /// CRF/QP-like quality, 0 (best) – 51.
    pub quality: u32,
    pub show_cursor: bool,
    pub system_audio: bool,
    pub microphone: bool,
    /// Stop automatically after this many seconds (0 = unlimited).
    pub max_duration_secs: u32,
    pub output: PathBuf,
}

impl Default for RecordingOptions {
    fn default() -> Self {
        Self {
            region: None,
            monitor: None,
            window: false,
            format: VideoFormat::Mp4,
            encoder: VideoEncoder::Auto,
            fps: 30,
            quality: 23,
            show_cursor: true,
            system_audio: false,
            microphone: false,
            max_duration_secs: 0,
            output: PathBuf::from("recording.mp4"),
        }
    }
}

pub(crate) fn is_animated_image(f: VideoFormat) -> bool {
    matches!(f, VideoFormat::Gif | VideoFormat::Apng | VideoFormat::Webp)
}

/// A running recording.
pub struct Recorder {
    procs: Vec<Child>,
    started: Instant,
    opts: RecordingOptions,
    /// Intermediate file for animated formats.
    intermediate: Option<PathBuf>,
    /// Graceful stop already requested (max duration reached).
    stopping: bool,
    /// Keeps platform session state (portal session/connection) alive.
    #[allow(dead_code)]
    keepalive: Option<Box<dyn std::any::Any + Send>>,
    /// How to request a graceful stop of `procs[0]`.
    stop_mode: StopMode,
    /// Windows: sound recorded beside the video, muxed in when it stops.
    #[cfg(windows)]
    audio: Option<wasapi::AudioMux>,
}

#[derive(Debug, Clone, Copy)]
#[allow(dead_code)]
pub(crate) enum StopMode {
    /// Send SIGINT (gst-launch with `-e` emits EOS; ffmpeg finalizes).
    Interrupt,
    /// Write `q` to ffmpeg's stdin.
    FfmpegQ,
}

impl Recorder {
    pub fn start(opts: RecordingOptions) -> Result<Recorder> {
        if opts.fps == 0 || opts.fps > 240 {
            bail!("invalid frame rate {}", opts.fps);
        }
        if let Some(r) = &opts.region
            && (r.w < 2 || r.h < 2)
        {
            bail!("recording region is too small");
        }
        if let Some(dir) = opts.output.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        }
        #[cfg(target_os = "linux")]
        {
            linux::start(opts)
        }
        #[cfg(any(windows, target_os = "macos"))]
        {
            native::start(opts)
        }
    }

    pub(crate) fn from_parts(
        procs: Vec<Child>,
        opts: RecordingOptions,
        intermediate: Option<PathBuf>,
        keepalive: Option<Box<dyn std::any::Any + Send>>,
        stop_mode: StopMode,
    ) -> Recorder {
        Recorder {
            procs,
            started: Instant::now(),
            opts,
            intermediate,
            stopping: false,
            keepalive,
            stop_mode,
            #[cfg(windows)]
            audio: None,
        }
    }

    pub fn elapsed(&self) -> Duration {
        self.started.elapsed()
    }

    pub fn options(&self) -> &RecordingOptions {
        &self.opts
    }

    /// `false` once the pipeline has exited (error, source closed, or max duration
    /// reached). Call [`Recorder::stop`] afterwards to finalize the file.
    pub fn is_running(&mut self) -> bool {
        if self.opts.max_duration_secs > 0 && !self.stopping && self.elapsed().as_secs() >= self.opts.max_duration_secs as u64 {
            self.request_stop();
            self.stopping = true;
        }
        if self.stopping {
            return false;
        }
        self.procs.iter_mut().all(|c| matches!(c.try_wait(), Ok(None)))
    }

    fn request_stop(&mut self) {
        let Some(first) = self.procs.first_mut() else { return };
        match self.stop_mode {
            StopMode::Interrupt => {
                #[cfg(unix)]
                // SAFETY: sending a signal to our own child's pid.
                unsafe {
                    libc::kill(first.id() as i32, libc::SIGINT);
                }
                #[cfg(not(unix))]
                let _ = first.kill();
            }
            StopMode::FfmpegQ => {
                use std::io::Write;
                if let Some(stdin) = first.stdin.as_mut() {
                    let _ = stdin.write_all(b"q");
                    let _ = stdin.flush();
                }
                drop(first.stdin.take());
            }
        }
    }

    /// Stop gracefully and return the finished file.
    pub fn stop(mut self) -> Result<PathBuf> {
        if !self.stopping {
            self.request_stop();
        }
        let deadline = Instant::now() + Duration::from_secs(30);
        let mut failed = None;
        for c in self.procs.iter_mut() {
            loop {
                match c.try_wait() {
                    Ok(Some(st)) => {
                        if !st.success() && failed.is_none() {
                            failed = Some(st);
                        }
                        break;
                    }
                    Ok(None) if Instant::now() > deadline => {
                        let _ = c.kill();
                        let _ = c.wait();
                        break;
                    }
                    Ok(None) => std::thread::sleep(Duration::from_millis(50)),
                    Err(_) => break,
                }
            }
        }
        drop(self.keepalive.take());
        #[cfg(windows)]
        let audio = self.audio.take();
        #[cfg(windows)]
        let produced = self.intermediate.clone().or_else(|| audio.as_ref().map(|a| a.video.clone())).unwrap_or_else(|| self.opts.output.clone());
        #[cfg(not(windows))]
        let produced = self.intermediate.clone().unwrap_or_else(|| self.opts.output.clone());
        let ok = std::fs::metadata(&produced).map(|m| m.len() > 0).unwrap_or(false);
        if !ok {
            if let Some(i) = &self.intermediate {
                let _ = std::fs::remove_file(i);
            }
            #[cfg(windows)]
            if let Some(a) = audio {
                a.discard();
            }
            return Err(anyhow!("recording failed{}", failed.map(|s| format!(" ({s})")).unwrap_or_default()));
        }
        if let Some(tmp) = self.intermediate.take() {
            let r = convert_animated(&tmp, &self.opts.output, self.opts.format, self.opts.fps);
            let _ = std::fs::remove_file(&tmp);
            r?;
        }
        #[cfg(windows)]
        if let Some(a) = audio {
            a.finish(&self.opts.output, self.opts.format)?;
        }
        Ok(self.opts.output.clone())
    }

    /// Stop immediately and delete any output.
    pub fn abort(mut self) {
        for c in self.procs.iter_mut() {
            let _ = c.kill();
            let _ = c.wait();
        }
        drop(self.keepalive.take());
        if let Some(i) = &self.intermediate {
            let _ = std::fs::remove_file(i);
        }
        #[cfg(windows)]
        if let Some(a) = self.audio.take() {
            a.discard();
        }
        let _ = std::fs::remove_file(&self.opts.output);
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        // Never leave encoders running if the caller forgets to stop.
        for c in self.procs.iter_mut() {
            if matches!(c.try_wait(), Ok(None)) {
                let _ = c.kill();
                let _ = c.wait();
            }
        }
    }
}

pub(crate) fn ffmpeg() -> Result<PathBuf> {
    #[cfg(windows)]
    {
        if let Ok(exe) = std::env::current_exe() {
            let side = exe.with_file_name("ffmpeg.exe");
            if side.is_file() {
                return Ok(side);
            }
        }
        if let Some(p) = crate::util::which("ffmpeg.exe") {
            return Ok(p);
        }
    }
    crate::util::which("ffmpeg").ok_or_else(|| anyhow!("ffmpeg not found in PATH (required for recording)"))
}

/// A file path as an ffmpeg argument: always absolute, so a relative output directory
/// or a name starting with `-` (or containing `proto:`) is never read as an option or
/// protocol.
pub(crate) fn path_arg(p: &Path) -> std::ffi::OsString {
    std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf()).into_os_string()
}

/// Two-pass palette GIF / APNG / animated WebP from an intermediate video.
pub(crate) fn convert_animated(input: &Path, output: &Path, format: VideoFormat, fps: u32) -> Result<()> {
    let fps = fps.clamp(1, 50);
    let mut cmd = Command::new(ffmpeg()?);
    cmd.args(["-hide_banner", "-loglevel", "error", "-nostdin", "-y", "-i"]).arg(path_arg(input));
    match format {
        VideoFormat::Gif => {
            cmd.args([
                "-vf",
                &format!("fps={fps},split[a][b];[a]palettegen=stats_mode=diff[p];[b][p]paletteuse=dither=bayer:bayer_scale=5:diff_mode=rectangle"),
                "-loop",
                "0",
                "-f",
                "gif",
            ]);
        }
        VideoFormat::Apng => {
            cmd.args(["-vf", &format!("fps={fps}"), "-plays", "0", "-f", "apng"]);
        }
        VideoFormat::Webp => {
            cmd.args(["-vf", &format!("fps={fps}"), "-c:v", "libwebp_anim", "-lossless", "0", "-q:v", "75", "-loop", "0", "-f", "webp"]);
        }
        _ => bail!("not an animated image format"),
    }
    cmd.arg(path_arg(output)).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped());
    let out = cmd.output().context("running ffmpeg")?;
    if !out.status.success() {
        bail!("ffmpeg conversion failed: {}", String::from_utf8_lossy(&out.stderr).lines().last().unwrap_or(""));
    }
    Ok(())
}

/// ffmpeg output arguments for the final container when the input is H.264/AAC.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn ffmpeg_output_args(format: VideoFormat, quality: u32, has_audio: bool) -> Vec<String> {
    let q = quality.min(51).to_string();
    let mut a: Vec<String> = Vec::new();
    match format {
        VideoFormat::Mp4 => {
            a.extend(["-c", "copy", "-movflags", "+faststart"].map(String::from));
            if has_audio {
                a.extend(["-bsf:a", "aac_adtstoasc"].map(String::from));
            }
            a.extend(["-f", "mp4"].map(String::from));
        }
        VideoFormat::Mkv => a.extend(["-c", "copy", "-f", "matroska"].map(String::from)),
        VideoFormat::Webm => {
            a.extend(
                ["-c:v", "libvpx-vp9", "-b:v", "0", "-crf", &q, "-deadline", "realtime", "-cpu-used", "8", "-row-mt", "1"]
                    .map(String::from),
            );
            if has_audio {
                a.extend(["-c:a", "libopus", "-b:a", "128k"].map(String::from));
            }
            a.extend(["-f", "webm"].map(String::from));
        }
        // Animated formats: keep the intermediate as MPEG-TS.
        _ => a.extend(["-c", "copy", "-f", "mpegts"].map(String::from)),
    }
    a
}

/// Round down to even (H.264 4:2:0 requires even dimensions).
pub(crate) fn even(v: i32) -> i32 {
    (v / 2) * 2
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_args() {
        let a = ffmpeg_output_args(VideoFormat::Mp4, 23, true);
        assert!(a.contains(&"aac_adtstoasc".to_string()));
        let w = ffmpeg_output_args(VideoFormat::Webm, 30, false);
        assert!(w.contains(&"libvpx-vp9".to_string()) && !w.contains(&"libopus".to_string()));
        assert_eq!(even(1081), 1080);
        assert!(is_animated_image(VideoFormat::Gif));
    }
}
