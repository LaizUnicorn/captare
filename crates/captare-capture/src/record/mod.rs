//! Screen recording.
//!
//! * Wayland: ScreenCast portal → PipeWire → `gst-launch-1.0` (VA-API / x264 H.264 +
//!   AAC in MPEG-TS) piped into `ffmpeg` for muxing/transcoding. The portal restore token
//!   is persisted so the permission dialog only appears once per source.
//! * X11: `ffmpeg -f x11grab` (+ PulseAudio/PipeWire-pulse audio).
//! * Windows: ffmpeg's Desktop Duplication grabber (`ddagrab`, falling back to `gdigrab`
//!   for regions across monitors), hardware encoders found by a probe, sound through
//!   WASAPI muxed in at the end. macOS: `ffmpeg -f avfoundation`.
//!
//! Pausing (Windows, macOS) ends the current ffmpeg run and resuming starts a new one
//! into the next segment; the segments are joined without re-encoding when it stops.
//!
//! GIF, APNG and animated WebP are produced from a near-lossless intermediate with a
//! two-pass palette conversion when the recording stops.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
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

pub use finish::{Finished, Kept, list};
use finish::{keep_beside, playable, replace_file, temp_id, wait_at_most, wait_writer};

/// A sound source of a recording.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SoundSource {
    System,
    Microphone,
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
            codec: VideoCodec::H264,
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

/// Starts ffmpeg again into the given file (to resume after a pause).
pub(crate) type Respawn = Box<dyn FnMut(&Path) -> Result<Child> + Send>;

/// A running recording.
pub struct Recorder {
    /// In the names of its temporary files.
    id: String,
    procs: Vec<Child>,
    started: Instant,
    /// Paused since then (the ffmpeg run of the last segment has ended).
    paused_at: Option<Instant>,
    /// Time spent paused before the current pause.
    paused_total: Duration,
    /// Set where pausing is possible.
    respawn: Option<Respawn>,
    /// The video files of the runs so far, in order; the first is the file the
    /// recorder would have written without pauses.
    segments: Vec<PathBuf>,
    /// Temporary files removed when the recording ends (ffmpeg's log).
    cleanup: Vec<PathBuf>,
    opts: RecordingOptions,
    /// Intermediate file for animated formats.
    intermediate: Option<PathBuf>,
    /// Graceful stop already requested (max duration reached).
    stopping: bool,
    /// A process of this recording failed or had to be killed: its file is checked before
    /// it counts as saved.
    failed: Option<String>,
    /// The file with ffmpeg's messages, quoted in the log when it fails.
    messages: Option<PathBuf>,
    /// Sound sources asked for that could not be started.
    missing_sound: Vec<SoundSource>,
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
    pub fn start_prepared(opts: RecordingOptions, prepared: Prepared) -> Result<Recorder> {
        log::debug!(
            "starting a recording: {}, {:?} ({:?}, encoder {:?}), {} fps, quality {}, cursor: {}, system sound: {}, microphone: {}, at most {} s (0: no limit), to {}",
            match (&opts.region, &opts.monitor) {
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
            keepalive,
            stop_mode,
            #[cfg(windows)]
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
        if let Some(a) = &self.audio {
            a.set_paused(true);
        }
        self.paused_at = Some(Instant::now());
        self.request_stop();
        if let Some(mut c) = self.procs.pop() {
            let ended = wait_writer(&mut c);
            self.note_end(ended);
        }
        log::info!("recording paused after {:.1} s", self.elapsed().as_secs_f64());
        Ok(())
    }

    fn note_end(&mut self, ended: Option<std::process::ExitStatus>) {
        log::debug!("a recording process ended: {}", ended.map(|s| s.to_string()).unwrap_or_else(|| "killed, it did not respond".into()));
        if let Some(text) = self.messages.as_ref().and_then(|p| std::fs::read(p).ok()).map(|b| crate::util::last_lines(&String::from_utf8_lossy(&b)))
            && !text.is_empty()
        {
            log::warn!("ffmpeg's last messages: {text}");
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
        let mut child = respawn(&seg)?;
        // The sound resumes with the video.
        #[cfg(windows)]
        if let Some(a) = &self.audio {
            a.set_paused(false);
        }
        std::thread::sleep(Duration::from_millis(300));
        if !matches!(child.try_wait(), Ok(None)) {
            #[cfg(windows)]
            if let Some(a) = &self.audio {
                a.set_paused(true);
            }
            let _ = std::fs::remove_file(&seg);
            bail!("ffmpeg exited immediately");
        }
        self.procs.push(child);
        self.segments.push(seg);
        self.paused_total += at.elapsed();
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
        #[cfg(windows)]
        let produced = self.intermediate.clone().or_else(|| self.audio.as_ref().map(|a| a.video.clone())).unwrap_or_else(|| self.opts.output.clone());
        #[cfg(not(windows))]
        let produced = self.intermediate.clone().unwrap_or_else(|| self.opts.output.clone());
        let ok = std::fs::metadata(&produced).map(|m| m.len() > 0).unwrap_or(false);
        if !ok {
            if let Some(i) = &self.intermediate {
                let _ = std::fs::remove_file(i);
            }
            #[cfg(windows)]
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
            if let Err(e) = convert_animated(&tmp, &self.opts.output, self.opts.format, self.opts.fps) {
                // What was converted so far.
                let _ = std::fs::remove_file(&self.opts.output);
                return Err(self.keep(&[tmp], format!("the recording could not be converted: {e:#}")));
            }
            let _ = std::fs::remove_file(&tmp);
        }
        #[allow(unused_mut)]
        let mut separate_sound = Vec::new();
        #[cfg(windows)]
        if let Some(a) = self.audio.take() {
            separate_sound = a.finish(&self.opts.output, self.opts.format)?;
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
        #[cfg(windows)]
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

pub(crate) fn ffmpeg() -> Result<PathBuf> {
    captare_core::programs::ffmpeg().map_err(|e| anyhow!(e))
}

/// Check that recording can work before the user selects what to record (a missing ffmpeg
/// is downloaded here, so this may take a while).
pub fn check() -> Result<()> {
    ffmpeg().map(|_| ())
}

/// A file path as an ffmpeg argument: always absolute, so a relative output directory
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
    let list = dir.join(format!("rec-{id}-parts.txt"));
    let mut text = String::new();
    for p in parts {
        let abs = path_arg(p).to_string_lossy().replace('\\', "/").replace('\'', "'\\''");
        text.push_str(&format!("file '{abs}'\n"));
    }
    std::fs::write(&list, text)?;
    let ext = into.extension().map(|e| e.to_string_lossy().into_owned()).unwrap_or_default();
    let tmp = dir.join(format!("rec-{id}-joined.{ext}"));
    let mut c = Command::new(ffmpeg()?);
    c.args(["-hide_banner", "-loglevel", "error", "-nostdin", "-y", "-f", "concat", "-safe", "0", "-i"]).arg(path_arg(&list));
    c.args(["-c", "copy"]);
    if ext == "mp4" {
        c.args(["-movflags", "+faststart"]);
    }
    c.arg(path_arg(&tmp)).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped());
    no_window(&mut c);
    log::debug!("joining {} parts of the recording", parts.len());
    let out = run_logged(&mut c);
    let _ = std::fs::remove_file(&list);
    let out = out?;
    if !out.status.success() || !std::fs::metadata(&tmp).is_ok_and(|m| m.len() > 0) {
        let _ = std::fs::remove_file(&tmp);
        bail!("ffmpeg: {}", String::from_utf8_lossy(&out.stderr).lines().last().unwrap_or(""));
    }
    let r = replace_file(&tmp, into);
    if r.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    r
}

/// Run ffmpeg to its end, with the command line, time and result in the log.
fn run_logged(c: &mut Command) -> Result<std::process::Output> {
    log::debug!("running {}", crate::util::command_text(c));
    let t = Instant::now();
    let out = c.output().context("running ffmpeg")?;
    log::debug!("ffmpeg ended: {} ({} ms) {}", out.status, t.elapsed().as_millis(), crate::util::last_lines(&String::from_utf8_lossy(&out.stderr)));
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
/// Captare is killed, so it never goes on recording by itself (ffmpeg then finishes its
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
        log::warn!("ffmpeg (PID {}) may go on if Captare is killed: {e}", child.id());
    }
}

/// Let recorder processes still finishing their files go on after Captare quits (quitting
/// gave up waiting for them). Only Windows ends them with Captare in a way that can be
/// lifted; on Linux ffmpeg gets SIGTERM and still finishes its file.
pub fn let_finishing_recorders_go_on() {
    #[cfg(windows)]
    if let Some(job) = recorder_job() {
        use windows::Win32::System::JobObjects::{JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation, SetInformationJobObject};
        let info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        // SAFETY: the job is valid; the structure (no limits) has the size given.
        if let Err(e) = unsafe { SetInformationJobObject(job, JobObjectExtendedLimitInformation, &info as *const _ as *const std::ffi::c_void, std::mem::size_of_val(&info) as u32) } {
            log::warn!("ffmpeg ends with Captare: {e}");
        }
    }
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
    no_window(&mut cmd);
    let out = run_logged(&mut cmd)?;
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
    use super::finish::tests::Dir;
    use super::*;

    fn ended(output: &Path, format: VideoFormat, intermediate: Option<PathBuf>) -> Recorder {
        let opts = RecordingOptions { output: output.to_path_buf(), format, ..Default::default() };
        let mut r = Recorder::from_parts(Vec::new(), opts, intermediate, None, StopMode::FfmpegQ);
        r.stopping = true;
        r
    }

    /// A one-second clip, or `None` without ffmpeg.
    fn clip(path: &Path) -> Option<()> {
        let mut c = Command::new(ffmpeg().ok()?);
        c.args(["-loglevel", "error", "-nostdin", "-y", "-f", "lavfi", "-i", "testsrc=s=64x64:r=10:d=1", "-c:v", "mpeg4"]).arg(path_arg(path));
        no_window(&mut c);
        c.status().ok()?.success().then_some(())
    }

    #[test]
    fn a_failed_conversion_keeps_the_recording() {
        let d = Dir::new();
        let (tmp, out) = (d.file("run/rec.ts", b"not a video"), d.0.join("clip.gif"));
        let e = ended(&out, VideoFormat::Gif, Some(tmp)).stop().unwrap_err();
        let kept = &e.downcast_ref::<Kept>().expect("kept").files;
        assert_eq!(kept, &[d.0.join("clip.ts")]);
        assert_eq!(std::fs::read(&kept[0]).unwrap(), b"not a video");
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
            return; // no ffmpeg here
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
    fn output_args() {
        let a = ffmpeg_output_args(VideoFormat::Mp4, 23, true);
        assert!(a.contains(&"aac_adtstoasc".to_string()));
        let w = ffmpeg_output_args(VideoFormat::Webm, 30, false);
        assert!(w.contains(&"libvpx-vp9".to_string()) && !w.contains(&"libopus".to_string()));
        assert_eq!(even(1081), 1080);
        assert!(is_animated_image(VideoFormat::Gif));
    }
}
