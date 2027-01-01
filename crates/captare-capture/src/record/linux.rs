//! Linux recording through Captare's media helper (`captare-media record`), in place of
//! `ffmpeg -f x11grab` and `gst-launch-1.0 pipewiresrc ... | ffmpeg`:
//!
//! * X11: the helper grabs the area of the root window (GStreamer's ximagesrc).
//! * Wayland: the ScreenCast portal shares a screen or window (its dialog shows unless the
//!   permission is remembered); the helper inherits the portal's PipeWire remote and reads
//!   the stream (pipewiresrc), scaled to the screen's pixels and cut to the region.
//!
//! The helper encodes with x264 / x265 (MP4, MKV) or VP9 (WebM), at the quality as CRF with
//! the `veryfast` preset, as FFmpeg did; animated formats get the lossless intermediate. The
//! sound (the default output's monitor, the default input) is written raw by the helper
//! beside the video, started with it and cut to its length, and muxed in when the recording
//! stops (see [`AudioMux`]). Pausing ends the helper's run; resuming starts a new run into
//! the next segment, with new sound files that are appended to the first ones at the end.

use std::collections::BTreeMap;
use std::io::{BufRead as _, Write as _};
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use ashpd::desktop::screencast::{CursorMode, OpenPipeWireRemoteOptions, Screencast, SelectSourcesOptions, SourceType, StartCastOptions};
use ashpd::desktop::{PersistMode, Session};
use captare_core::config::{VideoCodec, VideoEncoder, VideoFormat};
use captare_core::{Layout, Rect};

use super::area::{monitor_of, on_screen, remember_token, stream_area, stream_fits};
use super::finish::{keep_beside, name_beside, replace_file, set_aside, Kept};
use super::{even, is_animated_image, media, path_arg, Recorder, RecordingOptions, SoundSource, Upscale};

pub(super) fn start(opts: RecordingOptions, prepared: Option<Prepared>) -> Result<Recorder> {
    if opts.audio_only {
        media()?;
        let plan = plan(&opts, Source::Blank);
        return start_helper(opts, plan, None, None);
    }
    match crate::session_kind() {
        crate::SessionKind::Wayland => start_wayland(opts, prepared),
        _ => start_x11(opts),
    }
}

/// Wayland: ask the portal for the screen or window to record (its dialog shows unless the
/// permission is remembered). X11 needs nothing in advance.
pub(super) fn prepare(opts: &RecordingOptions) -> Result<Option<Prepared>> {
    match crate::session_kind() {
        crate::SessionKind::Wayland => prepare_wayland(opts).map(Some),
        _ => Ok(None),
    }
}

/// A screen cast the user agreed to, waiting for the recording to start.
pub(super) struct Prepared {
    cast: Cast,
    layout: Layout,
    /// Where the shared screen or window is (logical).
    stream_rect: Rect,
    window: bool,
}

impl Prepared {
    /// The shared screen (logical); unknown for a window, which can move.
    pub(super) fn area(&self) -> Option<Rect> {
        (!self.window).then_some(self.stream_rect)
    }
}

/// Whether GStreamer has `element`, when gst-inspect-1.0 is there to say (the helper loads
/// GStreamer itself and names a missing element when it starts).
fn gst_lacks(element: &str) -> bool {
    Command::new("gst-inspect-1.0")
        .args(["--exists", element])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.code() == Some(1))
        .unwrap_or(false)
}

// ---------------- The helper

/// The sound files the helper writes: interleaved f32le, 48000 Hz, stereo, no header
/// (captare-media's `linux::capture::SOUND_RATE` / `SOUND_CHANNELS`).
pub(crate) struct RawSound {
    pub source: SoundSource,
    pub path: PathBuf,
    pub sample_fmt: &'static str,
    pub rate: u32,
    pub channels: u16,
}

impl RawSound {
    fn new(source: SoundSource, path: PathBuf) -> RawSound {
        RawSound { source, path, sample_fmt: "f32le", rate: 48000, channels: 2 }
    }

    /// The header of a WAV file (32-bit float) with `len` bytes of these samples.
    fn wav_header(&self, len: u64) -> Vec<u8> {
        let block = self.channels * 4;
        // Past 4 GB the sizes don't fit; players then read to the end of the file.
        let len = u32::try_from(len + 36).map(|n| n - 36).unwrap_or(u32::MAX - 36);
        let mut h = Vec::with_capacity(44);
        h.extend(b"RIFF");
        h.extend((len + 36).to_le_bytes());
        h.extend(b"WAVEfmt ");
        h.extend(16u32.to_le_bytes());
        h.extend(3u16.to_le_bytes());
        h.extend(self.channels.to_le_bytes());
        h.extend(self.rate.to_le_bytes());
        h.extend((self.rate * block as u32).to_le_bytes());
        h.extend(block.to_le_bytes());
        h.extend(32u16.to_le_bytes());
        h.extend(b"data");
        h.extend(len.to_le_bytes());
        h
    }
}

/// Where the pictures come from.
#[derive(Debug, Clone)]
enum Source {
    /// Root-window pixels of `display`.
    X11 { display: String, rect: Rect },
    /// The portal's stream: `frame` pixels, cut to `crop`.
    PipeWire { node: u32, frame: (i32, i32), crop: Option<Rect> },
    /// Black pictures: only the sound counts.
    Blank,
}

/// One way to run the helper; each run (the first and one per resume) uses it.
#[derive(Debug, Clone)]
struct Plan {
    source: Source,
    codec: VideoCodec,
    format: VideoFormat,
    fps: u32,
    quality: u32,
    cursor: bool,
    intermediate: bool,
    /// Videos are enlarged while they are encoded (animations when they are made).
    upscale: Upscale,
    sound: super::SoundOptions,
    /// The file the user gets: only it gets the index at the front.
    output: PathBuf,
    /// The helper's messages.
    log: PathBuf,
}

/// The helper's command line for `p`, writing `out` (and the sound to `sound`, each source
/// switched `on` or off at first); `fd`: the PipeWire remote it inherits.
fn command(p: &Plan, out: &Path, fd: Option<i32>, sound: &[RawSound], on: [bool; 2]) -> Result<Command> {
    let mut c = Command::new(media()?);
    c.arg("record");
    let rect = |r: &Rect| format!("{},{},{},{}", r.x, r.y, r.w, r.h);
    match &p.source {
        Source::Blank => {
            c.args(["--source", "blank"]);
        }
        Source::X11 { display, rect: r } => {
            c.args(["--source", "x11", "--display", display, "--rect", &rect(r)]);
        }
        Source::PipeWire { node, frame, crop } => {
            let fd = fd.context("no PipeWire remote")?;
            c.args(["--source", "pipewire", "--pipewire-fd", &fd.to_string(), "--pipewire-node", &node.to_string(), "--frame", &format!("{}x{}", frame.0, frame.1)]);
            if let Some(r) = crop {
                c.args(["--rect", &rect(r)]);
            }
        }
    }
    c.args(["--fps", &p.fps.to_string(), "--cursor", if p.cursor { "1" } else { "0" }]);
    let format = if p.intermediate {
        "lossless"
    } else {
        let encoder = match p.format {
            VideoFormat::Webm => "vp9",
            _ if p.codec == VideoCodec::Hevc => "x265",
            _ => "x264",
        };
        let codec = if p.codec == VideoCodec::Hevc { "hevc" } else { "h264" };
        c.args(["--encoder", encoder, "--codec", codec, "--quality", &p.quality.to_string()]);
        c.args(p.upscale.args());
        match p.format {
            // The index goes to the front of the finished file only: that rewrites it.
            VideoFormat::Mp4 if out == p.output => "mp4-faststart",
            VideoFormat::Mkv => "mkv",
            VideoFormat::Webm => "webm",
            _ => "mp4",
        }
    };
    for s in sound {
        let option = if s.source == SoundSource::System { "--sound-system" } else { "--sound-mic" };
        c.arg(option).arg(path_arg(&s.path));
        let (device, volume) = p.sound.of(s.source);
        if !device.is_empty() {
            c.args([&format!("{option}-device"), device]);
        }
        if volume != 1.0 {
            c.args([&format!("{option}-volume"), &volume.to_string()]);
        }
        if !on[s.source as usize] {
            c.args([&format!("{option}-off"), "1"]);
        }
    }
    c.args(["--format", format, "--"]).arg(path_arg(out));
    Ok(c)
}

/// How long the helper may take to give its first picture (it waits up to 10 s for the
/// portal's stream; GStreamer may first rebuild its plugin list).
const READY_TIMEOUT: Duration = Duration::from_secs(20);

/// Start the helper for `p` writing `out`, and wait until it records. Gives the sound
/// sources it could not start too; ones that fail later, switched on, go to `late`.
fn spawn(p: &Plan, out: &Path, fd: Option<i32>, sound: &[RawSound], on: [bool; 2], late: &Late) -> Result<(Child, Vec<SoundSource>)> {
    let mut c = command(p, out, fd, sound, on)?;
    let log = std::fs::File::create(&p.log).map(Stdio::from).unwrap_or_else(|_| Stdio::null());
    c.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(log);
    super::end_with_us(&mut c);
    if let Some(fd) = fd {
        // SAFETY: only async-signal-safe fcntl in the child, clearing CLOEXEC on the
        // PipeWire remote fd so the helper inherits exactly that descriptor.
        unsafe {
            c.pre_exec(move || {
                if libc::fcntl(fd, libc::F_SETFD, 0) == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
    log::debug!("running {}", crate::util::command_text(&c));
    let mut child = c.spawn().context("starting captare-media")?;
    let stdout = child.stdout.take().context("no output from captare-media")?;
    // The helper says `missing system` / `missing mic`, then `recording`.
    let (tx, rx) = std::sync::mpsc::channel();
    let late = late.clone();
    let _ = std::thread::Builder::new().name("captare-rec-ready".into()).spawn(move || {
        for line in std::io::BufReader::new(stdout).lines().map_while(Result::ok) {
            // Nobody waits any more: the recording runs.
            if let Err(std::sync::mpsc::SendError(line)) = tx.send(line)
                && let (Some(s), Ok(mut late)) = (missing_source(&line), late.lock())
            {
                log::warn!("cannot record {s:?} sound, which was switched on");
                late.push(s);
            }
        }
    });
    let mut missing = Vec::new();
    let deadline = std::time::Instant::now() + READY_TIMEOUT;
    let failed = loop {
        match rx.recv_timeout(deadline.saturating_duration_since(std::time::Instant::now())) {
            Ok(l) if l == "recording" => break None,
            Ok(l) => missing.extend(missing_source(&l)),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => break Some(format!("no picture in {} s", READY_TIMEOUT.as_secs())),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break Some(last_line(&p.log)),
        }
    };
    if let Some(why) = failed {
        let _ = child.kill();
        let _ = child.wait();
        let _ = std::fs::remove_file(out);
        for s in sound {
            let _ = std::fs::remove_file(&s.path);
        }
        bail!("the recorder did not start: {why}");
    }
    Ok((child, missing))
}

type Late = Arc<Mutex<Vec<SoundSource>>>;

/// The source the helper's `line` says it can't record.
fn missing_source(line: &str) -> Option<SoundSource> {
    match line {
        "missing system" => Some(SoundSource::System),
        "missing mic" => Some(SoundSource::Microphone),
        _ => None,
    }
}

fn last_line(log: &Path) -> String {
    let text = std::fs::read_to_string(log).unwrap_or_default();
    text.lines().rev().map(|l| l.trim().trim_start_matches("captare-media: ")).find(|l| !l.is_empty()).unwrap_or("it ended at once").to_string()
}

/// The sound files of one run.
fn sound_files(dir: &Path, id: &str, run: usize, sources: &[SoundSource]) -> Vec<RawSound> {
    sources
        .iter()
        .map(|&s| RawSound::new(s, dir.join(format!("rec-{id}-{}-{run}.raw", s.file_name()))))
        .collect()
}

/// Start the recording `plan`: the helper's first run, sound and pausing set up. `remote`
/// gives a fresh PipeWire remote for each further run (Wayland); `fd` is the first's.
fn start_helper(opts: RecordingOptions, plan: Plan, fd: Option<i32>, keepalive: Option<Arc<Mutex<PortalKeepalive>>>) -> Result<Recorder> {
    let dir = crate::util::runtime_dir()?;
    let id = super::temp_id();
    let animated = plan.intermediate;
    let intermediate = animated.then(|| dir.join(format!("rec-{id}.cap")));
    // A video gets a file for each source, so that either can be switched on while it records;
    // the helper opens a source only while it is on.
    let sources: &'static [SoundSource] = if animated { &[] } else { &SoundSource::ALL };
    let heard = opts.heard();
    let late = Late::default();
    // With sound the video goes to a temporary file, muxed with the sound at the end. One
    // that begins without goes straight to the output.
    let audio_video = (!animated && opts.sound_on()).then(|| {
        let ext = match opts.format {
            VideoFormat::Mkv => "mkv",
            VideoFormat::Webm => "webm",
            _ => "mp4",
        };
        dir.join(format!("rec-{id}-video.{ext}"))
    });
    let video_out = intermediate.clone().or(audio_video.clone()).unwrap_or_else(|| opts.output.clone());
    let plan = Plan { log: dir.join(format!("rec-{id}-media.log")), ..plan };
    let first_sound = sound_files(&dir, &id, 1, sources);
    let (child, missing) = match spawn(&plan, &video_out, fd, &first_sound, heard, &late) {
        Ok(x) => x,
        Err(e) => {
            let _ = std::fs::remove_file(&plan.log);
            return Err(e);
        }
    };
    log::info!("recording with captare-media ({})", match plan.source {
        Source::X11 { .. } => "X11",
        Source::PipeWire { .. } => "PipeWire",
        Source::Blank => "sound only",
    });
    for s in &missing {
        log::warn!("cannot record {s:?} sound: {}", last_line(&plan.log));
    }
    let keep: Option<Box<dyn std::any::Any + Send>> = keepalive.clone().map(|k| Box::new(k) as Box<dyn std::any::Any + Send>);
    let mut rec = Recorder::from_parts(vec![child], opts, intermediate, keep);
    rec.id = id.clone();
    rec.messages = Some(plan.log.clone());
    rec.missing_sound = missing.clone();
    rec.late_missing = late.clone();
    let runs = Arc::new(Mutex::new(vec![first_sound]));
    // One that could not start is off (the helper has switched it off too).
    let started = SoundSource::ALL.map(|s| heard[s as usize] && !missing.contains(&s));
    let on = Arc::new(AtomicU8::new(sound_bits(started)));
    if !animated {
        rec.audio = Some(AudioMux { video: video_out.clone(), runs: runs.clone(), on: on.clone(), used: started });
    }
    // Pausing: each resume is a new run of the helper into the next segment.
    let again = plan.clone();
    rec.set_respawn(
        video_out,
        Box::new(move |out: &Path| {
            let mut runs = runs.lock().map_err(|_| anyhow!("the recording's state is lost"))?;
            let sound = sound_files(&dir, &id, runs.len() + 1, sources);
            // A PipeWire remote serves one client: each run gets its own.
            let remote = match &keepalive {
                Some(k) => Some(k.lock().map_err(|_| anyhow!("the screen cast is lost"))?.open_remote()?),
                None => None,
            };
            let (child, missing) = spawn(&again, out, remote.as_ref().map(|f| f.as_raw_fd()), &sound, sound_of(on.load(Ordering::SeqCst)), &late)?;
            if let Ok(mut late) = late.lock() {
                late.extend(missing);
            }
            // The helper has its own copy of the remote.
            drop(remote);
            runs.push(sound);
            Ok((child, std::time::Instant::now()))
        }),
    );
    rec.remove_at_end(plan.log);
    Ok(rec)
}

/// The sources switched on as one number (bit 0 the system sound, bit 1 the microphone),
/// which the helper takes as a digit on its input.
fn sound_bits(on: [bool; 2]) -> u8 {
    u8::from(on[0]) | u8::from(on[1]) << 1
}

fn sound_of(bits: u8) -> [bool; 2] {
    [bits & 1 != 0, bits & 2 != 0]
}

/// The temporary video and the sound files of its runs, muxed into the output when it
/// stops.
pub(crate) struct AudioMux {
    pub video: PathBuf,
    /// Each run's files, in order; every run has one per source (silent where the source
    /// was off or could not start), as long as its video.
    runs: Arc<Mutex<Vec<Vec<RawSound>>>>,
    /// Which sources are switched on, as [`sound_bits`] (for the next run too).
    on: Arc<AtomicU8>,
    /// Which were at some point: only they go into the video.
    used: [bool; 2],
}

impl AudioMux {
    pub fn is_on(&self) -> [bool; 2] {
        sound_of(self.on.load(Ordering::SeqCst))
    }

    /// Switch a source; `helper`: the input of the run going on (none while paused).
    pub fn set_on(&mut self, source: SoundSource, on: bool, helper: Option<&mut std::process::ChildStdin>) {
        let mut all = self.is_on();
        all[source as usize] = on;
        self.on.store(sound_bits(all), Ordering::SeqCst);
        self.used[source as usize] |= on;
        if let Some(i) = helper
            && let Err(e) = i.write_all(&[b'0' + sound_bits(all)]).and_then(|_| i.flush())
        {
            log::warn!("the recorder could not be told about the sound: {e}");
        }
    }

    /// Each recorded source as one file: the runs' files appended to the first.
    fn joined(&mut self) -> Vec<RawSound> {
        let Ok(mut runs) = self.runs.lock() else { return Vec::new() };
        let runs = std::mem::take(&mut *runs);
        let mut out = Vec::new();
        for source in SoundSource::ALL.into_iter().filter(|s| self.used[*s as usize]) {
            let mut files = runs.iter().flat_map(|r| r.iter().filter(|s| s.source == source));
            let Some(first) = files.next() else { continue };
            let joined = (|| -> std::io::Result<()> {
                let mut to = std::fs::OpenOptions::new().append(true).open(&first.path)?;
                for f in files {
                    std::io::copy(&mut std::fs::File::open(&f.path)?, &mut to)?;
                    let _ = std::fs::remove_file(&f.path);
                }
                to.flush()
            })();
            match joined {
                Ok(()) if std::fs::metadata(&first.path).is_ok_and(|m| m.len() > 0) => out.push(RawSound::new(source, first.path.clone())),
                Ok(()) => log::debug!("{source:?} sound: nothing recorded"),
                Err(e) => {
                    log::warn!("the {source:?} sound of the recording's parts could not be joined: {e}");
                    // Keep the intact first part rather than deleting all recorded sound.
                    if std::fs::metadata(&first.path).is_ok_and(|m| m.len() > 0) {
                        out.push(RawSound::new(source, first.path.clone()));
                    }
                }
            }
        }
        // What is not used is removed.
        for f in runs.iter().flatten() {
            if !out.iter().any(|o| o.path == f.path) {
                let _ = std::fs::remove_file(&f.path);
            }
        }
        out
    }

    /// Mux the sound with the finished video into `output` and remove the temporary files.
    /// When there is no usable sound (or muxing fails) the video is saved without it rather
    /// than lost, and the sound goes to WAV files beside it, which are returned.
    pub fn finish(mut self, output: &Path, format: VideoFormat, sound_only: bool) -> Result<Vec<PathBuf>> {
        if sound_only {
            let tracks = self.joined();
            if tracks.is_empty() {
                let _ = std::fs::remove_file(&self.video);
                bail!("no sound was recorded");
            }
            let r = mux_sound(&self.video, &tracks, output, format, true);
            let _ = std::fs::remove_file(&self.video);
            let Err(e) = r else {
                remove(&tracks);
                return Ok(Vec::new());
            };
            let _ = std::fs::remove_file(output);
            return Err(Kept { reason: format!("the recording could not be saved: {e:#}"), files: save_wavs(&tracks, output) }.into());
        }
        // Never switched on: the video is the recording.
        if self.used == [false; 2] {
            return if self.video == output { Ok(Vec::new()) } else { replace_file(&self.video, output).map(|_| Vec::new()) };
        }
        let tracks = self.joined();
        let r = if let Err(e) = set_aside(&mut self.video, output) {
            let sound = save_wavs(&tracks, output);
            log::warn!("recording saved without sound: {e:#}");
            return Ok(sound);
        } else if tracks.is_empty() { Err(anyhow!("no sound was recorded")) } else { mux_sound(&self.video, &tracks, output, format, false) };
        let Err(e) = r else {
            remove(&tracks);
            let _ = std::fs::remove_file(&self.video);
            return Ok(Vec::new());
        };
        log::warn!("recording saved without sound: {e:#}");
        // What was muxed so far.
        let _ = std::fs::remove_file(output);
        let saved = replace_file(&self.video, output);
        let sound = save_wavs(&tracks, output);
        if let Err(e) = saved {
            let mut files = keep_beside(std::slice::from_ref(&self.video), output);
            files.extend(sound);
            return Err(Kept { reason: format!("the recording could not be saved: {e:#}"), files }.into());
        }
        Ok(sound)
    }

    /// The video can't be finished: save the sound beside `output`.
    pub fn keep_sound(mut self, output: &Path) -> Vec<PathBuf> {
        if self.used == [false; 2] {
            return Vec::new();
        }
        let tracks = self.joined();
        save_wavs(&tracks, output)
    }

    /// Recording aborted or failed: remove everything.
    pub fn discard(self) {
        let _ = std::fs::remove_file(&self.video);
    }
}

impl Drop for AudioMux {
    fn drop(&mut self) {
        if let Ok(runs) = self.runs.lock() {
            for f in runs.iter().flatten() {
                let _ = std::fs::remove_file(&f.path);
            }
        }
    }
}

/// The sound tracks (two are mixed) with the finished `video` into `output`, as the WASAPI
/// tracks are on Windows: `captare-media mux-sound` (amix normalize=0, AAC 160k, Opus 128k
/// for WebM, cut to the shorter of picture and sound).
fn mux_sound(video: &Path, tracks: &[RawSound], output: &Path, format: VideoFormat, sound_only: bool) -> Result<()> {
    let mut c = Command::new(media()?);
    c.args(["mux-sound", "--video"]).arg(path_arg(video)).arg("--output").arg(path_arg(output));
    for t in tracks {
        let mut a = path_arg(&t.path);
        a.push(format!(":{}:{}:{}", t.sample_fmt, t.rate, t.channels));
        c.arg("--track").arg(a);
    }
    c.args(["--sound", if format == VideoFormat::Webm { "opus" } else { "aac" }]);
    if format == VideoFormat::Mp4 {
        c.args(["--faststart", "1"]);
    }
    if sound_only {
        c.args(["--sound-only", "1"]);
    }
    c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped());
    let out = super::run_logged(&mut c)?;
    if !out.status.success() {
        let _ = std::fs::remove_file(output);
        bail!("{}", String::from_utf8_lossy(&out.stderr).lines().last().unwrap_or("muxing the sound failed"));
    }
    Ok(())
}

fn remove(tracks: &[RawSound]) {
    for t in tracks {
        let _ = std::fs::remove_file(&t.path);
    }
}

/// Save each track as a WAV file beside `output` (removing the raw file); a raw file that
/// can't be saved stays where it is and is returned.
fn save_wavs(tracks: &[RawSound], output: &Path) -> Vec<PathBuf> {
    tracks
        .iter()
        .map(|t| {
            let name = if t.source == SoundSource::System { "-system" } else { "-microphone" };
            let write = |to: &Path| -> Result<()> {
                let mut raw = std::fs::File::open(&t.path)?;
                let mut out = std::fs::File::create(to)?;
                out.write_all(&t.wav_header(raw.metadata()?.len()))?;
                std::io::copy(&mut raw, &mut out)?;
                Ok(())
            };
            let saved = name_beside(output, name, "wav").and_then(|to| match write(&to) {
                Ok(()) => Ok(to),
                Err(e) => {
                    let _ = std::fs::remove_file(&to);
                    Err(e)
                }
            });
            match saved {
                Ok(to) => {
                    let _ = std::fs::remove_file(&t.path);
                    to
                }
                Err(e) => {
                    log::warn!("the sound stays in {} (f32le, {} Hz, {} channels): {e:#}", t.path.display(), t.rate, t.channels);
                    t.path.clone()
                }
            }
        })
        .collect()
}

/// How `opts` are recorded from `source` ([`start_helper`] names the log).
fn plan(opts: &RecordingOptions, source: Source) -> Plan {
    Plan {
        source,
        codec: opts.codec,
        format: opts.format,
        fps: opts.fps,
        quality: software(opts),
        cursor: opts.show_cursor,
        intermediate: is_animated_image(opts.format),
        upscale: opts.upscale,
        sound: opts.sound.clone(),
        output: opts.output.clone(),
        log: PathBuf::new(),
    }
}

/// The quality for the helper, and a note when the encoder asked for is not one Linux has.
fn software(opts: &RecordingOptions) -> u32 {
    if !matches!(opts.encoder, VideoEncoder::Auto | VideoEncoder::Software) {
        log::info!("recordings on Linux are encoded in software (x264 / x265 / VP9): the {:?} setting is not used", opts.encoder);
    }
    opts.quality.min(51)
}

// ---------------- Wayland

/// Portal objects that must stay alive while recording.
struct PortalKeepalive {
    session: Option<Session<Screencast>>,
    proxy: Screencast,
    _fd: OwnedFd,
}

impl PortalKeepalive {
    /// Another PipeWire remote for the same screen cast (each run of the helper is a new
    /// PipeWire client, and a remote serves one).
    fn open_remote(&self) -> Result<OwnedFd> {
        let session = self.session.as_ref().ok_or_else(|| anyhow!("the screen cast has ended"))?;
        smol::block_on(self.proxy.open_pipe_wire_remote(session, OpenPipeWireRemoteOptions::default())).map_err(|e| anyhow!("screencast portal: {e}"))
    }
}

impl Drop for PortalKeepalive {
    fn drop(&mut self) {
        if let Some(s) = self.session.take() {
            let _ = smol::block_on(s.close());
        }
    }
}

fn tokens_path() -> PathBuf {
    captare_core::paths::config_dir().join("screencast-tokens.json")
}

fn load_tokens() -> BTreeMap<String, String> {
    std::fs::read_to_string(tokens_path()).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}

fn save_tokens(t: &BTreeMap<String, String>) {
    let dir = captare_core::paths::config_dir();
    if captare_core::fsutil::ensure_private_dir(&dir).is_ok()
        && let Ok(s) = serde_json::to_string(t)
        && captare_core::fsutil::atomic_write(&tokens_path(), s.as_bytes(), 0o600).is_ok()
    {
        return;
    }
    log::warn!("the screen-cast permission could not be remembered: the desktop will ask again");
}


struct Cast {
    node: u32,
    position: Option<(i32, i32)>,
    size: Option<(i32, i32)>,
    keep: PortalKeepalive,
    fd: i32,
    /// Gets the same source again without the dialog.
    token: Option<String>,
}

/// Longest wait for the screen-cast portal's Start (its source dialog included).
const START_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(180);

/// Ask the desktop for a monitor (with `token`, the one shared before) or a window. A window
/// is picked every time: a remembered one could be another than the one wanted now.
fn open_cast(window: bool, cursor: bool, token: Option<String>) -> Result<Cast> {
    captare_core::logs::hide_values(token.as_deref());
    log::debug!("screen-cast portal: asking for a {} (cursor: {cursor}, permission remembered: {})", if window { "window" } else { "monitor" }, token.is_some());
    let t = std::time::Instant::now();
    let session_closed = std::sync::atomic::AtomicBool::new(false);
    let r = smol::block_on(async {
        let conn = ashpd::zbus::Connection::session().await?;
        if let Ok(id) = ashpd::AppID::try_from(captare_core::APP_ID) {
            let _ = ashpd::register_host_app_with_connection(conn.clone(), id).await;
        }
        let proxy = Screencast::with_connection(conn).await?;
        let session = proxy.create_session(Default::default()).await?;
        let cursor_mode = if cursor { CursorMode::Embedded } else { CursorMode::Hidden };
        let sources = if window { SourceType::Window } else { SourceType::Monitor };
        proxy
            .select_sources(
                &session,
                SelectSourcesOptions::default()
                    .set_cursor_mode(cursor_mode)
                    .set_sources(ashpd::enumflags2::BitFlags::from(sources))
                    .set_multiple(false)
                    .set_persist_mode(if window { PersistMode::DoNot } else { PersistMode::ExplicitlyRevoked })
                    .set_restore_token(token.as_deref()),
            )
            .await?
            .response()?;
        // When the compositor cannot start the stream the backend closes the session and
        // never answers Start (xdg-desktop-portal-gnome on niri without a GBM device):
        // don't wait for that answer forever.
        let streams = {
            let mut closed_signal = session.receive_closed().await?;
            let start = async { proxy.start(&session, None, StartCastOptions::default()).await?.response() };
            let closed = async {
                futures::StreamExt::next(&mut closed_signal).await;
                session_closed.store(true, std::sync::atomic::Ordering::Relaxed);
                Err(ashpd::Error::NoResponse)
            };
            // GNOME without a working PipeWire never answers after "Share" either: give up
            // after a generous time for the dialog (and close it), so a later recording
            // is not refused as "starting" for good.
            let timeout = async {
                smol::Timer::after(START_TIMEOUT).await;
                let _ = session.close().await;
                session_closed.store(true, std::sync::atomic::Ordering::Relaxed);
                Err(ashpd::Error::NoResponse)
            };
            smol::future::or(start, smol::future::or(closed, timeout)).await?
        };
        let new_token = streams.restore_token().map(str::to_string);
        let stream = streams.streams().first().ok_or(ashpd::Error::NoResponse)?;
        let (node, position, size) = (stream.pipe_wire_node_id(), stream.position(), stream.size());
        let fd = proxy.open_pipe_wire_remote(&session, OpenPipeWireRemoteOptions::default()).await?;
        Ok::<_, ashpd::Error>((proxy, session, node, position, size, fd, new_token))
    });
    if let Err(e) = &r {
        log::debug!("screen-cast portal: {e} (after {} ms, session closed: {})", t.elapsed().as_millis(), session_closed.load(std::sync::atomic::Ordering::Relaxed));
    }
    let (proxy, session, node, position, size, fd, new_token) = r.map_err(|e| match e {
        ashpd::Error::Response(ashpd::desktop::ResponseError::Cancelled) => anyhow!("recording cancelled"),
        // The backend refused (no PipeWire, compositor error) or closed the session.
        e if matches!(e, ashpd::Error::Response(ashpd::desktop::ResponseError::Other)) || session_closed.load(std::sync::atomic::Ordering::Relaxed) => anyhow!(
            "the desktop could not start the screen cast; check that PipeWire is running and that `{}` works ({})",
            crate::desktop::portal_package(crate::desktop()),
            crate::desktop().name()
        ),
        e => anyhow!("screencast portal: {e}"),
    })?;
    log::debug!("screen-cast portal: started after {} ms", t.elapsed().as_millis());
    captare_core::logs::hide_values(new_token.as_deref());
    let raw = fd.as_raw_fd();
    Ok(Cast { node, position, size, keep: PortalKeepalive { session: Some(session), proxy, _fd: fd }, fd: raw, token: new_token })
}

/// Physical crop of `region` inside a stream whose logical rect is `stream`, using the
/// scale of the monitor under the stream. Returns (frame_w, frame_h, crop rect).
pub(crate) fn stream_crop(layout: &Layout, stream: Rect, region: Option<Rect>) -> (i32, i32, Option<Rect>) {
    let scale = layout
        .monitors
        .iter()
        .find(|m| m.logical.intersect(&stream).is_some() && m.logical.x == stream.x && m.logical.y == stream.y)
        .or_else(|| layout.monitor_at(stream.x, stream.y))
        .map(|m| m.scale_xy().0)
        .unwrap_or(1.0);
    let fw = (stream.w as f64 * scale).round() as i32;
    let fh = (stream.h as f64 * scale).round() as i32;
    let crop = region.and_then(|r| r.intersect(&stream)).map(|r| {
        let x = (((r.x - stream.x) as f64) * scale).round() as i32;
        let y = (((r.y - stream.y) as f64) * scale).round() as i32;
        let w = even(((r.w as f64) * scale).round() as i32).min(fw - x);
        let h = even(((r.h as f64) * scale).round() as i32).min(fh - y);
        Rect::new(x, y, even(w), even(h))
    });
    (fw, fh, crop)
}

fn prepare_wayland(opts: &RecordingOptions) -> Result<Prepared> {
    media()?;
    if gst_lacks("pipewiresrc") {
        bail!("the GStreamer PipeWire plugin (pipewiresrc) is not installed (install `gst-plugin-pipewire`)");
    }
    // Wayland recording goes through the ScreenCast portal: say which package provides it
    // instead of failing inside the portal call.
    let source_types = crate::linux::portal_shot::require_screencast_portal()?;
    if opts.window && source_types & 2 == 0 {
        bail!("the desktop portal on {} cannot share single windows; record a region or a screen instead", crate::desktop().name());
    }
    let layout = super::super::linux::session_layout()
        .map_err(|e| log::warn!("no monitor layout for the recording: {e:#}"))
        .unwrap_or_default();
    if let Some(r) = opts.region
        && !layout.monitors.is_empty()
    {
        on_screen(&layout, r, "the region")?;
    }
    // Which monitor do we need? The region's monitor, the requested one, or let the user pick.
    let target_monitor = opts
        .region
        .and_then(|r| monitor_of(&layout, r).cloned())
        .or_else(|| opts.monitor.as_ref().and_then(|n| layout.monitors.iter().find(|m| &m.name == n).cloned()));
    let token_key = target_monitor.as_ref().map(|m| m.name.clone()).unwrap_or_else(|| "monitor".into());
    let mut tokens = if opts.window { BTreeMap::new() } else { load_tokens() };
    let mut cast = open_cast(opts.window, opts.show_cursor, tokens.get(&token_key).cloned())?;
    log::debug!("portal stream: node {} position {:?} size {:?}", cast.node, cast.position, cast.size);
    // xdg-desktop-portal-hyprland may say 0,0 for every monitor.
    let position = cast.position.filter(|p| *p != (0, 0) || crate::desktop() != crate::Desktop::Hyprland);
    let stream_rect = stream_area(&layout, target_monitor.as_ref(), position, cast.size).ok_or_else(|| anyhow!("portal stream has no size"))?;
    let fits = stream_fits(stream_rect, target_monitor.as_ref(), opts.region);
    if !opts.window && remember_token(&mut tokens, &token_key, fits, cast.token.take()) {
        save_tokens(&tokens);
    }
    if !fits {
        bail!("the desktop shared another screen than the one to record; start again and pick {} when it asks", target_monitor.as_ref().map_or("the region's screen", |m| m.name.as_str()));
    }
    Ok(Prepared { cast, layout, stream_rect, window: opts.window })
}


fn start_wayland(opts: RecordingOptions, prepared: Option<Prepared>) -> Result<Recorder> {
    media()?;
    let Prepared { cast, layout, stream_rect, .. } = match prepared {
        Some(p) => p,
        None => prepare_wayland(&opts)?,
    };
    let (fw, fh, crop) = stream_crop(&layout, stream_rect, opts.region);
    log::debug!("frames of {fw}x{fh}, cut to {}", crop.as_ref().map(crate::util::rect_text).unwrap_or_else(|| "nothing (whole)".into()));
    if fw < 2 || fh < 2 {
        bail!("invalid stream size");
    }
    let crop = crop.filter(|c| c.w >= 2 && c.h >= 2 && c.x >= 0 && c.y >= 0);
    let plan = plan(&opts, Source::PipeWire { node: cast.node, frame: (fw, fh), crop });
    let keep = Arc::new(Mutex::new(cast.keep));
    start_helper(opts, plan, Some(cast.fd), Some(keep))
}

// ---------------- X11

fn start_x11(opts: RecordingOptions) -> Result<Recorder> {
    media()?;
    let layout = super::super::linux::session_layout()?;
    let mon = opts
        .monitor
        .as_ref()
        .and_then(|n| layout.monitors.iter().find(|m| &m.name == n))
        .or_else(|| layout.primary())
        .cloned()
        .ok_or_else(|| anyhow!("no monitor"))?;
    let logical = match (opts.region, &opts.monitor) {
        (Some(r), _) => on_screen(&layout, r, "the region")?,
        (None, None) if opts.window => {
            let chosen = opts.window_id.as_ref().and_then(|id| super::super::linux::x11::X11Backend::new().ok()?.windows_list().ok()?.into_iter().find(|w| w.id == *id));
            let w = chosen.map_or_else(super::super::linux::active_window, |w| Ok(Some(w)))?.ok_or_else(|| anyhow!("the window manager reports no active window (_NET_ACTIVE_WINDOW)"))?;
            w.logical
        }
        // Full screen: every monitor (the bounding box).
        (None, None) => layout.bounds(),
        (None, Some(_)) => mon.logical,
    };
    // The grabber can't record outside the screen (a window partly off-screen).
    let logical = logical.intersect(&layout.bounds()).ok_or_else(|| anyhow!("the area to record is off-screen"))?;
    // X11 logical → physical (uniform Xft scale).
    let s = mon.scale_xy().0;
    let screen = super::super::linux::x11::X11Backend::new()?.screen_rect();
    let phys = super::super::linux::x11::scale_rect(logical, s).intersect(&screen).ok_or_else(|| anyhow!("the area to record is off-screen"))?;
    let phys = Rect::new(phys.x, phys.y, even(phys.w), even(phys.h));
    if phys.w < 2 || phys.h < 2 {
        bail!("the area to record is too small");
    }
    let display = std::env::var("DISPLAY").unwrap_or_else(|_| ":0".into());
    if !display.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, ':' | '.' | '-' | '_' | '/')) {
        bail!("unexpected DISPLAY value");
    }
    log::debug!("recording {} (pixels {}) of {display}", crate::util::rect_text(&logical), crate::util::rect_text(&phys));
    let plan = plan(&opts, Source::X11 { display, rect: phys });
    start_helper(opts, plan, None, None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use captare_core::Monitor;

    #[test]
    fn crop_mapping() {
        let layout = Layout {
            monitors: vec![Monitor {
                name: "A".into(),
                description: String::new(),
                logical: Rect::new(1920, 0, 1280, 720),
                physical_width: 2560,
                physical_height: 1440,
                scale: 2.0,
                refresh_mhz: 0,
                primary: false,
            }],
        };
        let (w, h, c) = stream_crop(&layout, Rect::new(1920, 0, 1280, 720), Some(Rect::new(2000, 100, 101, 51)));
        assert_eq!((w, h), (2560, 1440));
        assert_eq!(c, Some(Rect::new(160, 200, 202, 102)));
    }

    fn plan(source: Source, format: VideoFormat, codec: VideoCodec) -> Plan {
        Plan { source, codec, format, fps: 30, quality: 23, cursor: true, intermediate: is_animated_image(format), upscale: Upscale::default(), output: PathBuf::from("/v/out.mp4"), sound: Default::default(), log: PathBuf::from("/r/log") }
    }

    fn args(c: &Command) -> Vec<String> {
        c.get_args().map(|a| a.to_string_lossy().into_owned()).collect()
    }

    #[test]
    fn helper_command_lines() {
        let x11 = Source::X11 { display: ":0".into(), rect: Rect::new(10, 20, 640, 480) };
        // Only when Captare can find the helper (it looks beside its own program).
        let Ok(c) = command(&plan(x11.clone(), VideoFormat::Mp4, VideoCodec::H264), Path::new("/v/out.mp4"), None, &[], [true; 2]) else { return };
        let a = args(&c);
        assert_eq!(&a[..7], ["record", "--source", "x11", "--display", ":0", "--rect", "10,20,640,480"]);
        assert!(a.windows(2).any(|w| w == ["--encoder", "x264"]) && a.windows(2).any(|w| w == ["--format", "mp4-faststart"]));
        assert_eq!(a[a.len() - 2..], ["--", "/v/out.mp4"]);
        // A temporary video with sound: no faststart, the sound files named.
        let sound = [RawSound::new(SoundSource::System, "/r/s.raw".into()), RawSound::new(SoundSource::Microphone, "/r/m.raw".into())];
        let a = args(&command(&plan(x11.clone(), VideoFormat::Mkv, VideoCodec::Hevc), Path::new("/r/v.mkv"), None, &sound, [true; 2]).unwrap());
        assert!(!a.iter().any(|x| x.ends_with("-off")));
        let off = args(&command(&plan(x11.clone(), VideoFormat::Mkv, VideoCodec::Hevc), Path::new("/r/v.mkv"), None, &sound, [true, false]).unwrap());
        assert!(off.windows(2).any(|w| w == ["--sound-mic-off", "1"]) && !off.iter().any(|x| x == "--sound-system-off"));
        assert!(a.windows(2).any(|w| w == ["--encoder", "x265"]) && a.windows(2).any(|w| w == ["--codec", "hevc"]) && a.windows(2).any(|w| w == ["--format", "mkv"]));
        assert!(a.windows(2).any(|w| w == ["--sound-system", "/r/s.raw"]) && a.windows(2).any(|w| w == ["--sound-mic", "/r/m.raw"]));
        let a = args(&command(&plan(x11.clone(), VideoFormat::Webm, VideoCodec::Hevc), Path::new("/v/out.webm"), None, &[], [true; 2]).unwrap());
        assert!(a.windows(2).any(|w| w == ["--encoder", "vp9"]) && a.windows(2).any(|w| w == ["--format", "webm"]));
        let a = args(&command(&plan(x11, VideoFormat::Gif, VideoCodec::H264), Path::new("/r/rec.cap"), None, &[], [true; 2]).unwrap());
        assert!(a.windows(2).any(|w| w == ["--format", "lossless"]) && !a.iter().any(|x| x == "--encoder"));
        let pw = Source::PipeWire { node: 42, frame: (2560, 1440), crop: Some(Rect::new(160, 200, 202, 102)) };
        assert!(command(&plan(pw.clone(), VideoFormat::Mp4, VideoCodec::H264), Path::new("/v/out.mp4"), None, &[], [true; 2]).is_err(), "no remote");
        let a = args(&command(&plan(pw, VideoFormat::Mp4, VideoCodec::H264), Path::new("/r/seg2.mp4"), Some(9), &[], [true; 2]).unwrap());
        assert_eq!(&a[..11], ["record", "--source", "pipewire", "--pipewire-fd", "9", "--pipewire-node", "42", "--frame", "2560x1440", "--rect", "160,200,202,102"]);
        assert!(a.windows(2).any(|w| w == ["--format", "mp4"]));
    }

    #[test]
    fn each_source_is_switched_on_its_own() {
        let dir = super::super::finish::tests::Dir::new();
        let d = dir.0.as_path();
        let runs = vec![sound_files(d, "t", 1, &[SoundSource::System, SoundSource::Microphone])];
        for r in &runs[0] {
            std::fs::write(&r.path, [1u8; 8]).unwrap();
        }
        let mut m = AudioMux { video: d.join("v.mp4"), runs: Arc::new(Mutex::new(runs)), on: Arc::new(AtomicU8::new(sound_bits([true, false]))), used: [true, false] };
        m.set_on(SoundSource::System, false, None);
        assert_eq!(m.is_on(), [false, false], "muting one source switches no other on");
        m.set_on(SoundSource::System, true, None);
        assert_eq!(m.is_on(), [true, false]);
        // The microphone was never on: its file does not go into the video.
        assert_eq!(m.joined().iter().map(|t| t.source).collect::<Vec<_>>(), [SoundSource::System]);
        assert!(!d.join("rec-t-mic-1.raw").exists());
    }

    #[test]
    fn a_missing_report_left_from_before_does_not_switch_a_source_off() {
        let mut rec = Recorder::from_parts(Vec::new(), RecordingOptions::default(), None, None);
        rec.audio = Some(AudioMux { video: PathBuf::new(), runs: Arc::default(), on: Arc::default(), used: [false; 2] });
        rec.late_missing.lock().unwrap().push(SoundSource::Microphone);
        rec.set_sound(SoundSource::Microphone, true);
        assert_eq!(rec.take_late_missing(), []);
        assert_eq!(rec.sound(), Some([false, true]));
    }

    #[test]
    fn sound_of_paused_parts_is_appended() {
        let dir = super::super::finish::tests::Dir::new();
        let d = dir.0.as_path();
        let runs = vec![sound_files(d, "t", 1, &[SoundSource::System, SoundSource::Microphone]), sound_files(d, "t", 2, &[SoundSource::System, SoundSource::Microphone])];
        assert_eq!(runs[1][0].path, d.join("rec-t-system-2.raw"));
        for (i, r) in runs.iter().enumerate() {
            std::fs::write(&r[0].path, vec![i as u8 + 1; 8]).unwrap();
            // The microphone was silent throughout (could not start): nothing is kept of it.
            std::fs::write(&r[1].path, b"").unwrap();
        }
        let video = d.join("v.mp4");
        std::fs::write(&video, b"video").unwrap();
        let mut m = AudioMux { video: video.clone(), runs: Arc::new(Mutex::new(runs)), on: Arc::default(), used: [true; 2] };
        let joined = m.joined();
        assert_eq!(joined.len(), 1);
        assert_eq!(std::fs::read(&joined[0].path).unwrap(), [[1u8; 8], [2u8; 8]].concat());
        assert_eq!((joined[0].sample_fmt, joined[0].rate, joined[0].channels), ("f32le", 48000, 2));
        // Saved beside the output as WAV when it can't be muxed.
        let out = d.join("clip.mp4");
        let wavs = save_wavs(&joined, &out);
        let wav = std::fs::read(&wavs[0]).unwrap();
        assert_eq!(&wav[..4], b"RIFF");
        assert_eq!(u16::from_le_bytes([wav[20], wav[21]]), 3);
        assert_eq!(u32::from_le_bytes(wav[24..28].try_into().unwrap()), 48000);
        assert_eq!(wav.len(), 44 + 16);
        drop(m);
        let left: Vec<_> = std::fs::read_dir(d).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        let mut left = left;
        left.sort();
        assert_eq!(left, ["clip-system.wav", "v.mp4"]);
    }

    #[test]
    fn joined_keeps_first_part_when_later_part_fails() {
        let dir = super::super::finish::tests::Dir::new();
        let d = dir.0.as_path();
        let runs = vec![sound_files(d, "t", 1, &[SoundSource::System]), sound_files(d, "t", 2, &[SoundSource::System])];
        std::fs::write(&runs[0][0].path, vec![7u8; 8]).unwrap();
        // Second part is missing so joining fails.
        let video = d.join("v.mp4");
        std::fs::write(&video, b"video").unwrap();
        let mut m = AudioMux { video, sources: vec![SoundSource::System], runs: Arc::new(Mutex::new(runs)), on: Arc::default(), used: true };
        let joined = m.joined();
        assert_eq!(joined.len(), 1);
        assert_eq!(std::fs::read(&joined[0].path).unwrap(), [7u8; 8]);
    }
}
