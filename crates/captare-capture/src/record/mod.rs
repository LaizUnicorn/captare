//! Screen recording.
//!
//! * Wayland: ScreenCast portal → PipeWire → `captare-media record --source pipewire`. The
//!   portal restore token is persisted so the permission dialog only appears once per source.
//! * X11: `captare-media record --source x11`. On Linux the helper also writes the sound
//!   (pulse: the default output's monitor, the default input) raw beside the video.
//! * Windows: `captare-media record` with Desktop Duplication (falling back to GDI for
//!   regions across monitors), hardware encoders found by a probe, sound through WASAPI
//!   muxed in at the end (`captare-media mux-sound`). macOS: not supported.
//!
//! Pausing (Windows, Linux) ends the current helper run and resuming starts a new one
//! into the next segment; the segments are joined without re-encoding when it stops.
//!
//! GIF, APNG and animated WebP are made from a lossless intermediate (`captare-media
//! animate`, the same two-pass palette conversion ffmpeg did) when the recording stops.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use captare_core::config::{VideoCodec, VideoEncoder, VideoFormat};
use captare_core::Rect;

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
mod area;
mod finish;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(any(windows, target_os = "macos"))]
mod native;
#[cfg(windows)]
mod wasapi;
#[cfg(target_os = "linux")]
use linux::AudioMux;
#[cfg(windows)]
use wasapi::AudioMux;

pub use finish::{Finished, Kept, list};
use finish::{keep_beside, playable, replace_file, temp_id, wait_at_most, wait_writer};

/// A sound source of a recording. Where there is one value for each, they are in this
/// order (`source as usize`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SoundSource {
    System,
    Microphone,
}

impl SoundSource {
    /// Each source, in that order.
    pub const ALL: [SoundSource; 2] = [SoundSource::System, SoundSource::Microphone];

    /// Its name in the names of its raw files.
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    pub(crate) fn file_name(self) -> &'static str {
        match self {
            SoundSource::System => "system",
            SoundSource::Microphone => "mic",
        }
    }
}

/// Which devices the sound comes from, and how loud it is recorded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SoundOptions {
    /// The output whose sound is recorded (empty: the default one), by [`SoundDevice::id`].
    pub system_device: String,
    /// The same for the microphone.
    pub microphone_device: String,
    /// In percent; 100 is as it is.
    pub system_volume: u32,
    pub microphone_volume: u32,
}

impl Default for SoundOptions {
    fn default() -> Self {
        SoundOptions { system_device: String::new(), microphone_device: String::new(), system_volume: 100, microphone_volume: 100 }
    }
}

impl SoundOptions {
    /// The device and volume (1 is as it is) of a source.
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    pub(crate) fn of(&self, s: SoundSource) -> (&str, f64) {
        let (device, volume) = match s {
            SoundSource::System => (&self.system_device, self.system_volume),
            SoundSource::Microphone => (&self.microphone_device, self.microphone_volume),
        };
        (device, volume.min(400) as f64 / 100.0)
    }
}

/// A device sound can be recorded from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SoundDevice {
    pub source: SoundSource,
    pub id: String,
    pub name: String,
}

/// The outputs and microphones there are now.
pub fn sound_devices() -> Result<Vec<SoundDevice>> {
    #[cfg(windows)]
    {
        wasapi::devices()
    }
    #[cfg(target_os = "linux")]
    {
        let mut c = Command::new(media()?);
        c.arg("sounds").stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let out = run_logged(&mut c)?;
        if !out.status.success() {
            bail!("{}", String::from_utf8_lossy(&out.stderr).trim());
        }
        Ok(String::from_utf8_lossy(&out.stdout).lines().filter_map(device_line).collect())
    }
    #[cfg(target_os = "macos")]
    {
        Ok(Vec::new())
    }
}

/// A line of `captare-media sounds`: output or input, ID, name.
#[cfg(any(target_os = "linux", test))]
fn device_line(line: &str) -> Option<SoundDevice> {
    let mut parts = line.splitn(3, '\t');
    let source = match parts.next()? {
        "output" => SoundSource::System,
        "input" => SoundSource::Microphone,
        _ => return None,
    };
    Some(SoundDevice { source, id: parts.next()?.into(), name: parts.next()?.into() })
}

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
    /// MP4/MKV video codec.
    pub codec: VideoCodec,
    pub fps: u32,
    /// CRF/QP-like quality, 0 (best) - 51.
    pub quality: u32,
    pub show_cursor: bool,
    pub system_audio: bool,
    pub microphone: bool,
    /// The sound begins switched off (it can be switched on while recording).
    pub sound_off: bool,
    /// The devices and volumes of the sound.
    pub sound: SoundOptions,
    /// Only the sound is recorded, into an M4A file.
    pub audio_only: bool,
    /// With `window`: this one ([`crate::WindowInfo::id`]) rather than the focused one, while
    /// it is there.
    pub window_id: Option<String>,
    /// Windows: with `window`, the video stays on the window when it is moved.
    pub follow_window: bool,
    /// Stop automatically after this many seconds (0 = unlimited).
    pub max_duration_secs: u32,
    /// How the pictures are enlarged (the screen's own pixels by default).
    pub upscale: Upscale,
    pub output: PathBuf,
}

/// How a recording is enlarged: `factor` times the screen's pixels (1 to 4), `sharp`
/// keeping hard pixel edges or blending them.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Upscale {
    pub factor: f64,
    pub sharp: bool,
}

impl Default for Upscale {
    fn default() -> Self {
        Upscale { factor: 1.0, sharp: true }
    }
}

impl Upscale {
    /// The helper's `--scale` options (none at the screen's own size).
    pub(crate) fn args(self) -> Vec<String> {
        if self.factor.is_nan() || self.factor <= 1.0 {
            return Vec::new();
        }
        vec!["--scale".into(), format!("{}", self.factor.min(4.0)), "--scale-filter".into(), (if self.sharp { "sharp" } else { "smooth" }).into()]
    }
}

impl Default for RecordingOptions {
    fn default() -> Self {
        Self {
            region: None,
            monitor: None,
            window: false,
            format: VideoFormat::Mp4,
            encoder: VideoEncoder::Auto,
            codec: VideoCodec::H264,
            fps: 30,
            quality: 23,
            show_cursor: true,
            system_audio: false,
            microphone: false,
            sound_off: false,
            sound: SoundOptions::default(),
            audio_only: false,
            window_id: None,
            follow_window: false,
            max_duration_secs: 0,
            upscale: Upscale::default(),
            output: PathBuf::from("recording.mp4"),
        }
    }
}

impl RecordingOptions {
    /// Which sources are heard when the recording begins, as (system, microphone): those
    /// asked for. Only the sound is never off, and records the system's when none is asked
    /// for.
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    pub(crate) fn heard(&self) -> [bool; 2] {
        if self.audio_only {
            [self.system_audio || !self.microphone, self.microphone]
        } else {
            [self.system_audio && !self.sound_off, self.microphone && !self.sound_off]
        }
    }

    /// Whether the recording begins with sound.
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    pub(crate) fn sound_on(&self) -> bool {
        self.heard() != [false; 2]
    }
}

/// Find out in the background which hardware encoder works here, so the first recording
/// starts without waiting for it.
pub fn warm_up(encoder: VideoEncoder, codec: VideoCodec) {
    #[cfg(any(windows, target_os = "macos"))]
    native::warm_up(encoder, codec);
    #[cfg(target_os = "linux")]
    let _ = (encoder, codec);
}

pub(crate) fn is_animated_image(f: VideoFormat) -> bool {
    matches!(f, VideoFormat::Gif | VideoFormat::Apng | VideoFormat::Webp)
}

/// Starts the recorder again into the given file (to resume after a pause).
/// Starts another run; gives it with the time of its first picture.
pub(crate) type Respawn = Box<dyn FnMut(&Path) -> Result<(Child, Instant)> + Send>;

/// A running recording.
pub struct Recorder {
    /// In the names of its temporary files.
    id: String,
    procs: Vec<Child>,
    started: Instant,
    /// Paused since then (the recorder run of the last segment has ended).
    paused_at: Option<Instant>,
    /// Time spent paused before the current pause.
    paused_total: Duration,
    /// Set where pausing is possible.
    respawn: Option<Respawn>,
    /// The video files of the runs so far, in order; the first is the file the
    /// recorder would have written without pauses.
    segments: Vec<PathBuf>,
    /// Temporary files removed when the recording ends (the recorder's log).
    cleanup: Vec<PathBuf>,
    opts: RecordingOptions,
    /// Intermediate file for animated formats.
    intermediate: Option<PathBuf>,
    /// Graceful stop already requested (max duration reached).
    stopping: bool,
    /// A process of this recording failed or had to be killed: its file is checked before
    /// it counts as saved.
    failed: Option<String>,
    /// The file with the recorder's messages, quoted in the log when it fails.
    messages: Option<PathBuf>,
    /// Sound sources asked for that could not be started.
    missing_sound: Vec<SoundSource>,
    /// The same for sound switched on while recording, until it is asked for.
    late_missing: Arc<Mutex<Vec<SoundSource>>>,
    /// Keeps platform session state (portal session/connection) alive.
    #[allow(dead_code)]
    keepalive: Option<Box<dyn std::any::Any + Send>>,
    /// How to request a graceful stop of `procs[0]`.
    stop_mode: StopMode,
    /// Windows, Linux: sound recorded beside the video, muxed in when it stops.
    #[cfg(any(windows, target_os = "linux"))]
    audio: Option<AudioMux>,
}

#[derive(Debug, Clone, Copy)]
#[allow(dead_code)]
pub(crate) enum StopMode {
    /// Send SIGINT.
    Interrupt,
    /// Write `q` to the recorder's stdin (captare-media finishes its file).
    Quit,
}

/// What a recording needs from the desktop before it can start: on Wayland the screen
/// cast the user agreed to in the portal's dialog. Elsewhere it holds nothing. Dropping it
/// gives the screen cast up.
pub struct Prepared {
    #[cfg(target_os = "linux")]
    cast: Option<linux::Prepared>,
}

impl Prepared {
    /// Nothing asked for yet: [`Recorder::start_prepared`] asks for itself.
    pub fn none() -> Prepared {
        Prepared {
            #[cfg(target_os = "linux")]
            cast: None,
        }
    }

    /// The part of the desktop the video will show (logical), when the desktop decided it
    /// (the screen shared in the portal's dialog).
    pub fn area(&self) -> Option<Rect> {
        #[cfg(target_os = "linux")]
        {
            self.cast.as_ref().and_then(|c| c.area())
        }
        #[cfg(not(target_os = "linux"))]
        {
            None
        }
    }
}

/// Ask the desktop for what a recording with `opts` needs, before the countdown: on Wayland
/// this shows the portal's dialog to choose a screen or window, so the countdown counts down
/// to the recording itself. Elsewhere it returns at once.
pub fn prepare(opts: &RecordingOptions) -> Result<Prepared> {
    #[cfg(target_os = "linux")]
    {
        if opts.audio_only {
            return Ok(Prepared::none());
        }
        Ok(Prepared { cast: linux::prepare(opts)? })
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = opts;
        Ok(Prepared::none())
    }
}

impl Recorder {
    pub fn start(opts: RecordingOptions) -> Result<Recorder> {
        Recorder::start_prepared(opts, Prepared::none())
    }

    /// [`Recorder::start`] with what [`prepare`] got from the desktop.
    pub fn start_prepared(mut opts: RecordingOptions, prepared: Prepared) -> Result<Recorder> {
        if opts.audio_only {
            // The pictures are black, small and thrown away: only their number counts, which
            // keeps the sound in step across pauses.
            opts = RecordingOptions { region: None, monitor: None, window: false, format: VideoFormat::Mp4, encoder: VideoEncoder::Software, codec: VideoCodec::H264, fps: 10, quality: 51, upscale: Upscale::default(), sound_off: false, ..opts };
            let wanted = opts.heard().into_iter().filter(|on| *on).count();
            let rec = Recorder::run(opts, prepared)?;
            if rec.missing_sound.len() == wanted {
                rec.abort();
                bail!("no sound device works, so there is nothing to record");
            }
            return Ok(rec);
        }
        Recorder::run(opts, prepared)
    }

    fn run(opts: RecordingOptions, prepared: Prepared) -> Result<Recorder> {
        log::debug!(
            "starting a recording: {}, {:?} ({:?}, encoder {:?}), {} fps, quality {}, cursor: {}, system sound: {}, microphone: {}, at most {} s (0: no limit), to {}",
            match (&opts.region, &opts.monitor) {
                _ if opts.audio_only => "only the sound".into(),
                (Some(r), _) => format!("area {}", crate::util::rect_text(r)),
                (None, _) if opts.window => "a window".into(),
                (None, Some(m)) => format!("monitor {m}"),
                (None, None) => "the screen".into(),
            },
            opts.format,
            opts.codec,
            opts.encoder,
            opts.fps,
            opts.quality,
            opts.show_cursor,
            opts.system_audio,
            opts.microphone,
            opts.max_duration_secs,
            opts.output.display()
        );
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
            linux::start(opts, prepared.cast)
        }
        #[cfg(any(windows, target_os = "macos"))]
        {
            let _ = prepared;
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
            id: temp_id(),
            procs,
            started: Instant::now(),
            paused_at: None,
            paused_total: Duration::ZERO,
            respawn: None,
            segments: Vec::new(),
            cleanup: Vec::new(),
            opts,
            intermediate,
            stopping: false,
            failed: None,
            messages: None,
            missing_sound: Vec::new(),
            late_missing: Arc::default(),
            keepalive,
            stop_mode,
            #[cfg(any(windows, target_os = "linux"))]
            audio: None,
        }
    }

    /// Recorded time, without the time spent paused.
    pub fn elapsed(&self) -> Duration {
        let paused = self.paused_total + self.paused_at.map(|p| p.elapsed()).unwrap_or_default();
        self.started.elapsed().saturating_sub(paused)
    }

    /// Allow pausing: `first` is the file the first run writes, `respawn` starts a run.
    #[cfg_attr(target_os = "linux", allow(dead_code))]
    pub(crate) fn set_respawn(&mut self, first: PathBuf, respawn: Respawn) {
        self.segments = vec![first];
        self.respawn = Some(respawn);
    }

    /// Remove `path` when the recording ends.
    #[cfg_attr(target_os = "linux", allow(dead_code))]
    pub(crate) fn remove_at_end(&mut self, path: PathBuf) {
        self.cleanup.push(path);
    }

    /// Sound sources asked for that are not being recorded (no such device).
    pub fn missing_sound(&self) -> &[SoundSource] {
        &self.missing_sound
    }

    /// Sources that could not be started when they were switched on, since last asked. They
    /// are switched off again, so switching one on tries it again.
    pub fn take_late_missing(&mut self) -> Vec<SoundSource> {
        let missing = self.late_missing.lock().map(|mut m| std::mem::take(&mut *m)).unwrap_or_default();
        #[cfg(windows)]
        let missing = [missing, self.audio.as_mut().map(|a| a.take_failed(false)).unwrap_or_default()].concat();
        for &source in &missing {
            self.set_sound(source, false);
        }
        missing
    }

    /// Which sources are switched on, as (system, microphone); `None` where there is no
    /// sound to switch (animations, macOS).
    pub fn sound(&self) -> Option<[bool; 2]> {
        #[cfg(any(windows, target_os = "linux"))]
        {
            self.audio.as_ref().map(|a| a.is_on())
        }
        #[cfg(not(any(windows, target_os = "linux")))]
        {
            None
        }
    }

    /// Switch one source on or off from here on; the video has silence from it where it is
    /// off.
    pub fn set_sound(&mut self, source: SoundSource, on: bool) {
        #[cfg(any(windows, target_os = "linux"))]
        if let Some(a) = self.audio.as_mut().filter(|a| a.is_on()[source as usize] != on) {
            log::info!("recording {source:?} sound switched {}", if on { "on" } else { "off" });
            // A report that it was missing, not yet read, is about an earlier try.
            if on && let Ok(mut m) = self.late_missing.lock() {
                m.retain(|&s| s != source);
            }
            #[cfg(windows)]
            {
                let missing = a.set_on(source, on);
                if let Ok(mut m) = self.late_missing.lock() {
                    m.extend(missing);
                }
            }
            #[cfg(target_os = "linux")]
            a.set_on(source, on, self.procs.last_mut().and_then(|c| c.stdin.as_mut()));
        }
        #[cfg(not(any(windows, target_os = "linux")))]
        let _ = (source, on);
    }

    /// Whether [`Recorder::pause`] works here.
    pub fn can_pause(&self) -> bool {
        self.respawn.is_some()
    }

    pub fn is_paused(&self) -> bool {
        self.paused_at.is_some()
    }

    /// Pause: finish the current run so its file is complete. The sound pauses too.
    pub fn pause(&mut self) -> Result<()> {
        if self.paused_at.is_some() || self.stopping {
            return Ok(());
        }
        if self.respawn.is_none() {
            bail!("pausing is not supported here");
        }
        #[cfg(windows)]
        if let Some(a) = &mut self.audio {
            a.pause();
        }
        self.paused_at = Some(Instant::now());
        self.request_stop();
        if let Some(mut c) = self.procs.pop() {
            let ended = wait_writer(&mut c);
            self.note_end(ended);
        }
        #[cfg(windows)]
        if let Some(a) = &mut self.audio {
            // The sound of this part is made as long as its pictures.
            let pictures = self.messages.as_deref().and_then(pictures_recorded);
            a.part_recorded(pictures.map(|n| Duration::from_secs_f64(n as f64 / self.opts.fps as f64)));
        }
        log::info!("recording paused after {:.1} s", self.elapsed().as_secs_f64());
        Ok(())
    }

    fn note_end(&mut self, ended: Option<std::process::ExitStatus>) {
        log::debug!("a recording process ended: {}", ended.map(|s| s.to_string()).unwrap_or_else(|| "killed, it did not respond".into()));
        if let Some(text) = self.messages.as_ref().and_then(|p| std::fs::read(p).ok()).map(|b| crate::util::last_lines(&String::from_utf8_lossy(&b)))
            && !text.is_empty()
        {
            if matches!(ended, Some(st) if st.success()) {
                log::debug!("the recorder's last messages: {text}");
            } else {
                log::warn!("the recorder's last messages: {text}");
            }
        }
        let why = match ended {
            Some(st) if st.success() => return,
            Some(st) => st.to_string(),
            None => "the encoder stopped responding".into(),
        };
        self.failed.get_or_insert(why);
    }

    /// Resume into a new segment.
    pub fn resume(&mut self) -> Result<()> {
        let Some(at) = self.paused_at else { return Ok(()) };
        let Some(respawn) = self.respawn.as_mut() else { return Ok(()) };
        let first = self.segments.first().cloned().ok_or_else(|| anyhow!("no recording to resume"))?;
        let ext = first.extension().map(|e| e.to_string_lossy().into_owned()).unwrap_or_else(|| "mp4".into());
        let seg = crate::util::runtime_dir()?.join(format!("rec-{}-seg{}.{ext}", self.id, self.segments.len() + 1));
        let (child, since) = match respawn(&seg) {
            Ok(r) => r,
            Err(e) => {
                let _ = std::fs::remove_file(&seg);
                return Err(e);
            }
        };
        // The sound resumes with the first picture.
        #[cfg(windows)]
        if let Some(a) = &mut self.audio {
            a.resume(since);
        }
        self.procs.push(child);
        self.segments.push(seg);
        self.paused_total += since.saturating_duration_since(at);
        self.paused_at = None;
        log::info!("recording resumed after a pause of {:.1} s (part {})", at.elapsed().as_secs_f64(), self.segments.len());
        Ok(())
    }

    pub fn options(&self) -> &RecordingOptions {
        &self.opts
    }

    /// `false` once the pipeline has exited (error, source closed, or max duration
    /// reached). Call [`Recorder::stop`] afterwards to finalize the file.
    pub fn is_running(&mut self) -> bool {
        if self.paused_at.is_some() {
            return !self.stopping;
        }
        if self.opts.max_duration_secs > 0 && !self.stopping && self.elapsed().as_secs() >= self.opts.max_duration_secs as u64 {
            log::info!("recording stops: the limit of {} s is reached", self.opts.max_duration_secs);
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
            StopMode::Quit => {
                use std::io::Write;
                if let Some(stdin) = first.stdin.as_mut() {
                    let _ = stdin.write_all(b"q");
                    let _ = stdin.flush();
                }
                drop(first.stdin.take());
            }
        }
    }

    /// Stop gracefully and return the finished file. When it can't be finished, what was
    /// recorded is kept beside the output and the error is a [`Kept`].
    pub fn stop(mut self) -> Result<Finished> {
        let recorded = self.elapsed().as_secs_f64();
        let stopped = Instant::now();
        log::info!("stopping the recording after {recorded:.1} s");
        if !self.stopping && self.paused_at.is_none() {
            self.request_stop();
        }
        // The last process writes the file. One before it only feeds it: when that doesn't
        // stop, ending it lets the writer finish with what it got.
        let mut procs = std::mem::take(&mut self.procs);
        let writer = procs.len().saturating_sub(1);
        for (i, c) in procs.iter_mut().enumerate() {
            let ended = if i == writer { wait_writer(c) } else { wait_at_most(c, Duration::from_secs(30)) };
            self.note_end(ended);
        }
        drop(self.keepalive.take());
        // Join the segments of a paused recording into the first one.
        if self.segments.len() > 1 {
            let parts: Vec<PathBuf> = self.segments.iter().filter(|p| std::fs::metadata(p).is_ok_and(|m| m.len() > 0)).cloned().collect();
            let joined = match parts.iter().find(|p| !playable(p)) {
                Some(p) => Err(anyhow!("{} is damaged", p.display())),
                None => crate::util::runtime_dir().and_then(|dir| join_segments(&parts, &self.segments[0], &dir, &self.id)),
            };
            if let Err(e) = joined {
                return Err(self.keep(&parts, format!("the recording's parts could not be joined: {e:#}")));
            }
            for p in &self.segments[1..] {
                let _ = std::fs::remove_file(p);
            }
        }
        #[cfg(any(windows, target_os = "linux"))]
        let produced = self.intermediate.clone().or_else(|| self.audio.as_ref().map(|a| a.video.clone())).unwrap_or_else(|| self.opts.output.clone());
        #[cfg(not(any(windows, target_os = "linux")))]
        let produced = self.intermediate.clone().unwrap_or_else(|| self.opts.output.clone());
        let ok = std::fs::metadata(&produced).map(|m| m.len() > 0).unwrap_or(false);
        if !ok {
            if let Some(i) = &self.intermediate {
                let _ = std::fs::remove_file(i);
            }
            #[cfg(any(windows, target_os = "linux"))]
            if let Some(a) = self.audio.take() {
                a.discard();
            }
            return Err(anyhow!("recording failed{}", self.failed.take().map(|s| format!(" ({s})")).unwrap_or_default()));
        }
        // Ended by an error (the screen went away, the disk is full): often still a good
        // file up to there.
        if let Some(why) = self.failed.take() {
            if !playable(&produced) {
                return Err(self.keep(&[produced], format!("the recording could not be completed ({why})")));
            }
            log::warn!("the recording ended early ({why}); its file is fine up to there");
        }
        if let Some(tmp) = self.intermediate.take() {
            if let Err(e) = convert_animated(&tmp, &self.opts.output, self.opts.format, self.opts.fps, self.opts.upscale) {
                // What was converted so far.
                let _ = std::fs::remove_file(&self.opts.output);
                // The intermediate only Captare reads: kept as a video anyone can play.
                let video = tmp.with_extension("mp4");
                let kept = match encode_lossless(&tmp, &video) {
                    Ok(()) => {
                        let _ = std::fs::remove_file(&tmp);
                        video
                    }
                    Err(e) => {
                        log::warn!("the recording stays in Captare's own format: {e:#}");
                        tmp
                    }
                };
                return Err(self.keep(&[kept], format!("the recording could not be converted: {e:#}")));
            }
            let _ = std::fs::remove_file(&tmp);
        }
        #[allow(unused_mut)]
        let mut separate_sound = Vec::new();
        #[cfg(any(windows, target_os = "linux"))]
        if let Some(a) = self.audio.take() {
            separate_sound = a.finish(&self.opts.output, self.opts.format, self.opts.audio_only)?;
        }
        log::info!(
            "recording saved to {}: {} bytes, {recorded:.1} s (finished in {} ms)",
            self.opts.output.display(),
            std::fs::metadata(&self.opts.output).map(|m| m.len()).unwrap_or(0),
            stopped.elapsed().as_millis()
        );
        finish::log_contents(&self.opts.output, recorded, self.opts.fps);
        Ok(Finished { file: self.opts.output.clone(), separate_sound })
    }

    /// Finishing failed: put what was recorded (`videos` and the sound) beside the output.
    fn keep(&mut self, videos: &[PathBuf], reason: String) -> anyhow::Error {
        #[allow(unused_mut)]
        let mut files = keep_beside(videos, &self.opts.output);
        #[cfg(any(windows, target_os = "linux"))]
        if let Some(a) = self.audio.take() {
            files.extend(a.keep_sound(&self.opts.output));
        }
        if files.is_empty() {
            return anyhow!("{reason}");
        }
        Kept { reason, files }.into()
    }

    /// Stop immediately and delete any output.
    pub fn abort(mut self) {
        log::debug!("recording given up after {:.1} s: its files are removed", self.elapsed().as_secs_f64());
        for c in self.procs.iter_mut() {
            let _ = c.kill();
            let _ = c.wait();
        }
        drop(self.keepalive.take());
        if let Some(i) = &self.intermediate {
            let _ = std::fs::remove_file(i);
        }
        for p in self.segments.iter().skip(1) {
            let _ = std::fs::remove_file(p);
        }
        // Written to only at the end when the video went to a file of its own first: a file with
        // the output's name is another program's then.
        #[allow(unused_mut)]
        let mut wrote_output = self.intermediate.is_none();
        #[cfg(any(windows, target_os = "linux"))]
        if let Some(a) = self.audio.take() {
            a.discard();
            wrote_output = false;
        }
        if wrote_output {
            let _ = std::fs::remove_file(&self.opts.output);
        }
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        // Never leave encoders running if the caller forgets to stop.
        for c in self.procs.iter_mut() {
            if matches!(c.try_wait(), Ok(None)) {
                log::warn!("a recording was not stopped: ending its process (PID {})", c.id());
                let _ = c.kill();
                let _ = c.wait();
            }
        }
        for p in &self.cleanup {
            let _ = std::fs::remove_file(p);
        }
    }
}

/// The number of pictures the helper wrote, from its `messages` (its last line says it).
#[cfg(windows)]
fn pictures_recorded(messages: &Path) -> Option<u64> {
    let text = std::fs::read_to_string(messages).ok()?;
    text.lines().rev().find_map(|l| l.trim().strip_prefix("captare-media: ")?.strip_suffix(" pictures recorded")?.parse().ok())
}

/// Captare's media helper, which records, encodes and muxes.
pub(crate) fn media() -> Result<PathBuf> {
    captare_core::programs::media().map_err(|e| anyhow!(e))
}

/// Check that recording can work before the user selects what to record.
pub fn check() -> Result<()> {
    media().map(|_| ())
}

/// A file path as a recorder argument: always absolute, so a relative output directory
/// or a name starting with `-` (or containing `proto:`) is never read as an option or
/// protocol.
pub(crate) fn path_arg(p: &Path) -> std::ffi::OsString {
    std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf()).into_os_string()
}

/// Join `parts` (same codec and size) into `into` without re-encoding. `into` may be
/// one of the parts; it and the other parts are unchanged when this fails. Temporary
/// files go to `dir`.
fn join_segments(parts: &[PathBuf], into: &Path, dir: &Path, id: &str) -> Result<()> {
    if parts.is_empty() {
        bail!("no part was recorded");
    }
    // As ffmpeg's concat demuxer with `-c copy` (+faststart for MP4) joined them.
    let ext = into.extension().map(|e| e.to_string_lossy().into_owned()).unwrap_or_default();
    let tmp = dir.join(format!("rec-{id}-joined.{ext}"));
    log::debug!("joining {} parts of the recording", parts.len());
    let t = Instant::now();
    if let Err(e) = captare_media::remux::join(parts, &tmp, &std::sync::atomic::AtomicBool::new(false)) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    log::debug!("joined in {} ms", t.elapsed().as_millis());
    let r = replace_file(&tmp, into);
    if r.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    r
}

/// Run a helper to its end, with the command line, time and result in the log.
pub(crate) fn run_logged(c: &mut Command) -> Result<std::process::Output> {
    log::debug!("running {}", crate::util::command_text(c));
    let t = Instant::now();
    let out = c.output().with_context(|| format!("running {}", c.get_program().to_string_lossy()))?;
    log::debug!("{} ended: {} ({} ms) {}", c.get_program().to_string_lossy(), out.status, t.elapsed().as_millis(), crate::util::last_lines(&String::from_utf8_lossy(&out.stderr)));
    Ok(out)
}

/// Windows: run a console tool without flashing a console window.
pub(crate) fn no_window(c: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        c.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    let _ = c;
}

/// Linux: a recorder process started with `c` gets SIGTERM when Captare ends, even when
/// Captare is killed, so it never goes on recording by itself (the recorder then finishes its
/// file). The signal is tied to the thread that starts the process; Captare starts
/// recorders on its background threads, which last as long as it does.
#[cfg(target_os = "linux")]
pub(crate) fn end_with_us(c: &mut Command) {
    use std::os::unix::process::CommandExt;
    let parent = std::process::id() as libc::pid_t;
    // SAFETY: only async-signal-safe calls (prctl, getppid) in the child, and no
    // allocation: the error is made from a plain number.
    unsafe {
        c.pre_exec(move || {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM as libc::c_ulong, 0, 0, 0) == -1 {
                return Err(std::io::Error::last_os_error());
            }
            // Captare ended before the line above: nobody would send the signal.
            if libc::getppid() != parent {
                return Err(std::io::Error::from_raw_os_error(libc::ESRCH));
            }
            Ok(())
        });
    }
}

/// Windows: the job that holds the recorder processes. It is never closed, so Windows
/// closes it when Captare ends, however that happens, and ends the processes in it.
#[cfg(windows)]
fn recorder_job() -> Option<windows::Win32::Foundation::HANDLE> {
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::JobObjects::{
        CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation, SetInformationJobObject,
    };
    // The handle as a number: a raw handle can't be kept in a static.
    static JOB: std::sync::OnceLock<Option<usize>> = std::sync::OnceLock::new();
    let job = *JOB.get_or_init(|| {
        // SAFETY: a new unnamed job, then a limit set on it with a structure of the size given.
        unsafe {
            let job = match CreateJobObjectW(None, windows::core::PCWSTR::null()) {
                Ok(j) => j,
                Err(e) => {
                    log::warn!("recordings may go on if Captare is killed: no job object ({e})");
                    return None;
                }
            };
            let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            if let Err(e) = SetInformationJobObject(job, JobObjectExtendedLimitInformation, &info as *const _ as *const std::ffi::c_void, std::mem::size_of_val(&info) as u32) {
                log::warn!("recordings may go on if Captare is killed: the job object refused its limit ({e})");
                return None;
            }
            Some(job.0 as usize)
        }
    });
    job.map(|j| HANDLE(j as *mut std::ffi::c_void))
}

/// Windows: end the recorder process `child` when Captare ends, even when Captare is
/// killed, so it never goes on recording by itself.
#[cfg(windows)]
pub(crate) fn end_with_us(child: &Child) {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    let Some(job) = recorder_job() else { return };
    // SAFETY: both handles are valid: the job lives as long as Captare, `child` is running.
    if let Err(e) = unsafe { windows::Win32::System::JobObjects::AssignProcessToJobObject(job, HANDLE(child.as_raw_handle())) } {
        log::warn!("the recorder (PID {}) may go on if Captare is killed: {e}", child.id());
    }
}

/// Start a helper that ends with Captare too.
pub(crate) fn end_child_with_us(mut c: Command) -> std::io::Result<Child> {
    #[cfg(target_os = "linux")]
    end_with_us(&mut c);
    let child = c.spawn()?;
    #[cfg(windows)]
    end_with_us(&child);
    Ok(child)
}

/// Let recorder processes still finishing their files go on after Captare quits (quitting
/// gave up waiting for them). Only Windows ends them with Captare in a way that can be
/// lifted; on Linux the recorder gets SIGTERM and still finishes its file.
pub fn let_finishing_recorders_go_on() {
    #[cfg(windows)]
    if let Some(job) = recorder_job() {
        use windows::Win32::System::JobObjects::{JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation, SetInformationJobObject};
        let info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        // SAFETY: the job is valid; the structure (no limits) has the size given.
        if let Err(e) = unsafe { SetInformationJobObject(job, JobObjectExtendedLimitInformation, &info as *const _ as *const std::ffi::c_void, std::mem::size_of_val(&info) as u32) } {
            log::warn!("the recorder ends with Captare: {e}");
        }
    }
}

/// The lossless intermediate as an H.264 MP4 (`captare-media encode`).
fn encode_lossless(input: &Path, output: &Path) -> Result<()> {
    let mut cmd = Command::new(media()?);
    cmd.args(["encode", "--output"]).arg(path_arg(output)).arg("--").arg(path_arg(input));
    cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped());
    no_window(&mut cmd);
    let out = run_logged(&mut cmd)?;
    if !out.status.success() {
        let _ = std::fs::remove_file(output);
        bail!("{}", String::from_utf8_lossy(&out.stderr).lines().last().unwrap_or("the encoding failed"));
    }
    Ok(())
}

/// The fastest GIF: its delays are counted in hundredths of a second, and players slow down
/// anything under two. WebP and APNG take every frame rate recordings have.
pub const GIF_MAX_FPS: u32 = 50;

/// GIF (two-pass palette) / APNG / animated WebP from the lossless intermediate, as
/// ffmpeg made them (`captare-media animate`), enlarged as `up` says.
pub(crate) fn convert_animated(input: &Path, output: &Path, format: VideoFormat, fps: u32, up: Upscale) -> Result<()> {
    let fps = fps.clamp(1, if format == VideoFormat::Gif { GIF_MAX_FPS } else { 240 });
    let kind = match format {
        VideoFormat::Gif => "gif",
        VideoFormat::Apng => "apng",
        VideoFormat::Webp => "webp",
        _ => bail!("not an animated image format"),
    };
    let mut cmd = Command::new(media()?);
    cmd.args(["animate", "--format", kind, "--fps", &fps.to_string()]).args(up.args()).arg("--output").arg(path_arg(output)).arg("--").arg(path_arg(input));
    cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped());
    no_window(&mut cmd);
    let out = run_logged(&mut cmd)?;
    if !out.status.success() {
        bail!("{}", String::from_utf8_lossy(&out.stderr).lines().last().unwrap_or("the conversion failed"));
    }
    Ok(())
}

/// Round down to even (H.264 4:2:0 requires even dimensions).
pub(crate) fn even(v: i32) -> i32 {
    (v / 2) * 2
}

#[cfg(test)]
mod tests {
    use super::finish::tests::Dir;
    use super::*;

    fn ended(output: &Path, format: VideoFormat, intermediate: Option<PathBuf>) -> Recorder {
        let opts = RecordingOptions { output: output.to_path_buf(), format, ..Default::default() };
        let mut r = Recorder::from_parts(Vec::new(), opts, intermediate, None, StopMode::Quit);
        r.stopping = true;
        r
    }

    /// A one-second clip, made by a reference ffmpeg (`CAPTARE_REF_FFMPEG`); `None` without one.
    fn clip(path: &Path) -> Option<()> {
        let mut c = Command::new(std::env::var_os("CAPTARE_REF_FFMPEG")?);
        c.args(["-loglevel", "error", "-nostdin", "-y", "-f", "lavfi", "-i", "testsrc=s=64x64:r=10:d=1", "-c:v", "libx264", "-pix_fmt", "yuv420p"]).arg(path_arg(path));
        no_window(&mut c);
        c.status().ok()?.success().then_some(())
    }

    #[test]
    fn sound_devices_and_volumes() {
        let d = device_line("input\talsa_input.usb\tUSB\tMic").unwrap();
        assert_eq!((d.source, d.id.as_str(), d.name.as_str()), (SoundSource::Microphone, "alsa_input.usb", "USB\tMic"));
        assert_eq!(device_line("output\tx.monitor\tSpeakers").unwrap().source, SoundSource::System);
        assert!(device_line("else\tx\ty").is_none() && device_line("input\tx").is_none());
        let s = SoundOptions { microphone_device: "m".into(), microphone_volume: 9000, ..Default::default() };
        assert_eq!((s.of(SoundSource::System), s.of(SoundSource::Microphone)), (("", 1.0), ("m", 4.0)));
    }

    #[test]
    fn a_failed_conversion_keeps_the_recording() {
        let d = Dir::new();
        let (tmp, out) = (d.file("run/rec.cap", b"not a video"), d.0.join("clip.gif"));
        let e = ended(&out, VideoFormat::Gif, Some(tmp)).stop().unwrap_err();
        let kept = &e.downcast_ref::<Kept>().expect("kept").files;
        // Not even an MP4 can be made of it: kept as it is.
        assert_eq!(kept, &[d.0.join("clip.cap")]);
        assert_eq!(std::fs::read(&kept[0]).unwrap(), b"not a video");
        assert!(!out.exists());
    }

    #[test]
    fn a_discarded_recording_deletes_only_what_it_wrote() {
        let d = Dir::new();
        let out = d.file("clip.gif", b"another program's");
        let tmp = d.file("run/rec.cap", b"video");
        ended(&out, VideoFormat::Gif, Some(tmp.clone())).abort();
        assert!(out.exists() && !tmp.exists());
        // Recorded straight into its file.
        let out = d.file("clip.mp4", b"video");
        ended(&out, VideoFormat::Mp4, None).abort();
        assert!(!out.exists());
    }

    #[test]
    fn parts_that_cannot_be_joined_are_all_kept() {
        let d = Dir::new();
        let out = d.file("clip.mp4", b"one");
        let mut r = ended(&out, VideoFormat::Mp4, None);
        r.segments = vec![out.clone(), d.file("run/seg2.mp4", b"two"), d.file("run/seg3.mp4", b"three")];
        let e = r.stop().unwrap_err();
        let kept = &e.downcast_ref::<Kept>().expect("kept").files;
        assert_eq!(kept.iter().map(|p| std::fs::read(p).unwrap()).collect::<Vec<_>>(), [&b"one"[..], b"two", b"three"]);
        assert!(kept.iter().all(|p| p.parent() == out.parent()));
    }

    #[test]
    fn parts_are_joined_into_the_first() {
        let d = Dir::new();
        let (one, two) = (d.0.join("clip.mp4"), d.0.join("seg2.mp4"));
        if clip(&one).and(clip(&two)).is_none() {
            return; // no reference ffmpeg here
        }
        let before = std::fs::metadata(&one).unwrap().len();
        join_segments(&[one.clone(), two.clone()], &one, &d.0, "t").unwrap();
        assert!(playable(&one) && std::fs::metadata(&one).unwrap().len() > before);
        assert_eq!(std::fs::read_dir(&d.0).unwrap().count(), 2, "temporary files left");
    }

    #[test]
    fn a_failed_encoder_is_not_reported_as_saved() {
        let d = Dir::new();
        let out = d.file("clip.mp4", b"no index");
        let mut r = ended(&out, VideoFormat::Mp4, None);
        r.note_end(None);
        let e = r.stop().unwrap_err();
        assert_eq!(e.downcast_ref::<Kept>().expect("kept").files, std::slice::from_ref(&out));
        // One that ended with an error but left a good file is saved.
        if clip(&out).is_some() {
            let mut r = ended(&out, VideoFormat::Mp4, None);
            r.note_end(None);
            assert_eq!(r.stop().unwrap().file, out);
        }
    }

    #[test]
    fn sizes_and_formats() {
        assert_eq!(even(1081), 1080);
        assert!(is_animated_image(VideoFormat::Gif));
    }
}
