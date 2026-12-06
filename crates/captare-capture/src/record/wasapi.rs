//! Windows recording sound through WASAPI: the system sound (loopback of the default
//! output device) and the default microphone. ffmpeg on Windows has no WASAPI input, so
//! each source is written raw to a temporary file while the video records, and muxed
//! with the video when the recording stops (two sources are mixed).

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context as _, Result};
use captare_core::config::VideoFormat;
use windows::Win32::Media::Audio::{
    eCapture, eConsole, eRender, IAudioCaptureClient, IAudioClient, IMMDeviceEnumerator, MMDeviceEnumerator, AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED,
    AUDCLNT_STREAMFLAGS_LOOPBACK, WAVEFORMATEX,
};
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL, COINIT_MULTITHREADED};

use super::{ffmpeg, path_arg};

/// The raw sample layout of a track, as ffmpeg's `-f`, `-ar` and `-ac`.
#[derive(Debug, Clone)]
struct RawFormat {
    sample_fmt: &'static str,
    rate: u32,
    channels: u16,
}

/// One source being recorded to a raw file.
pub(crate) struct Track {
    path: PathBuf,
    format: RawFormat,
    stop: Arc<AtomicBool>,
    /// While set, the sound is dropped (the video is paused too).
    paused: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<Result<()>>>,
}

impl Track {
    fn start(loopback: bool, path: PathBuf) -> Result<Track> {
        let stop = Arc::new(AtomicBool::new(false));
        let paused = Arc::new(AtomicBool::new(false));
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        let (p, s, ps) = (path.clone(), stop.clone(), paused.clone());
        let thread = std::thread::Builder::new()
            .name(if loopback { "captare-audio-system" } else { "captare-audio-mic" }.into())
            .spawn(move || capture(loopback, &p, &s, &ps, tx))?;
        match rx.recv() {
            Ok(Ok(format)) => Ok(Track { path, format, stop, paused, thread: Some(thread) }),
            Ok(Err(e)) => {
                let _ = thread.join();
                let _ = std::fs::remove_file(&path);
                Err(e)
            }
            Err(_) => {
                let r = thread.join();
                let _ = std::fs::remove_file(&path);
                Err(match r {
                    Ok(Err(e)) => e,
                    _ => anyhow!("audio thread ended"),
                })
            }
        }
    }

    /// Stop recording; `true` if the file is usable.
    fn end(&mut self) -> bool {
        self.stop.store(true, Ordering::SeqCst);
        let ok = match self.thread.take().map(|t| t.join()) {
            Some(Ok(Ok(()))) => true,
            Some(Ok(Err(e))) => {
                log::warn!("recording audio failed: {e:#}");
                false
            }
            _ => false,
        };
        ok && std::fs::metadata(&self.path).is_ok_and(|m| m.len() > 0)
    }
}

impl Drop for Track {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Start the asked-for sources. One that cannot start (no microphone, no output
/// device) is left out with a warning: the video still records.
pub(crate) fn start_tracks(system: bool, mic: bool) -> Vec<Track> {
    let mut v = Vec::new();
    let dir = match crate::util::runtime_dir() {
        Ok(d) => d,
        Err(e) => {
            log::warn!("no folder for recording audio: {e:#}");
            return v;
        }
    };
    let pid = std::process::id();
    for (on, loopback, name) in [(system, true, "system"), (mic, false, "mic")] {
        if !on {
            continue;
        }
        match Track::start(loopback, dir.join(format!("rec-{pid}-{name}.raw"))) {
            Ok(t) => v.push(t),
            Err(e) => log::warn!("cannot record {} audio: {e:#}", if loopback { "system" } else { "microphone" }),
        }
    }
    v
}

/// The temporary video and its sound tracks, muxed into the output when it stops.
pub(crate) struct AudioMux {
    pub video: PathBuf,
    pub tracks: Vec<Track>,
}

impl AudioMux {
    /// Pause or resume every source.
    pub fn set_paused(&self, paused: bool) {
        for t in &self.tracks {
            t.paused.store(paused, Ordering::SeqCst);
        }
    }

    /// Stop the sound, mux it with the finished video into `output`, and remove the
    /// temporary files. When there is no usable sound (or muxing fails) the video is
    /// kept without it rather than lost.
    pub fn finish(mut self, output: &Path, format: VideoFormat) -> Result<()> {
        let tracks: Vec<Track> = std::mem::take(&mut self.tracks).into_iter().filter_map(|mut t| t.end().then_some(t)).collect();
        let r = if tracks.is_empty() { Err(anyhow!("no sound was recorded")) } else { mux(&self.video, &tracks, output, format) };
        drop(tracks);
        if let Err(e) = r {
            log::warn!("recording saved without sound: {e:#}");
            let _ = std::fs::remove_file(output);
            if std::fs::rename(&self.video, output).is_err() {
                std::fs::copy(&self.video, output).context("saving the recording")?;
            }
        }
        let _ = std::fs::remove_file(&self.video);
        Ok(())
    }

    /// Recording aborted or failed: stop and remove everything.
    pub fn discard(mut self) {
        self.tracks.clear();
        let _ = std::fs::remove_file(&self.video);
    }
}

fn mux(video: &Path, tracks: &[Track], output: &Path, format: VideoFormat) -> Result<()> {
    let mut c = Command::new(ffmpeg()?);
    c.args(["-hide_banner", "-loglevel", "error", "-y", "-i"]).arg(path_arg(video));
    for t in tracks {
        c.args(["-f", t.format.sample_fmt, "-ar", &t.format.rate.to_string(), "-ac", &t.format.channels.to_string(), "-i"]).arg(path_arg(&t.path));
    }
    if tracks.len() > 1 {
        let inputs: String = (1..=tracks.len()).map(|i| format!("[{i}:a]")).collect();
        c.args(["-filter_complex", &format!("{inputs}amix=inputs={}:duration=longest:normalize=0[a]", tracks.len()), "-map", "0:v", "-map", "[a]"]);
    } else {
        c.args(["-map", "0:v", "-map", "1:a"]);
    }
    c.args(["-c:v", "copy"]);
    match format {
        VideoFormat::Webm => c.args(["-c:a", "libopus", "-b:a", "128k", "-f", "webm"]),
        VideoFormat::Mkv => c.args(["-c:a", "aac", "-b:a", "160k", "-f", "matroska"]),
        _ => c.args(["-c:a", "aac", "-b:a", "160k", "-movflags", "+faststart", "-f", "mp4"]),
    };
    // The sound may run a little past the last video frame.
    c.arg("-shortest").arg(path_arg(output));
    c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped());
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        c.creation_flags(CREATE_NO_WINDOW);
    }
    let out = c.output().context("starting ffmpeg")?;
    if !out.status.success() {
        bail!("ffmpeg: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(())
}

/// The ffmpeg sample format of a WASAPI mix format.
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

/// The capture thread: set up WASAPI, report the format through `ready`, then copy
/// packets to `path` until `stop`.
fn capture(loopback: bool, path: &Path, stop: &AtomicBool, paused: &AtomicBool, ready: std::sync::mpsc::SyncSender<Result<RawFormat>>) -> Result<()> {
    // SAFETY: COM is initialised for this thread only and uninitialised on return.
    let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    struct ComGuard;
    impl Drop for ComGuard {
        fn drop(&mut self) {
            // SAFETY: balances the CoInitializeEx above on the same thread.
            unsafe { CoUninitialize() };
        }
    }
    let _com = ComGuard;
    let setup = || -> Result<(IAudioClient, IAudioCaptureClient, RawFormat, usize)> {
        // SAFETY: plain COM calls; the mix format is freed with CoTaskMemFree once read.
        unsafe {
            let enumerator: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let device = enumerator.GetDefaultAudioEndpoint(if loopback { eRender } else { eCapture }, eConsole).context("no default audio device")?;
            let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
            let mix = client.GetMixFormat()?;
            let format = raw_format(mix);
            let block = std::ptr::read_unaligned(mix).nBlockAlign as usize;
            // 200 ms shared-mode buffer, in 100 ns units.
            let init = client.Initialize(AUDCLNT_SHAREMODE_SHARED, if loopback { AUDCLNT_STREAMFLAGS_LOOPBACK } else { 0 }, 2_000_000, 0, mix, None);
            CoTaskMemFree(Some(mix as *const _));
            let format = format?;
            init?;
            let cap: IAudioCaptureClient = client.GetService()?;
            Ok((client, cap, format, block))
        }
    };
    let (client, cap, format, block) = match setup() {
        Ok(v) => v,
        Err(e) => {
            let _ = ready.send(Err(anyhow!("{e:#}")));
            return Err(e);
        }
    };
    let mut out = std::io::BufWriter::new(std::fs::File::create(path).with_context(|| format!("creating {}", path.display()))?);
    // SAFETY: starting the stream initialised above.
    unsafe { client.Start()? };
    let _ = ready.send(Ok(format.clone()));
    // Time recorded so far, without the time spent paused.
    let mut active = Duration::ZERO;
    let mut last = Instant::now();
    let rate = format.rate as u64;
    let mut written: u64 = 0;
    let zeros = vec![0u8; block * 4800];
    let mut result = Ok(());
    'run: while !stop.load(Ordering::SeqCst) {
        std::thread::sleep(Duration::from_millis(10));
        let now = Instant::now();
        let is_paused = paused.load(Ordering::SeqCst);
        if !is_paused {
            active += now - last;
        }
        last = now;
        loop {
            // SAFETY: the capture client's buffer is valid between GetBuffer and
            // ReleaseBuffer, and holds `frames * block` bytes.
            let packet = unsafe {
                match cap.GetNextPacketSize() {
                    Ok(0) => break,
                    Ok(_) => {}
                    Err(e) => {
                        result = Err(e.into());
                        break 'run;
                    }
                }
                let (mut data, mut frames, mut flags) = (std::ptr::null_mut(), 0u32, 0u32);
                if let Err(e) = cap.GetBuffer(&mut data, &mut frames, &mut flags, None, None) {
                    result = Err(e.into());
                    break 'run;
                }
                let bytes = frames as usize * block;
                let w = if is_paused {
                    Ok(())
                } else if data.is_null() || flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 {
                    write_zeros(&mut out, &zeros, bytes)
                } else {
                    out.write_all(std::slice::from_raw_parts(data, bytes))
                };
                let _ = cap.ReleaseBuffer(frames);
                w.map(|_| if is_paused { 0 } else { frames })
            };
            match packet {
                Ok(frames) => written += frames as u64,
                Err(e) => {
                    result = Err(e.into());
                    break 'run;
                }
            }
        }
        // The loopback stream sends nothing while nothing plays: fill the gap with
        // silence so the sound stays in step with the video.
        let expected = (active.as_secs_f64() * rate as f64) as u64;
        if expected > written + rate / 10 {
            let pad = expected - written - rate / 50;
            if let Err(e) = write_zeros(&mut out, &zeros, pad as usize * block) {
                result = Err(e.into());
                break;
            }
            written += pad;
        }
    }
    // SAFETY: stopping the stream started above.
    unsafe {
        let _ = client.Stop();
    }
    out.flush()?;
    result
}

fn write_zeros(out: &mut impl std::io::Write, zeros: &[u8], mut n: usize) -> std::io::Result<()> {
    while n > 0 {
        let k = n.min(zeros.len());
        out.write_all(&zeros[..k])?;
        n -= k;
    }
    Ok(())
}
