//! Windows recording sound through WASAPI: the system sound (loopback of the default
//! output device) and the default microphone. Each source is written raw to a temporary
//! file while the video records, and muxed with the video when the recording stops (two
//! sources are mixed).

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context as _, Result};
use captare_core::config::VideoFormat;
use windows::Win32::Media::Audio::{
    eCapture, eConsole, eRender, DEVICE_STATE_ACTIVE, IAudioCaptureClient, IAudioClient, IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator, AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED,
    AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM, AUDCLNT_STREAMFLAGS_LOOPBACK, AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, WAVEFORMATEX,
};
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL, COINIT_MULTITHREADED, STGM_READ};
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;

use super::finish::{keep_beside, name_beside, replace_file, set_aside, Kept};
use super::{path_arg, SoundDevice, SoundOptions, SoundSource};

/// The raw sample layout of a track (ffmpeg's `-f` names, rate, channels).
#[derive(Debug, Clone)]
struct RawFormat {
    sample_fmt: &'static str,
    rate: u32,
    channels: u16,
}

impl RawFormat {
    /// The header of a WAV file with `len` bytes of these samples.
    fn wav_header(&self, len: u64) -> Vec<u8> {
        let (tag, bits): (u16, u16) = match self.sample_fmt {
            "f32le" => (3, 32),
            "f64le" => (3, 64),
            "s16le" => (1, 16),
            "s24le" => (1, 24),
            _ => (1, 32),
        };
        let block = self.channels * (bits / 8);
        // Past 4 GB the sizes don't fit; players then read to the end of the file.
        let len = u32::try_from(len + 36).map(|n| n - 36).unwrap_or(u32::MAX - 36);
        let mut h = Vec::with_capacity(44);
        h.extend(b"RIFF");
        h.extend((len + 36).to_le_bytes());
        h.extend(b"WAVEfmt ");
        h.extend(16u32.to_le_bytes());
        h.extend(tag.to_le_bytes());
        h.extend(self.channels.to_le_bytes());
        h.extend(self.rate.to_le_bytes());
        h.extend((self.rate * block as u32).to_le_bytes());
        h.extend(block.to_le_bytes());
        h.extend(bits.to_le_bytes());
        h.extend(b"data");
        h.extend(len.to_le_bytes());
        h
    }
}

/// One source being recorded to a raw file.
pub(crate) struct Track {
    source: SoundSource,
    path: PathBuf,
    /// Leave the raw file in place (it could not be saved elsewhere).
    keep: bool,
    format: RawFormat,
    stop: Arc<AtomicBool>,
    /// While set, the device is closed and silence is recorded.
    muted: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<Result<()>>>,
    /// Until the device has opened: where its format comes, or why it can't be opened.
    /// `format` means nothing before that.
    opening: Option<std::sync::mpsc::Receiver<Result<RawFormat>>>,
}

impl Track {
    /// Start recording `source`, in step with `clock` (silence goes before it when the video
    /// has been recording already). The device opens on the track's own thread:
    /// [`Track::opened`] tells how that went.
    fn start(source: SoundSource, (device, volume): (&str, f64), path: PathBuf, clock: &Clock) -> Result<Track> {
        let loopback = source == SoundSource::System;
        let wanted = Wanted { loopback, device: windows::core::HSTRING::from(device) };
        let stop = Arc::new(AtomicBool::new(false));
        let muted = Arc::new(AtomicBool::new(false));
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        let (p, s, clock, m) = (path.clone(), stop.clone(), clock.clone(), muted.clone());
        let thread = std::thread::Builder::new()
            .name(if loopback { "captare-audio-system" } else { "captare-audio-mic" }.into())
            .spawn(move || capture(&wanted, volume as f32, &p, Flags { stop: &s, clock: &clock, muted: &m }, tx))?;
        let format = RawFormat { sample_fmt: "f32le", rate: 48000, channels: 2 };
        Ok(Track { source, path, keep: false, format, stop, muted, thread: Some(thread), opening: Some(rx) })
    }

    /// Whether the device could be opened; `None` while it is still opening, unless `wait`.
    fn opened(&mut self, wait: bool) -> Option<Result<()>> {
        use std::sync::mpsc::TryRecvError;
        let Some(rx) = &self.opening else { return Some(Ok(())) };
        let said = if wait { rx.recv().map_err(|_| TryRecvError::Disconnected) } else { rx.try_recv() };
        let r = match said {
            Err(TryRecvError::Empty) => return None,
            Ok(Ok(format)) => {
                self.format = format;
                Ok(())
            }
            Ok(Err(e)) => Err(e),
            Err(TryRecvError::Disconnected) => Err(match self.thread.take().map(|t| t.join()) {
                Some(Ok(Err(e))) => e,
                _ => anyhow!("audio thread ended"),
            }),
        };
        self.opening = None;
        Some(r)
    }

    /// Stop recording; `true` if there is sound (up to an error, if one ended it).
    fn end(&mut self) -> bool {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(Ok(Err(e))) = self.thread.take().map(|t| t.join()) {
            log::warn!("recording audio ended early: {e:#}");
        }
        let bytes = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
        log::debug!("{:?} sound: {bytes} bytes recorded", self.source);
        bytes > 0
    }

    /// Save the ended track as a WAV file beside `output`; the raw file stays if that fails.
    fn save(&mut self, output: &Path) -> PathBuf {
        let name = if self.source == SoundSource::System { "-system" } else { "-microphone" };
        let write = |to: &Path| -> Result<()> {
            let mut raw = std::fs::File::open(&self.path)?;
            let mut out = std::fs::File::create(to)?;
            out.write_all(&self.format.wav_header(raw.metadata()?.len()))?;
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
        saved.unwrap_or_else(|e| {
            log::warn!("the sound stays in {} ({:?}): {e:#}", self.path.display(), self.format);
            self.keep = true;
            self.path.clone()
        })
    }
}

impl Drop for Track {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        if !self.keep {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// Start recording `source` into a raw file of its own.
fn start_track(source: SoundSource, sound: &SoundOptions, id: &str, clock: &Clock) -> Result<Track> {
    let name = source.file_name();
    let dir = crate::util::runtime_dir().context("no folder for recording audio")?;
    Track::start(source, sound.of(source), dir.join(format!("rec-{id}-{name}.raw")), clock).with_context(|| format!("cannot record {name} audio"))
}

/// The temporary video and its sound tracks, muxed into the output when it stops.
pub(crate) struct AudioMux {
    pub video: PathBuf,
    /// A source's track starts when it is first switched on, and is muted while it is off.
    tracks: Vec<Track>,
    sound: SoundOptions,
    /// In the sound files' names.
    id: String,
    /// Which sources are switched on, as (system, microphone).
    on: [bool; 2],
    clock: Clock,
    /// The length of the parts before the last pause.
    parts: Duration,
}

/// The time the video has recorded, which the sound follows.
#[derive(Default)]
struct Recorded {
    /// Before `since`.
    before: Duration,
    /// The first picture's time of the run going on. `None` until there is one and while
    /// paused: the sound is not recorded then.
    since: Option<Instant>,
}

type Clock = Arc<Mutex<Recorded>>;

fn locked(clock: &Clock) -> std::sync::MutexGuard<'_, Recorded> {
    clock.lock().unwrap_or_else(|e| e.into_inner())
}

impl AudioMux {
    /// The sound of a recording that is starting, with the sources `on` (system,
    /// microphone), and those that could not be started. It counts from [`AudioMux::resume`]
    /// on.
    pub fn start(video: PathBuf, on: [bool; 2], sound: SoundOptions, id: &str) -> (AudioMux, Vec<SoundSource>) {
        let mut a = AudioMux { video, tracks: Vec::new(), sound, id: id.into(), on: [false; 2], clock: Clock::default(), parts: Duration::ZERO };
        // The devices open side by side; a recording starts knowing which of them work.
        let mut missing: Vec<_> = SoundSource::ALL.into_iter().filter(|s| on[*s as usize]).filter_map(|s| a.set_on(s, true)).collect();
        missing.extend(a.take_failed(true));
        (a, missing)
    }

    pub fn is_on(&self) -> [bool; 2] {
        self.on
    }

    /// Switch a source; gives it back when it could not be started, and it stays off. A
    /// device opened for it is not waited for, so that the other source can be switched
    /// meanwhile: [`AudioMux::take_failed`] tells when it does not open.
    pub fn set_on(&mut self, source: SoundSource, on: bool) -> Option<SoundSource> {
        if let Some(t) = self.tracks.iter().find(|t| t.source == source) {
            t.muted.store(!on, Ordering::SeqCst);
        } else if on {
            match start_track(source, &self.sound, &self.id, &self.clock) {
                Ok(t) => self.tracks.push(t),
                Err(e) => {
                    log::warn!("{e:#}");
                    return Some(source);
                }
            }
        }
        self.on[source as usize] = on;
        None
    }

    /// The sources whose device could not be opened, now switched off; with `wait`, those
    /// still opening are waited for.
    pub fn take_failed(&mut self, wait: bool) -> Vec<SoundSource> {
        let mut failed = Vec::new();
        self.tracks.retain_mut(|t| match t.opened(wait) {
            Some(Err(e)) => {
                log::warn!("cannot record {} audio: {e:#}", t.source.file_name());
                failed.push(t.source);
                false
            }
            _ => true,
        });
        for &source in &failed {
            self.on[source as usize] = false;
        }
        failed
    }

    /// The video is paused: so is the sound.
    pub fn pause(&mut self) {
        let mut c = locked(&self.clock);
        if let Some(s) = c.since.take() {
            c.before += s.elapsed();
        }
    }

    /// The parts recorded so far end with one of this length: the next one's sound begins
    /// where its pictures do. `None`: not known, the time since its start is taken.
    pub fn part_recorded(&mut self, length: Option<Duration>) {
        let mut c = locked(&self.clock);
        if let Some(l) = length {
            c.before = self.parts + l;
        }
        self.parts = c.before;
    }

    /// The video goes on, or starts, with a picture at `since`.
    pub fn resume(&mut self, since: Instant) {
        locked(&self.clock).since = Some(since);
    }

    /// Stop the sound, mux it with the finished video into `output`, and remove the
    /// temporary files. When there is no usable sound (or muxing fails) the video is
    /// saved without it rather than lost, and sound that could not be muxed goes to the
    /// returned files.
    ///
    /// `sound_only`: the output gets the sound without the pictures.
    pub fn finish(mut self, output: &Path, format: VideoFormat, sound_only: bool) -> Result<Vec<PathBuf>> {
        self.take_failed(true);
        if sound_only {
            let mut tracks = self.ended();
            let r = if tracks.is_empty() { Err(anyhow!("no sound was recorded")) } else { mux(&self.video, &tracks, output, format, true) };
            let _ = std::fs::remove_file(&self.video);
            let Err(e) = r else { return Ok(Vec::new()) };
            let _ = std::fs::remove_file(output);
            return Err(if tracks.is_empty() { e } else { Kept { reason: format!("the recording could not be saved: {e:#}"), files: tracks.iter_mut().map(|t| t.save(output)).collect() }.into() });
        }
        // Never switched on: the video is the recording.
        if self.tracks.is_empty() && self.video == output {
            return Ok(Vec::new());
        }
        let mut tracks = self.ended();
        let r = if let Err(e) = set_aside(&mut self.video, output) {
            log::warn!("recording saved without sound: {e:#}");
            return Ok(tracks.iter_mut().map(|t| t.save(output)).collect());
        } else if tracks.is_empty() { Err(anyhow!("no sound was recorded")) } else { mux(&self.video, &tracks, output, format, false) };
        let Err(e) = r else {
            let _ = std::fs::remove_file(&self.video);
            return Ok(Vec::new());
        };
        log::warn!("recording saved without sound: {e:#}");
        // What was muxed so far.
        let _ = std::fs::remove_file(output);
        let saved = replace_file(&self.video, output);
        let sound: Vec<PathBuf> = tracks.iter_mut().map(|t| t.save(output)).collect();
        if let Err(e) = saved {
            let mut files = keep_beside(std::slice::from_ref(&self.video), output);
            files.extend(sound);
            return Err(Kept { reason: format!("the recording could not be saved: {e:#}"), files }.into());
        }
        Ok(sound)
    }

    /// Stop the sound; the tracks that have any, the system sound first: the first one
    /// decides the channels of the mix, and a microphone may have one only.
    fn ended(&mut self) -> Vec<Track> {
        // Their format is needed to use what they recorded.
        self.take_failed(true);
        let mut tracks: Vec<Track> = std::mem::take(&mut self.tracks).into_iter().filter_map(|mut t| t.end().then_some(t)).collect();
        tracks.sort_by_key(|t| t.source as usize);
        tracks
    }

    /// The video can't be finished: save the sound beside `output`.
    pub fn keep_sound(mut self, output: &Path) -> Vec<PathBuf> {
        self.ended().iter_mut().map(|t| t.save(output)).collect()
    }

    /// Recording aborted or failed: stop and remove everything.
    pub fn discard(mut self) {
        self.tracks.clear();
        let _ = std::fs::remove_file(&self.video);
    }
}

/// The video with the sound tracks (two are mixed): `captare-media mux-sound`, which does
/// what ffmpeg did with `amix=normalize=0`, AAC 160k (Opus 128k for WebM), `-c:v copy`,
/// `-shortest` and +faststart for MP4.
fn mux(video: &Path, tracks: &[Track], output: &Path, format: VideoFormat, sound_only: bool) -> Result<()> {
    let mut c = Command::new(super::media()?);
    c.arg("mux-sound").arg("--video").arg(path_arg(video));
    for t in tracks {
        let mut spec = path_arg(&t.path);
        spec.push(format!(":{}:{}:{}", t.format.sample_fmt, t.format.rate, t.format.channels));
        c.arg("--track").arg(spec);
    }
    c.args(["--sound", if format == VideoFormat::Webm { "opus" } else { "aac" }]);
    if !matches!(format, VideoFormat::Webm | VideoFormat::Mkv) {
        c.args(["--faststart", "1"]);
    }
    if sound_only {
        c.args(["--sound-only", "1"]);
    }
    c.arg("--output").arg(path_arg(output));
    c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped());
    super::no_window(&mut c);
    let out = super::run_logged(&mut c)?;
    if !out.status.success() {
        bail!("{}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(())
}

/// The raw sample format of a WASAPI mix format.
fn raw_format(f: *const WAVEFORMATEX) -> Result<RawFormat> {
    const WAVE_FORMAT_PCM: u16 = 1;
    const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;
    const WAVE_FORMAT_EXTENSIBLE: u16 = 0xFFFE;
    // SAFETY: `f` is the mix format WASAPI returned; WAVEFORMATEX is packed, so it is
    // read unaligned, and the extensible sub-format GUID (its first field, Data1) sits
    // at byte 24 when wFormatTag says the structure is a WAVEFORMATEXTENSIBLE.
    let (tag, channels, rate, bits) = unsafe {
        let w = std::ptr::read_unaligned(f);
        let mut tag = w.wFormatTag;
        if tag == WAVE_FORMAT_EXTENSIBLE && w.cbSize >= 22 {
            tag = std::ptr::read_unaligned((f as *const u8).add(24) as *const u32) as u16;
        }
        (tag, w.nChannels, w.nSamplesPerSec, w.wBitsPerSample)
    };
    let sample_fmt = match (tag, bits) {
        (WAVE_FORMAT_IEEE_FLOAT, 32) => "f32le",
        (WAVE_FORMAT_IEEE_FLOAT, 64) => "f64le",
        (WAVE_FORMAT_PCM, 16) => "s16le",
        (WAVE_FORMAT_PCM, 24) => "s24le",
        (WAVE_FORMAT_PCM, 32) => "s32le",
        _ => bail!("unsupported audio format (tag {tag}, {bits} bits)"),
    };
    Ok(RawFormat { sample_fmt, rate, channels })
}

/// An open sound source.
trait Packets {
    /// Hand every waiting packet to `sink` (`None`: silence) with its length in bytes.
    /// An error means the device is gone.
    fn read(&mut self, sink: &mut dyn FnMut(Option<&[u8]>, usize)) -> Result<()>;
    /// Another device is to be used now, though this one still works: Windows has another
    /// default (a headset was plugged in), or the chosen one is back.
    fn replaced(&self) -> bool;
}

/// The format a track is recorded in: the first device's mix format.
struct MixFormat {
    /// The WAVEFORMATEX with its extension.
    bytes: Vec<u8>,
    raw: RawFormat,
    /// Bytes per frame.
    block: usize,
}

struct Wasapi {
    client: IAudioClient,
    cap: IAudioCaptureClient,
    block: usize,
    wanted: Wanted,
    enumerator: IMMDeviceEnumerator,
    /// The device's ID.
    id: Vec<u16>,
}

/// Which device a track is recorded from.
#[derive(Clone)]
struct Wanted {
    /// What is played, not what is recorded.
    loopback: bool,
    /// The ID of the chosen device, empty for the default one.
    device: windows::core::HSTRING,
}

/// The chosen device while it is there, or else the default one.
fn wanted_device(enumerator: &IMMDeviceEnumerator, wanted: &Wanted) -> windows::core::Result<IMMDevice> {
    if !wanted.device.is_empty() {
        // SAFETY: plain COM calls. An unplugged device is still known, but not active.
        let chosen = unsafe { enumerator.GetDevice(&wanted.device).ok().filter(|d| d.GetState().is_ok_and(|s| s == DEVICE_STATE_ACTIVE)) };
        if let Some(d) = chosen {
            return Ok(d);
        }
    }
    default_device(enumerator, wanted.loopback)
}

/// The outputs and microphones that are connected and switched on.
pub(super) fn devices() -> Result<Vec<SoundDevice>> {
    // On a thread of its own: COM's mode belongs to the thread.
    std::thread::spawn(|| {
        let _com = com();
        // SAFETY: plain COM calls; the property store and its value outlive their use.
        unsafe {
            let enumerator: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let mut all = Vec::new();
            for (flow, source) in [(eRender, SoundSource::System), (eCapture, SoundSource::Microphone)] {
                let found = enumerator.EnumAudioEndpoints(flow, DEVICE_STATE_ACTIVE)?;
                for i in 0..found.GetCount()? {
                    let Ok(d) = found.Item(i) else { continue };
                    let Ok(id) = device_id(&d) else { continue };
                    let id = String::from_utf16_lossy(&id);
                    let name = d.OpenPropertyStore(STGM_READ).and_then(|s| s.GetValue(&PKEY_Device_FriendlyName)).map(|v| v.to_string()).unwrap_or_default();
                    all.push(SoundDevice { source, name: if name.is_empty() { id.clone() } else { name }, id });
                }
            }
            Ok(all)
        }
    })
    .join()
    .map_err(|_| anyhow!("the sound devices could not be listed"))?
}

/// The default device, for sound or (with `loopback`) what is played.
fn default_device(enumerator: &IMMDeviceEnumerator, loopback: bool) -> windows::core::Result<IMMDevice> {
    // SAFETY: a plain COM call.
    unsafe { enumerator.GetDefaultAudioEndpoint(if loopback { eRender } else { eCapture }, eConsole) }
}

fn device_id(device: &IMMDevice) -> windows::core::Result<Vec<u16>> {
    // SAFETY: GetId returns a NUL-terminated string to be freed with CoTaskMemFree.
    unsafe {
        let id = device.GetId()?;
        let v = id.as_wide().to_vec();
        CoTaskMemFree(Some(id.0 as *const _));
        Ok(v)
    }
}

impl Wasapi {
    /// Open and start the default device, in `format` (converted by Windows) or else in
    /// its own.
    fn open(wanted: &Wanted, format: Option<&MixFormat>) -> Result<(Wasapi, Option<MixFormat>)> {
        let loopback = wanted.loopback;
        // SAFETY: plain COM calls on a thread with COM initialised; the mix format is
        // valid for 18 + cbSize bytes until it is freed with CoTaskMemFree, and the copy
        // passed to Initialize outlives the call.
        unsafe {
            let enumerator: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let device = wanted_device(&enumerator, wanted).context("no default audio device")?;
            let id = device_id(&device)?;
            let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
            let mut flags = if loopback { AUDCLNT_STREAMFLAGS_LOOPBACK } else { 0 };
            let own = match format {
                Some(_) => {
                    flags |= AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
                    None
                }
                None => {
                    let mix = client.GetMixFormat()?;
                    let w = std::ptr::read_unaligned(mix);
                    let bytes = std::slice::from_raw_parts(mix as *const u8, std::mem::size_of::<WAVEFORMATEX>() + w.cbSize as usize).to_vec();
                    let raw = raw_format(mix);
                    CoTaskMemFree(Some(mix as *const _));
                    Some(MixFormat { bytes, raw: raw?, block: w.nBlockAlign as usize })
                }
            };
            let f = format.or(own.as_ref()).context("no audio format")?;
            // 200 ms shared-mode buffer, in 100 ns units.
            client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 2_000_000, 0, f.bytes.as_ptr() as *const WAVEFORMATEX, None)?;
            let cap: IAudioCaptureClient = client.GetService()?;
            let block = f.block;
            client.Start()?;
            log::debug!(
                "{} opened: device {}, {} Hz, {} channel(s), {}{}",
                if loopback { "system sound" } else { "microphone" },
                String::from_utf16_lossy(&id),
                f.raw.rate,
                f.raw.channels,
                f.raw.sample_fmt,
                if format.is_some() { " (converted by Windows)" } else { "" }
            );
            Ok((Wasapi { client, cap, block, wanted: wanted.clone(), enumerator, id }, own))
        }
    }
}

impl Drop for Wasapi {
    fn drop(&mut self) {
        // SAFETY: stopping the stream started in `open`.
        unsafe {
            let _ = self.client.Stop();
        }
    }
}

impl Packets for Wasapi {
    fn read(&mut self, sink: &mut dyn FnMut(Option<&[u8]>, usize)) -> Result<()> {
        // SAFETY: the capture client's buffer is valid between GetBuffer and
        // ReleaseBuffer, and holds `frames * block` bytes.
        unsafe {
            while self.cap.GetNextPacketSize()? > 0 {
                let (mut data, mut frames, mut flags) = (std::ptr::null_mut(), 0u32, 0u32);
                self.cap.GetBuffer(&mut data, &mut frames, &mut flags, None, None)?;
                let bytes = frames as usize * self.block;
                let silent = data.is_null() || flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0;
                sink((!silent).then(|| std::slice::from_raw_parts(data, bytes)), bytes);
                let _ = self.cap.ReleaseBuffer(frames);
            }
        }
        Ok(())
    }

    fn replaced(&self) -> bool {
        // No default at the moment: stay with this one while it works.
        wanted_device(&self.enumerator, &self.wanted).and_then(|d| device_id(&d)).is_ok_and(|id| id != self.id)
    }
}

/// COM for this thread, until the guard is dropped.
fn com() -> impl Drop {
    struct ComGuard;
    impl Drop for ComGuard {
        fn drop(&mut self) {
            // SAFETY: balances the CoInitializeEx below on the same thread.
            unsafe { CoUninitialize() };
        }
    }
    // SAFETY: COM is initialised for this thread only and uninitialised on return.
    let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    ComGuard
}

/// Makes the sound written through it `volume` times as loud (whole samples at a time).
struct Louder<W> {
    out: W,
    sample_fmt: &'static str,
    volume: f32,
    made: Vec<u8>,
}

impl<W: std::io::Write> std::io::Write for Louder<W> {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        if self.volume == 1.0 {
            self.out.write_all(b)?;
        } else {
            self.made.clear();
            self.made.extend_from_slice(b);
            louder(&mut self.made, self.sample_fmt, self.volume);
            self.out.write_all(&self.made)?;
        }
        Ok(b.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.out.flush()
    }
}

/// Multiply samples, kept within what the format holds.
fn louder(b: &mut [u8], sample_fmt: &str, volume: f32) {
    let v = volume as f64;
    match sample_fmt {
        "f32le" => b.as_chunks_mut::<4>().0.iter_mut().for_each(|s| *s = (f32::from_le_bytes(*s) * volume).clamp(-1.0, 1.0).to_le_bytes()),
        "f64le" => b.as_chunks_mut::<8>().0.iter_mut().for_each(|s| *s = (f64::from_le_bytes(*s) * v).clamp(-1.0, 1.0).to_le_bytes()),
        "s16le" => b.as_chunks_mut::<2>().0.iter_mut().for_each(|s| *s = ((i16::from_le_bytes(*s) as f64 * v).round() as i16).to_le_bytes()),
        "s32le" => b.as_chunks_mut::<4>().0.iter_mut().for_each(|s| *s = ((i32::from_le_bytes(*s) as f64 * v).round() as i32).to_le_bytes()),
        "s24le" => b.as_chunks_mut::<3>().0.iter_mut().for_each(|s| {
            let n = i32::from_le_bytes([0, s[0], s[1], s[2]]) >> 8;
            let n = (n as f64 * v).round().clamp(-8_388_608.0, 8_388_607.0) as i32;
            s.copy_from_slice(&n.to_le_bytes()[..3]);
        }),
        _ => {}
    }
}

/// The capture thread: set up WASAPI, report the format through `ready`, then copy
/// packets to `path` until `stop`.
fn capture(wanted: &Wanted, volume: f32, path: &Path, flags: Flags, ready: std::sync::mpsc::SyncSender<Result<RawFormat>>) -> Result<()> {
    let _com = com();
    let file = std::io::BufWriter::new(std::fs::File::create(path).with_context(|| format!("creating {}", path.display()))?);
    let (device, format) = match Wasapi::open(wanted, None).and_then(|(d, f)| Ok((d, f.context("no audio format")?))) {
        Ok(v) => v,
        Err(e) => {
            let _ = ready.send(Err(anyhow!("{e:#}")));
            return Err(e);
        }
    };
    let _ = ready.send(Ok(format.raw.clone()));
    let mut out = Louder { out: file, sample_fmt: format.raw.sample_fmt, volume, made: Vec::new() };
    let reopen = || Wasapi::open(wanted, Some(&format)).map(|(d, _)| d);
    let r = record(device, reopen, &mut out, (format.raw.rate, format.block), flags);
    out.flush()?;
    Ok(r?)
}

/// How often a lost device, or a new default one, is looked for.
const REOPEN_EVERY: Duration = Duration::from_millis(500);

/// What the recording asks of a capture thread.
#[derive(Clone, Copy)]
struct Flags<'a> {
    stop: &'a AtomicBool,
    clock: &'a Clock,
    muted: &'a AtomicBool,
}

/// How much sound from before the first picture is kept until its time is known (seconds).
const KEPT_SECONDS: usize = 3;

/// Write `device`'s sound to `out` until `stop`, in step with the clock: each run's sound
/// begins at its first picture (silence goes before sound that begins later). While muted the device is closed. When the device
/// goes away (a headset is unplugged) recording goes on with the one `reopen` finds, and
/// silence until then. When another becomes the default (a headset is plugged in) it goes
/// on with that one.
fn record<D: Packets>(device: D, mut reopen: impl FnMut() -> Result<D>, out: &mut impl std::io::Write, (rate, block): (u32, usize), flags: Flags) -> std::io::Result<()> {
    let Flags { stop, clock, muted } = flags;
    let mut device = Some(device);
    let mut look_at = Instant::now();
    // The run being recorded, and what was heard since the last one: the first picture is
    // some milliseconds old when its time gets here.
    let mut run = None;
    let mut heard: Vec<u8> = Vec::new();
    let mut was_muted = false;
    let rate = rate as u64;
    let mut written: u64 = 0;
    let mut padded: u64 = 0;
    let zeros = vec![0u8; block * 4800];
    while !stop.load(Ordering::SeqCst) {
        std::thread::sleep(Duration::from_millis(10));
        let now = Instant::now();
        let (since, active) = {
            let c = locked(clock);
            (c.since, c.before + c.since.map(|s| now.saturating_duration_since(s)).unwrap_or_default())
        };
        let begins = since.is_some() && since != run;
        run = since;
        // Where the sound is to be by now.
        let expected = (active.as_secs_f64() * rate as f64) as u64;
        let is_muted = muted.load(Ordering::SeqCst);
        if is_muted != was_muted {
            was_muted = is_muted;
            log::debug!("sound {}", if is_muted { "off: the device is closed" } else { "on again" });
            look_at = now;
        }
        if is_muted {
            device = None;
            // Nor may what was heard before it went off get into a run that begins later.
            heard.clear();
        } else if let Some(d) = device.as_mut() {
            let mut result = Ok(());
            let read = d.read(&mut |data, bytes| {
                if result.is_err() {
                    return;
                }
                if begins || since.is_none() {
                    match data {
                        Some(b) => heard.extend_from_slice(b),
                        None => heard.resize(heard.len() + bytes, 0),
                    }
                    return;
                }
                result = match data {
                    Some(b) => out.write_all(b),
                    None => write_zeros(out, &zeros, bytes),
                };
                written += (bytes / block) as u64;
            });
            result?;
            let most = rate as usize * block * KEPT_SECONDS;
            if heard.len() > most {
                heard.drain(..heard.len() - most);
            }
            if let Err(e) = read {
                log::warn!("the audio device went away ({e:#}); looking for another");
                device = None;
            } else if now >= look_at {
                if d.replaced() {
                    match reopen() {
                        Ok(new) => {
                            log::info!("recording audio from the new default device");
                            device = Some(new);
                        }
                        Err(e) => log::debug!("the new default audio device can't be used yet: {e:#}"),
                    }
                }
                look_at = Instant::now() + REOPEN_EVERY;
            }
        } else if now >= look_at {
            match reopen() {
                Ok(d) => {
                    log::info!("recording audio from the new default device");
                    device = Some(d);
                }
                Err(e) => log::debug!("no audio device yet: {e:#}"),
            }
            look_at = Instant::now() + REOPEN_EVERY;
        }
        if begins {
            // What was heard ends now: the part since the first picture counts.
            let frames = (heard.len() / block) as u64;
            let silent = expected.saturating_sub(written + frames);
            write_zeros(out, &zeros, silent as usize * block)?;
            padded += silent;
            written += silent;
            let early = (written + frames).saturating_sub(expected).min(frames);
            out.write_all(&heard[early as usize * block..])?;
            written += frames - early;
        }
        if since.is_some() {
            heard.clear();
        }
        // The loopback stream sends nothing while nothing plays: fill the gap with
        // silence so the sound stays in step with the video.
        if expected > written + if is_muted { rate / 25 } else { rate / 10 } {
            let pad = expected - written - rate / 50;
            write_zeros(out, &zeros, pad as usize * block)?;
            written += pad;
            padded += pad;
        }
    }
    log::debug!("sound ended: {:.1} s, {:.1} s of it silence filled in", written as f64 / rate as f64, padded as f64 / rate as f64);
    Ok(())
}

fn write_zeros(out: &mut impl std::io::Write, zeros: &[u8], mut n: usize) -> std::io::Result<()> {
    while n > 0 {
        let k = n.min(zeros.len());
        out.write_all(&zeros[..k])?;
        n -= k;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::finish::tests::Dir;
    use super::*;

    #[test]
    fn the_volume_keeps_to_the_format() {
        let run = |fmt, b: &[u8], v| {
            let mut out = Louder { out: Vec::new(), sample_fmt: fmt, volume: v, made: Vec::new() };
            out.write_all(b).unwrap();
            out.out
        };
        let f32s = |v: &[f32]| v.iter().flat_map(|x| x.to_le_bytes()).collect::<Vec<_>>();
        assert_eq!(run("f32le", &f32s(&[0.25, -0.75]), 2.0), f32s(&[0.5, -1.0]));
        let i16s = |v: &[i16]| v.iter().flat_map(|x| x.to_le_bytes()).collect::<Vec<_>>();
        assert_eq!(run("s16le", &i16s(&[100, -30000, 30000]), 1.5), i16s(&[150, -32768, 32767]));
        assert_eq!(run("s16le", &i16s(&[100, -30000]), 0.0), i16s(&[0, 0]));
        // -2 and the largest, in 24 bits.
        assert_eq!(run("s24le", &[0xfe, 0xff, 0xff, 0xff, 0xff, 0x7f], 2.0), [0xfc, 0xff, 0xff, 0xff, 0xff, 0x7f]);
        assert_eq!(run("s32le", &7i32.to_le_bytes(), 1.0), 7i32.to_le_bytes());
    }


    /// A recording that has gone on for `before`.
    fn running(before: Duration) -> Clock {
        Arc::new(Mutex::new(Recorded { before, since: Some(Instant::now()) }))
    }

    /// One packet of `0` per read, at the clock's pace.
    struct Clocked(u8, Instant, u64);
    impl Packets for Clocked {
        fn read(&mut self, sink: &mut dyn FnMut(Option<&[u8]>, usize)) -> Result<()> {
            let n = self.1.elapsed().as_millis() as u64 - self.2;
            self.2 += n;
            sink(Some(&vec![self.0; n as usize * 2]), n as usize * 2);
            Ok(())
        }
        fn replaced(&self) -> bool {
            false
        }
    }

    /// Each millisecond of sound says when it was heard.
    struct Stamped(Instant, u64);
    impl Packets for Stamped {
        fn read(&mut self, sink: &mut dyn FnMut(Option<&[u8]>, usize)) -> Result<()> {
            let to = self.0.elapsed().as_millis() as u64;
            let b: Vec<u8> = (self.1..to).flat_map(|ms| (ms as u16).to_le_bytes()).collect();
            self.1 = to;
            sink(Some(&b), b.len());
            Ok(())
        }
        fn replaced(&self) -> bool {
            false
        }
    }

    /// Switched off while paused: nothing heard before that goes into what follows.
    #[test]
    fn muted_sound_does_not_get_in_when_the_video_goes_on() {
        let (stop, muted, clock) = (AtomicBool::new(false), AtomicBool::new(false), Clock::default());
        let mut out = Vec::new();
        std::thread::scope(|s| {
            s.spawn(|| {
                std::thread::sleep(Duration::from_millis(300));
                muted.store(true, Ordering::SeqCst);
                std::thread::sleep(Duration::from_millis(100));
                // The first picture is a little old by the time its time gets here.
                locked(&clock).since = Instant::now().checked_sub(Duration::from_millis(100));
                std::thread::sleep(Duration::from_millis(300));
                stop.store(true, Ordering::SeqCst);
            });
            let flags = Flags { stop: &stop, clock: &clock, muted: &muted };
            record(Clocked(7, Instant::now(), 0), || bail!("no other"), &mut out, (1000, 2), flags).unwrap();
        });
        assert!(!out.is_empty() && out.iter().all(|b| *b == 0));
    }

    /// The device is open 0.7 s before the first picture, and stays open in the pause.
    #[test]
    fn the_sound_begins_with_the_first_picture_of_each_part() {
        let (stop, muted) = (AtomicBool::new(false), AtomicBool::new(false));
        let mut mux = AudioMux { video: PathBuf::new(), tracks: Vec::new(), sound: SoundOptions::default(), id: String::new(), on: [true, false], clock: Clock::default(), parts: Duration::ZERO };
        let clock = mux.clock.clone();
        let mut out = Vec::new();
        let zero = Instant::now();
        let ms = Duration::from_millis;
        let (mut first, mut second) = (0, 0);
        std::thread::scope(|s| {
            s.spawn(|| {
                std::thread::sleep(ms(700));
                let at = Instant::now();
                first = (at - zero).as_millis() as i64;
                // The word of it takes a moment.
                std::thread::sleep(ms(60));
                mux.resume(at);
                std::thread::sleep(ms(500));
                mux.pause();
                // The pictures are a bit longer than the sound.
                mux.part_recorded(Some(ms(600)));
                std::thread::sleep(ms(300));
                let at = Instant::now();
                mux.resume(at);
                second = (at - zero).as_millis() as i64;
                std::thread::sleep(ms(500));
                stop.store(true, Ordering::SeqCst);
            });
            record(Stamped(zero, 0), || bail!("no other"), &mut out, (1000, 2), Flags { stop: &stop, clock: &clock, muted: &muted }).unwrap();
        });
        let heard = |at: usize| u16::from_le_bytes([out[at * 2], out[at * 2 + 1]]) as i64;
        for at in [0, 250, 500] {
            assert!((heard(at) - first - at as i64).abs() <= 8, "{at}: {} after {first}", heard(at));
        }
        for at in [0, 200, 400] {
            assert!((heard(600 + at) - second - at as i64).abs() <= 8, "{at}: {} after {second}", heard(600 + at));
        }
    }

    /// Sends one packet of `0`, then is unplugged when `1` says so.
    struct Fake(u8, bool, bool);
    impl Packets for Fake {
        fn read(&mut self, sink: &mut dyn FnMut(Option<&[u8]>, usize)) -> Result<()> {
            if !std::mem::replace(&mut self.2, true) {
                sink(Some(&[self.0; 8]), 8);
                return Ok(());
            }
            if self.1 { bail!("device invalidated") } else { Ok(()) }
        }
        fn replaced(&self) -> bool {
            false
        }
    }

    /// Keeps sending `0`; another device is the default once `1` is set.
    struct Steady<'a>(u8, Option<&'a AtomicBool>);
    impl Packets for Steady<'_> {
        fn read(&mut self, sink: &mut dyn FnMut(Option<&[u8]>, usize)) -> Result<()> {
            sink(Some(&[self.0; 8]), 8);
            Ok(())
        }
        fn replaced(&self) -> bool {
            self.1.is_some_and(|r| r.load(Ordering::SeqCst))
        }
    }

    #[test]
    fn a_new_default_device_is_followed_while_the_old_one_works() {
        let (stop, plugged, clock) = (AtomicBool::new(false), AtomicBool::new(false), running(Duration::ZERO));
        let mut out = Vec::new();
        let mut tries = 0;
        let reopen = || {
            tries += 1;
            // Not ready at first: the old device goes on meanwhile.
            if tries == 1 {
                bail!("device in use")
            }
            Ok(Steady(2, None))
        };
        std::thread::scope(|s| {
            s.spawn(|| {
                std::thread::sleep(REOPEN_EVERY / 2);
                plugged.store(true, Ordering::SeqCst);
                std::thread::sleep(REOPEN_EVERY * 4);
                stop.store(true, Ordering::SeqCst);
            });
            record(Steady(1, Some(&plugged)), reopen, &mut out, (1000, 2), Flags { stop: &stop, clock: &clock, muted: &AtomicBool::new(false) }).unwrap();
        });
        assert_eq!(tries, 2);
        let first_new = out.iter().position(|b| *b == 2).expect("the new device was not used");
        assert!(out[..first_new].contains(&1) && !out[first_new..].contains(&1));
    }

    #[test]
    fn an_unplugged_device_is_replaced_and_its_sound_kept() {
        let (stop, clock) = (AtomicBool::new(false), running(Duration::ZERO));
        let mut out = Vec::new();
        let mut tries = 0;
        let reopen = || {
            tries += 1;
            // The first look finds nothing yet.
            if tries == 1 {
                bail!("no default audio device")
            }
            Ok(Fake(2, false, false))
        };
        std::thread::scope(|s| {
            s.spawn(|| {
                std::thread::sleep(REOPEN_EVERY * 3);
                stop.store(true, Ordering::SeqCst);
            });
            record(Fake(1, true, false), reopen, &mut out, (1000, 2), Flags { stop: &stop, clock: &clock, muted: &AtomicBool::new(false) }).unwrap();
        });
        assert_eq!(tries, 2);
        assert_eq!(out.iter().filter(|b| **b == 1).count(), 8);
        assert_eq!(out.iter().filter(|b| **b == 2).count(), 8);
        // The gap is silence: the new device's sound is where it was heard (at 0.5 s).
        let at = out.iter().position(|b| *b == 2).unwrap() / 2;
        assert!(at >= 350, "{at}");
    }

    /// Switched on two seconds into the recording, off, and on again.
    #[test]
    fn switched_off_sound_is_silence_at_its_own_time() {
        let (stop, muted, clock) = (AtomicBool::new(false), AtomicBool::new(false), running(Duration::from_secs(2)));
        let mut out = Vec::new();
        std::thread::scope(|s| {
            s.spawn(|| {
                for m in [true, false] {
                    std::thread::sleep(Duration::from_secs(1));
                    muted.store(m, Ordering::SeqCst);
                }
                std::thread::sleep(Duration::from_secs(1));
                stop.store(true, Ordering::SeqCst);
            });
            let flags = Flags { stop: &stop, clock: &clock, muted: &muted };
            record(Clocked(1, Instant::now(), 0), || Ok(Clocked(2, Instant::now(), 0)), &mut out, (1000, 2), flags).unwrap();
        });
        // 1000 frames of 2 bytes a second; the middle of each second.
        let heard: Vec<u8> = (0..5).map(|s| out[s * 2000 + 1000]).collect();
        assert_eq!(heard, [0, 0, 1, 0, 2]);
        assert!(out[2400 * 2..2800 * 2].iter().all(|b| *b == 1) && out[3400 * 2..3800 * 2].iter().all(|b| *b == 0) && out[4400 * 2..4800 * 2].iter().all(|b| *b == 2));
    }

    fn track(d: &Dir, name: &str, result: Result<()>) -> Track {
        let format = RawFormat { sample_fmt: "s16le", rate: 48000, channels: 2 };
        let flag = || Arc::new(AtomicBool::new(false));
        Track { source: SoundSource::System, path: d.file(name, &[7; 400]), keep: false, format, stop: flag(), muted: flag(), thread: Some(std::thread::spawn(move || result)), opening: None }
    }

    #[test]
    fn a_device_that_does_not_open_is_switched_off_later() {
        let d = Dir::new();
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        let mut t = track(&d, "a.raw", Ok(()));
        t.opening = Some(rx);
        let mut a = AudioMux { video: d.0.join("v.mp4"), tracks: vec![t], sound: SoundOptions::default(), id: String::new(), on: [true, false], clock: Clock::default(), parts: Duration::ZERO };
        assert!(a.take_failed(false).is_empty(), "still opening");
        // It can be muted before it has opened.
        assert_eq!(a.set_on(SoundSource::System, false), None);
        assert!(a.tracks[0].muted.load(Ordering::SeqCst));
        a.set_on(SoundSource::System, true);
        tx.send(Err(anyhow!("no device"))).unwrap();
        assert_eq!(a.take_failed(false), [SoundSource::System]);
        assert_eq!(a.is_on(), [false, false]);
    }

    #[test]
    fn sound_recorded_before_an_error_is_used() {
        let d = Dir::new();
        assert!(track(&d, "a.raw", Err(anyhow!("disk full"))).end());
    }

    #[test]
    fn sound_that_cannot_be_muxed_is_kept_with_the_video() {
        let d = Dir::new();
        // Not a video, so the media helper (or its absence) fails the mux.
        let video = d.file("run/video.mp4", b"not a video");
        let output = d.0.join("clip.mp4");
        let raw = track(&d, "run/a.raw", Ok(()));
        let raw_path = raw.path.clone();
        let sound = AudioMux { video: video.clone(), tracks: vec![raw], sound: SoundOptions::default(), id: String::new(), on: [true, false], clock: Clock::default(), parts: Duration::ZERO }.finish(&output, VideoFormat::Mp4, false).unwrap();
        assert_eq!(std::fs::read(&output).unwrap(), b"not a video");
        assert_eq!(sound, [d.0.join("clip-system.wav")]);
        let wav = std::fs::read(&sound[0]).unwrap();
        assert_eq!((wav.len(), &wav[..4], &wav[8..16], &wav[40..44]), (444, &b"RIFF"[..], &b"WAVEfmt "[..], &400u32.to_le_bytes()[..]));
        assert!(!video.exists() && !raw_path.exists());
    }
}
