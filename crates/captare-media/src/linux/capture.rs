//! Linux screen recording for `captare-media record`, in place of Captare's
//! `ffmpeg -f x11grab` (X11) and `gst-launch-1.0 pipewiresrc ...` (Wayland) commands.
//!
//! * X11: `ximagesrc` grabs the rectangle of the root window.
//! * Wayland: `pipewiresrc` reads the PipeWire stream the ScreenCast portal gave Captare
//!   (Captare passes the portal's remote file descriptor down and names the node); the frame
//!   is scaled to the size Captare expects and the region cut out here.
//!
//! Both end in `videoconvert ! video/x-raw,format=BGRx ! appsink`, which keeps only the newest
//! picture. A constant-rate clock takes one picture per tick from the start, the last one
//! again when nothing new came (VSYNC_CFR, as `crate::capture::record` does on Windows), so
//! the file lasts as long as the recording did.
//!
//! Sound is not encoded here: each source (`pulsesrc`, the monitor of the default output
//! and the default input; PipeWire's pulse server works too) is written raw to its own file,
//! interleaved f32le, 48000 Hz, 2 channels, no header ([`SOUND_RATE`], [`SOUND_CHANNELS`]).
//! Its first sample is at the first picture's time and, when the recording ends, the file is
//! cut or padded with silence to the video's exact length, so the tracks of a paused
//! recording's parts can be appended one after the other. Captare muxes them in at the end.
//!
//! The clock follows fftools/ffmpeg_filter.c (`video_sync_process`).
//!
//! Rust port of FFmpeg (LGPL-2.1-or-later), see NOTICE.

use std::io::{Seek as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

use super::gst::*;
use crate::encode::{Container, Encoder, Kind, Settings};
use crate::record::{Format, Output, Upscale};

/// The raw sound files: interleaved 32-bit float samples, little-endian.
pub const SOUND_RATE: u32 = 48000;
pub const SOUND_CHANNELS: u32 = 2;
const SOUND_FRAME_BYTES: u64 = 4 * SOUND_CHANNELS as u64;

/// How long the first picture may take (the portal's stream can take a moment to start).
const FIRST_PICTURE: u64 = 10 * SECOND;

/// Where the pictures come from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    /// The rectangle (root-window pixels) of an X display; `None`: `$DISPLAY`.
    X11 { display: Option<String>, x: i32, y: i32, w: u32, h: u32 },
    /// A PipeWire stream through the remote `fd` (inherited from Captare), scaled to `frame`
    /// and cut to `crop` (x, y, w, h inside the frame), or the whole frame.
    PipeWire { fd: i32, node: u32, frame: (u32, u32), crop: Option<(u32, u32, u32, u32)> },
    /// Black pictures: only the sound is recorded.
    Blank { w: u32, h: u32 },
}

impl Source {
    /// The size of the recorded pictures (always even).
    pub fn size(&self) -> (u32, u32) {
        match *self {
            Source::X11 { w, h, .. } | Source::Blank { w, h } => (w & !1, h & !1),
            Source::PipeWire { crop: Some((_, _, w, h)), .. } => (w & !1, h & !1),
            Source::PipeWire { frame: (w, h), .. } => (w & !1, h & !1),
        }
    }

    /// The size of the pictures GStreamer gives.
    fn frame(&self) -> (u32, u32) {
        match *self {
            Source::X11 { w, h, .. } | Source::Blank { w, h } => (w, h),
            Source::PipeWire { frame, .. } => frame,
        }
    }

    /// The part of the frame kept (x, y, w, h).
    fn crop(&self) -> (u32, u32, u32, u32) {
        let (w, h) = self.size();
        match *self {
            Source::PipeWire { crop: Some((x, y, _, _)), .. } => (x, y, w, h),
            _ => (0, 0, w, h),
        }
    }

    fn check(&self) -> Result<()> {
        let (w, h) = self.size();
        if !(2..=16384).contains(&w) || !(2..=16384).contains(&h) {
            bail!("bad size {w}x{h}");
        }
        if let Source::PipeWire { frame: (fw, fh), crop: Some((x, y, cw, ch)), .. } = *self
            && (x.checked_add(cw).is_none_or(|r| r > fw) || y.checked_add(ch).is_none_or(|b| b > fh))
        {
            bail!("the area {x},{y} {cw}x{ch} leaves the {fw}x{fh} frame");
        }
        if let Source::X11 { display: Some(d), .. } = self
            && !d.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, ':' | '.' | '-' | '_' | '/'))
        {
            bail!("unexpected display name");
        }
        Ok(())
    }

    /// The GStreamer pipeline, as Captare's gst-launch command started it (with the encoder
    /// replaced by the appsink).
    pub fn launch(&self, cursor: bool, fps: u32) -> String {
        let tail = "videoconvert ! video/x-raw,format=BGRx ! appsink name=sink sync=false max-buffers=1 drop=true";
        match self {
            Source::Blank { w, h } => format!("videotestsrc is-live=true pattern=black ! video/x-raw,width={w},height={h},framerate={fps}/1 ! {tail}"),
            Source::X11 { display, x, y, w, h } => {
                let display = display.as_ref().map(|d| format!("display-name=\"{d}\" ")).unwrap_or_default();
                format!(
                    "ximagesrc {display}startx={x} starty={y} endx={} endy={} show-pointer={cursor} use-damage=false ! video/x-raw,framerate={fps}/1 ! {tail}",
                    *x as i64 + *w as i64 - 1,
                    *y as i64 + *h as i64 - 1
                )
            }
            Source::PipeWire { fd, node, frame: (fw, fh), .. } => format!(
                "pipewiresrc fd={fd} path={node} do-timestamp=true keepalive-time=1000 always-copy=true ! videoconvert ! videoscale ! video/x-raw,width={fw},height={fh},pixel-aspect-ratio=1/1 ! {tail}"
            ),
        }
    }
}

/// What the picture source has now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Latest {
    /// Nothing new: the last picture stays.
    Same,
    /// A new picture is in the buffer.
    New,
    /// The stream ended (the user stopped sharing).
    Ended,
}

/// A source of pictures for [`cfr`].
pub trait Pictures {
    /// Wait for the first picture and put it in `buf`.
    fn first(&mut self, buf: &mut Vec<u8>) -> Result<()>;
    /// The newest picture since the last call, into `buf`, without waiting.
    fn latest(&mut self, buf: &mut Vec<u8>) -> Result<Latest>;
}

/// The constant-rate clock: one picture per tick of `fps` from the first picture until
/// `stop`, the last one again for the ticks nothing new came for or the writer fell behind
/// on; `pts` is the tick. `on_start` gets the time of tick 0. Gives the number of pictures
/// written and the error that ended the source early, if one did (the file is still good up
/// to there); an error from `write` is returned as it is.
pub fn cfr(src: &mut dyn Pictures, fps: u32, stop: &AtomicBool, on_start: &mut dyn FnMut(Instant), write: &mut dyn FnMut(&[u8], i64) -> Result<()>) -> Result<(u64, Option<anyhow::Error>)> {
    if fps == 0 || fps > 240 {
        bail!("{fps} frames a second is not possible");
    }
    let mut buf = Vec::new();
    src.first(&mut buf)?;
    let period = Duration::from_secs_f64(1.0 / fps as f64);
    let start = Instant::now();
    on_start(start);
    let mut k: u64 = 0;
    let mut ended = None;
    // The first picture is written even when the stop came while the source was starting.
    while k == 0 || !stop.load(Ordering::Relaxed) {
        let due = start + period.mul_f64(k as f64);
        let now = Instant::now();
        if due > now {
            std::thread::sleep(due - now);
        }
        if k > 0 {
            match src.latest(&mut buf) {
                Ok(Latest::Same | Latest::New) => {}
                Ok(Latest::Ended) => break,
                Err(e) => {
                    ended = Some(e);
                    break;
                }
            }
        }
        // Ticks that went by while the last picture was being made get this one too.
        let behind = (Instant::now().saturating_duration_since(start).as_secs_f64() * fps as f64).floor() as u64;
        let upto = behind.max(k);
        for pts in k..=upto {
            write(&buf, pts as i64)?;
        }
        if upto > k {
            log::debug!("{} pictures repeated: the recorder fell behind", upto - k);
        }
        k = upto + 1;
    }
    Ok((k, ended))
}

/// Copy the `crop` (x, y, w, h) of a `frame` (w, h) BGRx picture with `stride` bytes per row
/// into `dst` as packed BGRA with an opaque alpha (the x byte can be anything).
pub fn copy_frame(src: &[u8], frame: (u32, u32), stride: usize, crop: (u32, u32, u32, u32), dst: &mut Vec<u8>) -> Result<()> {
    let (x, y, w, h) = (crop.0 as usize, crop.1 as usize, crop.2 as usize, crop.3 as usize);
    let need = (y + h).saturating_sub(1) * stride + (x + w) * 4;
    if h == 0 || w == 0 || x + w > frame.0 as usize || y + h > frame.1 as usize || stride < frame.0 as usize * 4 || src.len() < need {
        bail!("a picture of {} bytes is too small for {w}x{h} at {x},{y}", src.len());
    }
    dst.clear();
    dst.reserve(w * h * 4);
    for row in src.chunks(stride).skip(y).take(h) {
        let start = dst.len();
        dst.extend_from_slice(&row[x * 4..(x + w) * 4]);
        for px in dst[start..].as_chunks_mut::<4>().0 {
            px[3] = 255;
        }
    }
    Ok(())
}

/// A pipeline ending in an appsink named `sink`.
pub(super) struct Pipe {
    g: &'static Gst,
    pipeline: Ptr,
    sink: Ptr,
}

impl Pipe {
    /// Make and start `desc`.
    pub(super) fn start(desc: &str) -> Result<Pipe> {
        let g = gst()?;
        let mut err = std::ptr::null_mut();
        // SAFETY: a NUL-terminated description; the error is freed by error_text.
        let pipeline = unsafe { (g.gst_parse_launch)(cstr(desc).as_ptr(), &mut err) };
        if pipeline.is_null() {
            // SAFETY: err is a GError when set.
            bail!("GStreamer: {}", unsafe { error_text(g, err) });
        }
        // SAFETY: valid pipeline (a bin).
        let sink = unsafe { (g.gst_bin_get_by_name)(pipeline, c"sink".as_ptr()) };
        let p = Pipe { g, pipeline, sink };
        if !err.is_null() {
            // A pipeline with a part missing (an element GStreamer doesn't have).
            // SAFETY: err is a GError.
            bail!("GStreamer: {}", unsafe { error_text(g, err) });
        }
        if sink.is_null() {
            bail!("GStreamer made no appsink");
        }
        // SAFETY: valid pipeline. A live source answers NO_PREROLL; only failure counts.
        unsafe {
            if (g.gst_element_set_state)(pipeline, STATE_PLAYING) == STATE_CHANGE_FAILURE {
                bail!("{}", bus_error(g, pipeline, 0).unwrap_or_else(|| "GStreamer cannot start it".into()));
            }
            let (mut st, mut pending) = (0, 0);
            if (g.gst_element_get_state)(pipeline, &mut st, &mut pending, 10 * SECOND) == STATE_CHANGE_FAILURE {
                bail!("{}", bus_error(g, pipeline, 0).unwrap_or_else(|| "GStreamer cannot start it".into()));
            }
        }
        Ok(p)
    }

    /// The next sample, waiting at most `timeout` ns, given to `read` with its mapped bytes.
    /// `Ok(None)`: nothing in time. Errors on the bus and the end of the stream are errors
    /// ([`Pipe::ended`] tells them apart).
    pub(super) fn pull<T>(&self, timeout: u64, read: impl FnOnce(&[u8], Ptr) -> Result<T>) -> Result<Option<T>> {
        let g = self.g;
        // SAFETY: valid appsink; the sample is unmapped and unreffed after `read`.
        unsafe {
            let sample = (g.gst_app_sink_try_pull_sample)(self.sink, timeout);
            if sample.is_null() {
                if let Some(e) = bus_error(g, self.pipeline, 0) {
                    bail!("{e}");
                }
                if self.ended() {
                    bail!("the stream ended");
                }
                return Ok(None);
            }
            let buf = (g.gst_sample_get_buffer)(sample);
            let mut map = MapInfo::default();
            if buf.is_null() || (g.gst_buffer_map)(buf, &mut map, MAP_READ) == 0 {
                (g.gst_mini_object_unref)(sample);
                bail!("an unreadable buffer");
            }
            let data = if map.data.is_null() || map.size == 0 { &[] } else { std::slice::from_raw_parts(map.data, map.size) };
            let r = read(data, (g.gst_sample_get_caps)(sample));
            (g.gst_buffer_unmap)(buf, &mut map);
            (g.gst_mini_object_unref)(sample);
            r.map(Some)
        }
    }

    fn ended(&self) -> bool {
        // SAFETY: valid appsink.
        unsafe { (self.g.gst_app_sink_is_eos)(self.sink) != 0 }
    }
}

impl Drop for Pipe {
    fn drop(&mut self) {
        // SAFETY: valid objects, released once.
        unsafe {
            (self.g.gst_element_set_state)(self.pipeline, STATE_NULL);
            if !self.sink.is_null() {
                (self.g.gst_object_unref)(self.sink);
            }
            (self.g.gst_object_unref)(self.pipeline);
        }
    }
}

/// Width and height of raw video caps.
///
/// # Safety
/// `caps` is null or GstCaps.
unsafe fn caps_size(g: &Gst, caps: Ptr) -> Option<(u32, u32)> {
    if caps.is_null() {
        return None;
    }
    // SAFETY: valid caps; the structure belongs to them.
    unsafe {
        let s = (g.gst_caps_get_structure)(caps, 0);
        let (mut w, mut h) = (0, 0);
        ((g.gst_structure_get_int)(s, c"width".as_ptr(), &mut w) != 0 && (g.gst_structure_get_int)(s, c"height".as_ptr(), &mut h) != 0 && w > 0 && h > 0).then_some((w as u32, h as u32))
    }
}

/// The screen through GStreamer.
struct Grabber {
    pipe: Pipe,
    frame: (u32, u32),
    crop: (u32, u32, u32, u32),
}

impl Grabber {
    fn open(s: &Source, cursor: bool, fps: u32) -> Result<Grabber> {
        s.check()?;
        let g = gst()?;
        for e in ["videoconvert", "appsink", match s {
            Source::X11 { .. } => "ximagesrc",
            Source::PipeWire { .. } => "pipewiresrc",
            Source::Blank { .. } => "videotestsrc",
        }] {
            if !has_element(g, e) {
                bail!("the GStreamer element {e} is missing (install {})", if e == "pipewiresrc" { "GStreamer's PipeWire plugin" } else { "gst-plugins-base / gst-plugins-good" });
            }
        }
        let desc = s.launch(cursor, fps);
        log::debug!("GStreamer: {desc}");
        Ok(Grabber { pipe: Pipe::start(&desc)?, frame: s.frame(), crop: s.crop() })
    }

    /// The newest sample within `timeout`, copied into `buf`.
    fn read(&mut self, buf: &mut Vec<u8>, timeout: u64) -> Result<bool> {
        let (frame, crop, g) = (self.frame, self.crop, self.pipe.g);
        let got = self.pipe.pull(timeout, |data, caps| {
            // SAFETY: the caps belong to the sample being read.
            let (w, h) = unsafe { caps_size(g, caps) }.unwrap_or(frame);
            if (w, h) != frame {
                bail!("the screen gave {w}x{h} pictures, not {}x{}", frame.0, frame.1);
            }
            copy_frame(data, frame, data.len() / h as usize, crop, buf)
        })?;
        Ok(got.is_some())
    }
}

impl Pictures for Grabber {
    fn first(&mut self, buf: &mut Vec<u8>) -> Result<()> {
        if !self.read(buf, FIRST_PICTURE)? {
            bail!("the screen gave no picture in {} s", FIRST_PICTURE / SECOND);
        }
        Ok(())
    }

    fn latest(&mut self, buf: &mut Vec<u8>) -> Result<Latest> {
        match self.read(buf, 0) {
            Ok(true) => Ok(Latest::New),
            Ok(false) => Ok(Latest::Same),
            Err(_) if self.pipe.ended() => Ok(Latest::Ended),
            Err(e) => Err(e),
        }
    }
}

/// A sound source.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sound {
    /// What the computer plays: the monitor of the default output.
    System,
    /// The default input.
    Microphone,
}

impl Sound {
    pub fn name(self) -> &'static str {
        match self {
            Sound::System => "system",
            Sound::Microphone => "mic",
        }
    }

    /// The source element (pulsesrc reaches PipeWire's pulse server too), of `device` or the
    /// default one.
    pub fn source(self, device: Option<&str>) -> String {
        let device = device.or((self == Sound::System).then_some("@DEFAULT_MONITOR@"));
        let device = device.map(|d| format!("device=\"{d}\" ")).unwrap_or_default();
        format!("pulsesrc {device}client-name=Captare do-timestamp=true")
    }
}

/// The pipeline writing a source's sound in the raw format, `volume` times as loud.
pub fn sound_launch(source: &str, volume: f64) -> String {
    // (Without it at 1, so nothing changes there and one element less is needed.)
    let volume = if volume == 1.0 { String::new() } else { format!("volume volume={volume} ! ") };
    format!(
        "{source} ! audioconvert ! {volume}audioresample ! audio/x-raw,format=F32LE,rate={SOUND_RATE},channels={SOUND_CHANNELS},layout=interleaved ! appsink name=sink sync=false max-buffers=100"
    )
}

/// One sound source being written to its raw file.
pub struct SoundTrack {
    pub sound: Sound,
    pub path: PathBuf,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<Result<()>>>,
}

/// How long a sound source may take to start: a sound server that doesn't answer would
/// otherwise hold the recording up (pulsesrc connects while it starts).
const SOUND_START: Duration = Duration::from_secs(3);

/// A sound source starting (see [`SoundTrack::begin`]).
pub struct PendingSound {
    sound: Sound,
    path: PathBuf,
    stop: Arc<AtomicBool>,
    rx: std::sync::mpsc::Receiver<Result<()>>,
    thread: std::thread::JoinHandle<Result<()>>,
}

impl PendingSound {
    /// Wait until the source has started, at most until `deadline`. A source that has not
    /// started by then is given up (its thread ends by itself once GStreamer returns, and
    /// writes nothing).
    pub fn ready(self, deadline: Instant) -> Result<SoundTrack> {
        let PendingSound { sound, path, stop, rx, thread } = self;
        match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(Ok(())) => Ok(SoundTrack { sound, path, stop, thread: Some(thread) }),
            Ok(Err(e)) => {
                let _ = thread.join();
                Err(e)
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                stop.store(true, Ordering::SeqCst);
                bail!("the sound server did not answer in {} s", SOUND_START.as_secs())
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                let _ = thread.join();
                bail!("the sound thread ended")
            }
        }
    }
}

impl SoundTrack {
    /// Start `launch` (from [`sound_launch`]) writing `path`, in the background: several
    /// sources start together. Nothing is written before `start` is set (the first
    /// picture's time); the file is made once the source has started.
    ///
    /// While `on` is off the source is closed and the file has silence; it can be switched
    /// at any time, and a source that begins switched off is opened once it is on.
    pub fn begin(sound: Sound, launch: String, path: &Path, start: Arc<OnceLock<Instant>>, on: &'static AtomicBool) -> Result<PendingSound> {
        let stop = Arc::new(AtomicBool::new(false));
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        let (p, s) = (path.to_path_buf(), stop.clone());
        let thread = std::thread::Builder::new().name(format!("sound-{}", sound.name())).spawn(move || {
            let pipe = match on.load(Ordering::SeqCst).then(|| Pipe::start(&launch)).transpose() {
                Ok(pipe) => pipe,
                Err(e) => {
                    let _ = tx.send(Err(e));
                    return Ok(());
                }
            };
            // Given up while it was starting.
            if s.load(Ordering::SeqCst) {
                return Ok(());
            }
            let file = match std::fs::File::create(&p).with_context(|| format!("creating {}", p.display())) {
                Ok(f) => f,
                Err(e) => {
                    let _ = tx.send(Err(e));
                    return Ok(());
                }
            };
            let _ = tx.send(Ok(()));
            write_sound(pipe, sound, &launch, file, &s, &start, on)
        })?;
        Ok(PendingSound { sound, path: path.to_path_buf(), stop, rx, thread })
    }

    /// [`SoundTrack::begin`] and [`PendingSound::ready`] in one.
    #[cfg(test)]
    pub fn start(sound: Sound, launch: String, path: &Path, start: Arc<OnceLock<Instant>>, on: &'static AtomicBool) -> Result<SoundTrack> {
        SoundTrack::begin(sound, launch, path, start, on)?.ready(Instant::now() + SOUND_START)
    }

    /// Stop, then cut or pad the file to `frames` pictures at `fps`. An error that ended
    /// the source early is logged: what came before it is kept.
    pub fn finish(mut self, frames: u64, fps: u32) -> Result<()> {
        self.stop.store(true, Ordering::SeqCst);
        // A source switched on late may be waiting for a sound server that doesn't answer:
        // it must not hold the video up.
        let deadline = Instant::now() + SOUND_START;
        while self.thread.as_ref().is_some_and(|t| !t.is_finished()) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        match self.thread.take() {
            Some(t) if t.is_finished() => {
                if let Ok(Err(e)) = t.join() {
                    eprintln!("captare-media: the {} sound ended early: {e:#}", self.sound.name());
                }
            }
            Some(_) => eprintln!("captare-media: the {} sound did not stop; the file is finished without waiting for it", self.sound.name()),
            None => {}
        }
        let len = sound_frames(frames, fps) * SOUND_FRAME_BYTES;
        let f = std::fs::OpenOptions::new().write(true).open(&self.path).with_context(|| format!("opening {}", self.path.display()))?;
        f.set_len(len)?;
        Ok(())
    }
}

impl Drop for SoundTrack {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// The sound frames (one sample per channel) as long as `frames` pictures at `fps`.
pub fn sound_frames(frames: u64, fps: u32) -> u64 {
    ((frames as u128 * SOUND_RATE as u128 + fps as u128 / 2) / fps.max(1) as u128) as u64
}

/// Where a block of `block` sound frames that came in at `came` starts, in sound frames
/// from `start`: positive means silence goes before it, negative that its first frames
/// came before the video and are dropped.
pub fn block_offset(start: Instant, came: Instant, block: u64) -> i64 {
    let end = came.saturating_duration_since(start).as_secs_f64() * SOUND_RATE as f64;
    end.round() as i64 - block as i64
}

/// How often a source that could not be opened when it was switched on is tried again.
const SOUND_RETRY: Duration = Duration::from_secs(1);

fn write_sound(mut pipe: Option<Pipe>, sound: Sound, launch: &str, file: std::fs::File, stop: &AtomicBool, start: &OnceLock<Instant>, on: &AtomicBool) -> Result<()> {
    let mut out = std::io::BufWriter::with_capacity(1 << 16, file);
    // The next block is the first since the source was opened: it goes where it was heard.
    let mut first = true;
    // Sound frames in the file so far.
    let mut written: u64 = 0;
    let (mut try_at, mut told) = (Instant::now(), false);
    while !stop.load(Ordering::Relaxed) {
        if !on.load(Ordering::Relaxed) {
            // Closed: other programs see that nothing listens. The silence is filled in
            // with the next block, or at the end.
            if pipe.take().is_some() {
                eprintln!("captare-media: {} sound off", sound.name());
            }
            (try_at, told) = (Instant::now(), false);
            std::thread::sleep(Duration::from_millis(50));
            continue;
        }
        let Some(pipe) = &pipe else {
            if Instant::now() >= try_at {
                match Pipe::start(launch) {
                    Ok(p) => {
                        eprintln!("captare-media: {} sound on", sound.name());
                        pipe = Some(p);
                        first = true;
                    }
                    Err(e) => {
                        if !std::mem::replace(&mut told, true) {
                            eprintln!("captare-media: no {} sound: {e:#}", sound.name());
                            let mut o = std::io::stdout().lock();
                            let _ = writeln!(o, "missing {}", sound.name());
                            let _ = o.flush();
                        }
                        try_at = Instant::now() + SOUND_RETRY;
                    }
                }
            } else {
                std::thread::sleep(Duration::from_millis(50));
            }
            continue;
        };
        // Waits for sound; the timeout only lets a stop be seen.
        pipe.pull(200_000_000, |data, _| {
            // Before the first picture: not part of the recording.
            let Some(&t0) = start.get() else { return Ok(()) };
            let mut data = &data[..data.len() - data.len() % SOUND_FRAME_BYTES as usize];
            if first {
                first = false;
                let off = block_offset(t0, Instant::now(), data.len() as u64 / SOUND_FRAME_BYTES) - written as i64;
                if off > 0 {
                    // A hole in the file reads as silence, however long it is.
                    out.seek(std::io::SeekFrom::Current(off * SOUND_FRAME_BYTES as i64))?;
                    written += off as u64;
                } else {
                    data = &data[((-off) as usize * SOUND_FRAME_BYTES as usize).min(data.len())..];
                }
            }
            out.write_all(data)?;
            written += data.len() as u64 / SOUND_FRAME_BYTES;
            Ok(())
        })?;
    }
    out.flush()?;
    Ok(())
}

/// A sound source of the recording.
#[derive(Debug, Clone, PartialEq)]
pub struct SoundOf {
    pub sound: Sound,
    /// Its raw file.
    pub path: PathBuf,
    /// The pulse source, or the default one.
    pub device: Option<String>,
    pub volume: f64,
}

/// `captare-media record` on Linux.
pub struct Cli {
    pub source: Source,
    pub cursor: bool,
    pub fps: u32,
    pub format: Format,
    /// None for [`Format::Lossless`].
    pub encoder: Option<Settings>,
    pub hevc: bool,
    pub sound: Vec<SoundOf>,
    /// The sound begins switched off.
    pub sound_off: bool,
    /// How the pictures are enlarged (`--scale`, `--scale-filter`).
    pub upscale: Upscale,
}

fn numbers<const N: usize>(name: &str, v: &str) -> Result<[i64; N]> {
    let v: Vec<i64> = v.split([',', 'x']).map(|n| n.trim().parse::<i64>()).collect::<Result<_, _>>().with_context(|| format!("--{name} {v}"))?;
    v.try_into().map_err(|_| anyhow::anyhow!("--{name}: want {N} numbers"))
}

impl Cli {
    /// The options of `record`: `get` gives an option's value.
    pub fn parse(get: &dyn Fn(&str) -> Option<String>) -> Result<Cli> {
        let num = |name: &str, default: f64| -> Result<f64> {
            match get(name) {
                Some(v) => v.parse::<f64>().ok().filter(|x| x.is_finite()).with_context(|| format!("--{name}: {v} is not a number")),
                None => Ok(default),
            }
        };
        let source = match get("source").as_deref().unwrap_or("x11") {
            "x11" => {
                let [x, y, w, h] = numbers::<4>("rect", &get("rect").context("--rect is needed")?)?;
                if !(2..=16384).contains(&w) || !(2..=16384).contains(&h) || x.abs() > 1 << 20 || y.abs() > 1 << 20 {
                    bail!("--rect: bad area");
                }
                Source::X11 { display: get("display"), x: x as i32, y: y as i32, w: w as u32, h: h as u32 }
            }
            "pipewire" => {
                let fd = num("pipewire-fd", -1.0)?;
                if fd < 0.0 || fd > i32::MAX as f64 {
                    bail!("--pipewire-fd is needed");
                }
                let node = num("pipewire-node", -1.0)?;
                if node < 0.0 || node > u32::MAX as f64 {
                    bail!("--pipewire-node is needed");
                }
                let [fw, fh] = numbers::<2>("frame", &get("frame").context("--frame WxH is needed")?)?;
                if !(2..=16384).contains(&fw) || !(2..=16384).contains(&fh) {
                    bail!("--frame: bad size");
                }
                let crop = match get("rect") {
                    Some(r) => {
                        let [x, y, w, h] = numbers::<4>("rect", &r)?;
                        if x < 0 || y < 0 || !(2..=16384).contains(&w) || !(2..=16384).contains(&h) {
                            bail!("--rect: bad area");
                        }
                        Some((x as u32, y as u32, w as u32, h as u32))
                    }
                    None => None,
                };
                Source::PipeWire { fd: fd as i32, node: node as u32, frame: (fw as u32, fh as u32), crop }
            }
            "blank" => Source::Blank { w: 32, h: 32 },
            other => bail!("unknown source {other}"),
        };
        source.check()?;
        let fps = num("fps", 30.0)?.round();
        if !(1.0..=240.0).contains(&fps) {
            bail!("{fps} frames a second is not possible");
        }
        let fps = fps as u32;
        let quality = num("quality", 23.0)?.clamp(0.0, 63.0) as u32;
        let format = match get("format").as_deref().unwrap_or("mp4") {
            "mp4" => Format::Mp4 { faststart: false },
            "mp4-faststart" => Format::Mp4 { faststart: true },
            "mkv" => Format::Matroska,
            "webm" => Format::WebM,
            "lossless" => Format::Lossless,
            other => bail!("unknown format {other}"),
        };
        let hevc = get("codec").as_deref() == Some("hevc");
        let upscale = Upscale::parse(get)?;
        let (w, h) = upscale.video_size(source.size().0, source.size().1);
        let encoder = if format == Format::Lossless {
            None
        } else {
            let kind = match get("encoder").as_deref().unwrap_or("x264") {
                "x264" | "x265" if hevc => Kind::X265,
                "x264" | "x265" => Kind::X264,
                "vp9" => Kind::Vp9,
                other => bail!("unknown encoder {other} (Linux records with x264, x265 or vp9)"),
            };
            if format == Format::WebM && kind != Kind::Vp9 {
                bail!("WebM takes VP9 only");
            }
            // Captare's settings: x264/x265 veryfast with a keyframe every two seconds; VP9
            // realtime at cpu-used 8 with libvpx's own keyframe distance.
            Some(Settings {
                kind,
                width: w,
                height: h,
                fps,
                quality,
                preset: "veryfast".into(),
                realtime: true,
                cpu_used: 8,
                gop: if kind == Kind::Vp9 { None } else { Some((fps * 2).max(2)) },
                container: Container::of(format),
            })
        };
        let mut sound = Vec::new();
        for (opt, s) in [("sound-system", Sound::System), ("sound-mic", Sound::Microphone)] {
            if let Some(p) = get(opt) {
                if format == Format::Lossless {
                    bail!("an animation has no sound");
                }
                let device = get(&format!("{opt}-device")).filter(|d| !d.is_empty());
                if device.as_ref().is_some_and(|d| d.contains(['"', '\\']) || d.chars().any(char::is_control)) {
                    bail!("--{opt}-device: unexpected name");
                }
                let volume = num(&format!("{opt}-volume"), 1.0)?.clamp(0.0, 4.0);
                sound.push(SoundOf { sound: s, path: PathBuf::from(p), device, volume });
            }
        }
        Ok(Cli { source, cursor: get("cursor").as_deref() != Some("0"), fps, format, encoder, hevc, sound, sound_off: get("sound-off").as_deref() == Some("1"), upscale })
    }
}

/// Record as `cli` says into `output` until `stop`. Standard output gets `missing system` /
/// `missing mic` for a sound source that could not start (the video records without it, and
/// its file is silence), then `recording` once the first picture is in. The source failing later ends the
/// recording with an error, after its file is finished. `sound_on` switches the sound while
/// it records; a source that can't be opened then is said as `missing` too.
pub fn record(cli: &Cli, output: &Path, stop: &AtomicBool, sound_on: &'static AtomicBool) -> Result<u64> {
    ignore_sigterm();
    let mut grabber = Grabber::open(&cli.source, cli.cursor, cli.fps)?;
    let (w, h) = cli.source.size();
    let encoder = match &cli.encoder {
        Some(s) if cli.hevc => Some(Encoder::new_hevc(s)?),
        Some(s) => Some(Encoder::new(s)?),
        None => None,
    };
    let mut out = Output::scaled(output, cli.format, w, h, cli.upscale, cli.fps, encoder)?;
    let start = Arc::new(OnceLock::new());
    let (mut tracks, mut silent) = (Vec::new(), Vec::new());
    let stdout = std::io::stdout();
    // The sources start together, each given at most SOUND_START.
    let pending: Vec<_> = cli
        .sound
        .iter()
        .map(|s| (s.sound, &s.path, SoundTrack::begin(s.sound, sound_launch(&s.sound.source(s.device.as_deref()), s.volume), &s.path, start.clone(), sound_on)))
        .collect();
    let deadline = Instant::now() + SOUND_START;
    for (s, path, p) in pending {
        match p.and_then(|p| p.ready(deadline)) {
            Ok(t) => tracks.push(t),
            Err(e) => {
                eprintln!("captare-media: no {} sound: {e:#}", s.name());
                let _ = writeln!(stdout.lock(), "missing {}", s.name());
                silent.push(path);
            }
        }
    }
    let r = cfr(
        &mut grabber,
        cli.fps,
        stop,
        &mut |t| {
            let _ = start.set(t);
            let mut o = stdout.lock();
            let _ = writeln!(o, "recording");
            let _ = o.flush();
        },
        &mut |px, pts| out.write(px, pts),
    );
    drop(grabber);
    let (n, ended) = match r {
        Ok(x) => x,
        Err(e) => {
            drop(tracks);
            for s in &cli.sound {
                let _ = std::fs::remove_file(&s.path);
            }
            let _ = std::fs::remove_file(output);
            return Err(e);
        }
    };
    let finished = out.finish();
    for t in tracks {
        let name = t.sound.name();
        if let Err(e) = t.finish(n, cli.fps) {
            eprintln!("captare-media: the {name} sound: {e:#}");
        }
    }
    // A source that could not start still gets its file, silent, so the files of a paused
    // recording's parts line up when they are appended.
    for p in silent {
        if let Err(e) = std::fs::File::create(p).and_then(|f| f.set_len(sound_frames(n, cli.fps) * SOUND_FRAME_BYTES)) {
            eprintln!("captare-media: {}: {e}", p.display());
        }
    }
    let n = finished?;
    match ended {
        Some(e) => Err(e.context(format!("the screen stopped after {n} pictures (the file is finished)"))),
        None => Ok(n),
    }
}

/// Captare stops the recording with `q` or by closing standard input, also when it ends
/// itself (Captare also asks for SIGTERM then, which would end this program before the file
/// is finished).
fn ignore_sigterm() {
    unsafe extern "C" {
        fn signal(sig: std::ffi::c_int, handler: usize) -> usize;
    }
    const SIGTERM: std::ffi::c_int = 15;
    const SIG_IGN: usize = 1;
    // SAFETY: setting a signal's disposition to "ignore" runs no code in the handler.
    unsafe {
        signal(SIGTERM, SIG_IGN);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cli(args: &[(&str, &str)]) -> Result<Cli> {
        let v: Vec<(String, String)> = args.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect();
        Cli::parse(&|n| v.iter().rev().find(|(k, _)| k == n).map(|(_, x)| x.clone()))
    }

    #[test]
    fn parses_x11() {
        let c = cli(&[("source", "x11"), ("display", ":99"), ("rect", "10,20,641,480"), ("fps", "25"), ("cursor", "0"), ("quality", "20"), ("format", "mp4-faststart")]).unwrap();
        assert_eq!(c.source, Source::X11 { display: Some(":99".into()), x: 10, y: 20, w: 641, h: 480 });
        assert_eq!(c.source.size(), (640, 480));
        assert!(!c.cursor);
        assert_eq!((c.fps, c.format, c.hevc), (25, Format::Mp4 { faststart: true }, false));
        let s = c.encoder.unwrap();
        assert_eq!((s.kind, s.width, s.height, s.quality, s.gop, s.preset.as_str()), (Kind::X264, 640, 480, 20, Some(50), "veryfast"));
        assert!(c.sound.is_empty());
        let l = c.source.launch(c.cursor, c.fps);
        assert!(l.starts_with("ximagesrc display-name=\":99\" startx=10 starty=20 endx=650 endy=499 show-pointer=false use-damage=false ! video/x-raw,framerate=25/1 ! videoconvert"), "{l}");
    }

    #[test]
    fn parses_pipewire_and_sound() {
        let c = cli(&[
            ("source", "pipewire"),
            ("pipewire-fd", "7"),
            ("pipewire-node", "42"),
            ("frame", "2560x1440"),
            ("rect", "160,200,202,102"),
            ("encoder", "x264"),
            ("codec", "hevc"),
            ("format", "mkv"),
            ("sound-system", "/run/a.raw"),
            ("sound-mic", "/run/b.raw"),
            ("sound-mic-device", "usb mic"),
            ("sound-mic-volume", "1.5"),
        ])
        .unwrap();
        assert_eq!(c.source, Source::PipeWire { fd: 7, node: 42, frame: (2560, 1440), crop: Some((160, 200, 202, 102)) });
        assert_eq!(c.source.size(), (202, 102));
        assert!(c.cursor && c.hevc);
        assert_eq!(c.encoder.as_ref().unwrap().kind, Kind::X265);
        assert_eq!(c.encoder.as_ref().unwrap().container, Container::Matroska);
        let of = |sound, path: &str, device: Option<&str>, volume| SoundOf { sound, path: path.into(), device: device.map(Into::into), volume };
        assert_eq!(c.sound, [of(Sound::System, "/run/a.raw", None, 1.0), of(Sound::Microphone, "/run/b.raw", Some("usb mic"), 1.5)]);
        assert_eq!(Sound::System.source(None), "pulsesrc device=\"@DEFAULT_MONITOR@\" client-name=Captare do-timestamp=true");
        assert_eq!(Sound::Microphone.source(None), "pulsesrc client-name=Captare do-timestamp=true");
        assert_eq!(Sound::Microphone.source(Some("usb mic")), "pulsesrc device=\"usb mic\" client-name=Captare do-timestamp=true");
        assert!(!sound_launch("x", 1.0).contains("volume") && sound_launch("x", 1.5).contains("! volume volume=1.5 !"));
        let l = c.source.launch(true, 30);
        assert!(l.starts_with("pipewiresrc fd=7 path=42 do-timestamp=true keepalive-time=1000 always-copy=true ! videoconvert ! videoscale ! video/x-raw,width=2560,height=1440"), "{l}");
        // The whole frame, evened.
        let c = cli(&[("source", "pipewire"), ("pipewire-fd", "3"), ("pipewire-node", "1"), ("frame", "1365x767"), ("format", "webm"), ("encoder", "vp9")]).unwrap();
        assert_eq!(c.source.size(), (1364, 766));
        assert_eq!(c.encoder.as_ref().unwrap().gop, None);
        let c = cli(&[("rect", "0,0,64,64"), ("format", "lossless")]).unwrap();
        assert!(c.encoder.is_none());
    }

    #[test]
    fn refuses_bad_options() {
        for bad in [
            vec![("source", "x11")],
            vec![("rect", "0,0,1,64")],
            vec![("rect", "0,0,64")],
            vec![("rect", "0,0,64,64"), ("format", "avi")],
            vec![("rect", "0,0,64,64"), ("format", "webm")],
            vec![("rect", "0,0,64,64"), ("encoder", "nvidia")],
            vec![("rect", "0,0,64,64"), ("fps", "0")],
            vec![("rect", "0,0,64,64"), ("display", ":0;rm")],
            vec![("rect", "0,0,64,64"), ("format", "lossless"), ("sound-mic", "a.raw")],
            vec![("source", "pipewire"), ("pipewire-node", "1"), ("frame", "64x64")],
            vec![("source", "pipewire"), ("pipewire-fd", "3"), ("frame", "64x64")],
            vec![("source", "pipewire"), ("pipewire-fd", "3"), ("pipewire-node", "1")],
            vec![("source", "pipewire"), ("pipewire-fd", "3"), ("pipewire-node", "1"), ("frame", "64x64"), ("rect", "32,0,40,64")],
            vec![("source", "wayland"), ("rect", "0,0,64,64")],
            vec![("source", "blank"), ("sound-mic", "a.raw"), ("sound-mic-device", "a\" ! filesink")],
        ] {
            assert!(cli(&bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn copies_the_crop_opaque() {
        // 3x2 frame, stride 16 (padding of 4 bytes per row), x byte 0.
        let mut src = Vec::new();
        for y in 0..2u8 {
            for x in 0..3u8 {
                src.extend_from_slice(&[x, y, 9, 0]);
            }
            src.extend_from_slice(&[7, 7, 7, 7]);
        }
        let mut dst = vec![1; 3];
        copy_frame(&src, (3, 2), 16, (1, 0, 2, 2), &mut dst).unwrap();
        assert_eq!(dst, [1, 0, 9, 255, 2, 0, 9, 255, 1, 1, 9, 255, 2, 1, 9, 255]);
        assert!(copy_frame(&src, (3, 2), 16, (2, 0, 2, 2), &mut dst).is_err());
        assert!(copy_frame(&src, (3, 2), 8, (0, 0, 2, 2), &mut dst).is_err());
        assert!(copy_frame(&src[..20], (3, 2), 16, (0, 0, 3, 2), &mut dst).is_err());
    }

    /// A screen that has a new picture every `every` calls and takes `slow` once.
    struct Fake {
        calls: u32,
        slow: Option<(u32, Duration)>,
    }

    impl Pictures for Fake {
        fn first(&mut self, buf: &mut Vec<u8>) -> Result<()> {
            buf.clear();
            buf.extend_from_slice(&0u32.to_le_bytes());
            Ok(())
        }

        fn latest(&mut self, buf: &mut Vec<u8>) -> Result<Latest> {
            self.calls += 1;
            if let Some((at, d)) = self.slow
                && at == self.calls
            {
                std::thread::sleep(d);
            }
            if self.calls.is_multiple_of(2) {
                return Ok(Latest::Same);
            }
            buf.clear();
            buf.extend_from_slice(&self.calls.to_le_bytes());
            Ok(Latest::New)
        }
    }

    fn run_fake(slow: Option<(u32, Duration)>, secs: f64) -> (Vec<(i64, u32)>, Duration) {
        static STOP: AtomicBool = AtomicBool::new(false);
        STOP.store(false, Ordering::SeqCst);
        let stopper = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs_f64(secs));
            STOP.store(true, Ordering::SeqCst);
        });
        let mut got = Vec::new();
        let mut t0 = None;
        let (n, ended) = cfr(&mut Fake { calls: 0, slow }, 50, &STOP, &mut |t| t0 = Some(t), &mut |px, pts| {
            got.push((pts, u32::from_le_bytes(px.try_into().unwrap())));
            Ok(())
        })
        .unwrap();
        let took = t0.unwrap().elapsed();
        stopper.join().unwrap();
        assert!(ended.is_none());
        assert_eq!(n as usize, got.len());
        (got, took)
    }

    #[test]
    fn constant_rate_with_repeats() {
        let (got, took) = run_fake(None, 1.0);
        // One picture per tick, numbered from 0 without gaps.
        assert!(got.iter().enumerate().all(|(i, p)| p.0 == i as i64));
        let want = took.as_secs_f64() * 50.0;
        assert!((got.len() as f64 - want).abs() <= 2.0, "{} pictures in {took:?}", got.len());
        // The ticks without a new picture repeat the last one.
        assert_eq!(got[0].1, 0);
        assert_eq!(got[1].1, 1);
        assert_eq!(got[2].1, 1);
        assert_eq!(got[3].1, 3);
        // A source that stalls for 300 ms: its ticks are filled, the length still matches.
        let (got, took) = run_fake(Some((10, Duration::from_millis(300))), 1.0);
        assert!(got.iter().enumerate().all(|(i, p)| p.0 == i as i64));
        let want = took.as_secs_f64() * 50.0;
        assert!((got.len() as f64 - want).abs() <= 2.0, "{} pictures in {took:?}", got.len());
        let repeated = got.windows(2).filter(|w| w[0].1 == w[1].1).count();
        assert!(repeated >= 14, "{repeated} repeats");
    }

    #[test]
    fn sound_lengths() {
        assert_eq!(sound_frames(30, 30), 48000);
        assert_eq!(sound_frames(1, 60), 800);
        assert_eq!(sound_frames(7, 24), 14000);
        let t = Instant::now();
        assert_eq!(block_offset(t, t + Duration::from_millis(100), 960), 3840);
        assert_eq!(block_offset(t, t + Duration::from_millis(10), 960), -480);
    }

    /// The sound path with a live test tone in place of pulsesrc.
    #[test]
    fn sound_track_is_raw_and_fitted() {
        let Ok(g) = gst() else {
            eprintln!("no GStreamer: skipped");
            return;
        };
        if !has_element(g, "audiotestsrc") {
            eprintln!("no audiotestsrc: skipped");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tone.raw");
        static ON: AtomicBool = AtomicBool::new(true);
        let start = Arc::new(OnceLock::new());
        let t = SoundTrack::start(Sound::System, sound_launch("audiotestsrc is-live=true freq=440 volume=0.5", 1.0), &path, start.clone(), &ON).unwrap();
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(std::fs::metadata(&path).unwrap().len(), 0, "sound before the first picture");
        start.set(Instant::now()).unwrap();
        std::thread::sleep(Duration::from_millis(1200));
        let before = std::fs::metadata(&path).unwrap().len();
        t.finish(30, 30).unwrap();
        let data = std::fs::read(&path).unwrap();
        assert_eq!(data.len() as u64, 48000 * SOUND_FRAME_BYTES);
        eprintln!("{before} bytes written before the fit (cut to {})", data.len());
        let samples: Vec<f32> = data.as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)).collect();
        let peak = samples.iter().fold(0f32, |m, s| m.max(s.abs()));
        assert!((0.4..=0.55).contains(&peak), "peak {peak}");
        // Stereo: both channels carry the tone.
        assert!(samples.as_chunks::<2>().0.iter().take(48000).all(|f| f[0] == f[1]));
        // A source that can't start is an error, and leaves no file.
        let bad = dir.path().join("bad.raw");
        assert!(SoundTrack::start(Sound::Microphone, sound_launch("nosuchsrc", 1.0), &bad, start, &ON).is_err());
        assert!(!bad.exists());
    }

    /// Switched on late, off and on again: sound only while it is on, at its own time.
    #[test]
    fn sound_is_switched_while_it_records() {
        let Ok(g) = gst() else {
            eprintln!("no GStreamer: skipped");
            return;
        };
        if !has_element(g, "audiotestsrc") {
            eprintln!("no audiotestsrc: skipped");
            return;
        }
        static ON: AtomicBool = AtomicBool::new(false);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tone.raw");
        let start = Arc::new(OnceLock::new());
        let t = SoundTrack::start(Sound::System, sound_launch("audiotestsrc is-live=true freq=440 volume=0.5", 1.0), &path, start.clone(), &ON).unwrap();
        start.set(Instant::now()).unwrap();
        for on in [true, false, true, false] {
            std::thread::sleep(Duration::from_secs(1));
            ON.store(on, Ordering::SeqCst);
        }
        std::thread::sleep(Duration::from_secs(1));
        t.finish(150, 30).unwrap();
        let data = std::fs::read(&path).unwrap();
        assert_eq!(data.len() as u64, 5 * 48000 * SOUND_FRAME_BYTES);
        let samples: Vec<f32> = data.as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)).collect();
        // The middle of each second: off, on, off, on, off.
        let peak = |s: usize| samples[(s * 48000 + 24000) * 2..(s * 48000 + 38000) * 2].iter().fold(0f32, |m, v| m.max(v.abs()));
        let heard: Vec<bool> = (0..5).map(|s| peak(s) > 0.4).collect();
        assert_eq!(heard, [false, true, false, true, false]);
        assert!([0, 2, 4].iter().all(|&s| peak(s) == 0.0));
    }
}
