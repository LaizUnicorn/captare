//! Playing videos and animated images inside Captare: pictures as a stream (never the whole
//! file in memory) and the sound of a video.
//!
//! Videos are decoded by Captare's media helper (`captare-media`), one process for the
//! pictures and one for the sound, as ffmpeg did. GIF, animated WebP and animated PNG are
//! decoded here, with their own timing and transparency.

use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel, sync_channel};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use image::{AnimationDecoder, ImageDecoder, ImageFormat, Limits, RgbaImage};

use crate::proc;

/// One picture and when it is shown, in seconds from where playing started. The pixels are
/// BGRA (what gpui draws).
pub struct Picture {
    pub pixels: RgbaImage,
    pub at: f64,
}

/// Pictures decoded ahead of the one shown.
const AHEAD: usize = 4;

/// A helper process that ends when this is dropped, also when it was still being started.
#[derive(Clone, Default)]
struct Helper(Arc<HelperState>);

#[derive(Default)]
struct HelperState {
    stopped: AtomicBool,
    cancelled: AtomicBool,
    child: Mutex<Option<Child>>,
    stderr: Mutex<Option<std::thread::JoinHandle<()>>>,
    error: Mutex<Option<String>>,
}

impl Helper {
    fn stopped(&self) -> bool {
        self.0.stopped.load(Ordering::SeqCst)
    }

    fn cancelled(&self) -> bool {
        self.0.cancelled.load(Ordering::SeqCst)
    }

    fn set_error(&self, msg: String) {
        if let Ok(mut e) = self.0.error.lock()
            && e.is_none()
        {
            *e = Some(msg);
        }
    }

    fn error(&self) -> Option<String> {
        self.0.error.lock().ok().and_then(|e| e.clone())
    }

    /// Cancel and stop the helper (suppresses stderr warnings expected on caller drop).
    fn stop(&self) {
        self.0.cancelled.store(true, Ordering::SeqCst);
        self.reap(true);
    }

    /// Collect the helper after stdout reached EOF, keeping any non-zero exit error.
    fn finish(&self) {
        self.reap(false);
    }

    fn reap(&self, kill: bool) {
        self.0.stopped.store(true, Ordering::SeqCst);
        let status = if let Some(mut c) = self.0.child.lock().unwrap_or_else(|e| e.into_inner()).take() {
            if kill {
                let _ = c.kill();
            }
            c.wait().ok()
        } else {
            None
        };
        if !kill {
            // Let the stderr reader finish before falling back to the generic exit status.
            if let Some(j) = self.0.stderr.lock().unwrap_or_else(|e| e.into_inner()).take() {
                let _ = j.join();
            }
            if let Some(status) = status
                && !status.success()
                && !self.cancelled()
            {
                let msg = self.error().unwrap_or_else(|| format!("the media helper failed ({status})"));
                self.set_error(msg);
            }
        }
    }

    /// Start `cmd` and give its output; `None` when it was stopped meanwhile. Its messages go
    /// to the log.
    fn run(&self, mut cmd: Command, what: &'static str) -> Result<Option<ChildStdout>> {
        cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut slot = self.0.child.lock().unwrap_or_else(|e| e.into_inner());
        if self.stopped() {
            return Ok(None);
        }
        let mut child = cmd.spawn().with_context(|| format!("starting {}", cmd.get_program().to_string_lossy()))?;
        let out = child.stdout.take().context("no output from captare-media")?;
        if let Some(err) = child.stderr.take() {
            let helper = self.clone();
            let j = std::thread::spawn(move || {
                let mut err = BufReader::new(err);
                let mut text = Vec::new();
                let _ = err.by_ref().take(4096).read_to_end(&mut text);
                // Read on, or the helper would wait for room in the pipe.
                let _ = std::io::copy(&mut err, &mut std::io::sink());
                let text = String::from_utf8_lossy(&text);
                let trimmed = text.trim();
                if !trimmed.is_empty() && !helper.cancelled() {
                    if let Some(last) = trimmed.lines().rev().map(str::trim).find(|l| !l.is_empty()) {
                        helper.set_error(last.to_string());
                    }
                    log::warn!("{what}: {trimmed}");
                }
            });
            *self.0.stderr.lock().unwrap_or_else(|e| e.into_inner()) = Some(j);
        }
        *slot = Some(child);
        Ok(Some(out))
    }
}

/// The helper's arguments for `input` from second `from`, after the command and its own
/// options. `--` first, so a name starting with `-` is never an option.
fn input_args(input: &Path, from: f64) -> Result<Vec<String>> {
    proc::require_file(input)?;
    let abs = std::path::absolute(input)?;
    let abs = abs.to_str().context("path is not valid UTF-8")?;
    Ok(vec!["--from".into(), format!("{:.3}", from.max(0.0)), "--".into(), abs.to_string()])
}

/// `captare-media pictures`: the pictures as BGRA at `fps` and `w`x`h`, as ffmpeg gave them
/// with `-ss FROM -an -sn -vf fps=F,scale=W:H:flags=bicubic -f rawvideo -pix_fmt bgra`.
fn video_args(input: &Path, from: f64, (w, h): (u32, u32), fps: f64) -> Result<Vec<String>> {
    let mut a: Vec<String> = ["pictures".into(), "--size".into(), format!("{w}x{h}"), "--fps".into(), format!("{fps:.4}")].into();
    a.extend(input_args(input, from)?);
    Ok(a)
}

/// The pictures of a video or an animated image, decoded on a thread of their own. Dropping
/// it ends the decoding.
pub struct Pictures {
    helper: Helper,
    pub rx: Receiver<Picture>,
}

impl Pictures {
    /// Non-zero exit or stderr error from the helper, if it failed instead of finishing normally.
    pub fn error(&self) -> Option<String> {
        self.helper.error()
    }

    /// The pictures of video `input` from second `from` on, scaled to `size`, `fps` a second.
    pub fn video(helper: &Path, input: &Path, from: f64, size: (u32, u32), fps: f64) -> Result<Pictures> {
        let mut cmd = proc::tool_command(helper);
        cmd.args(video_args(input, from, size, fps)?);
        let helper = Helper::default();
        let (tx, rx) = sync_channel(AHEAD);
        let h = helper.clone();
        std::thread::Builder::new().name("captare-video".into()).spawn(move || {
            let mut out = match h.run(cmd, "decoding a video") {
                Ok(Some(o)) => o,
                Ok(None) => return,
                Err(e) => return log::error!("decoding a video: {e:#}"),
            };
            let (w, height) = size;
            let len = w as usize * height as usize * 4;
            for n in 0u64.. {
                let mut buf = vec![0u8; len];
                if h.stopped() || out.read_exact(&mut buf).is_err() {
                    break;
                }
                let Some(pixels) = RgbaImage::from_raw(w, height, buf) else { break };
                if tx.send(Picture { pixels, at: n as f64 / fps }).is_err() {
                    break;
                }
            }
            // At the end of the file the helper has ended too: collect it without hiding errors.
            if h.stopped() {
                h.stop();
            } else {
                h.finish();
            }
        })?;
        Ok(Pictures { helper, rx })
    }

    /// The pictures of an animated image, over and over.
    pub fn animation(input: &Path, limits: Limits) -> Pictures {
        let helper = Helper::default();
        let (tx, rx) = sync_channel(AHEAD);
        let (h, input) = (helper.clone(), input.to_path_buf());
        let started = std::thread::Builder::new().name("captare-animation".into()).spawn(move || {
            let mut at = 0.0;
            loop {
                let begun = at;
                let frames = match frames(&input, &limits) {
                    Ok(Some((frames, _))) => frames,
                    Ok(None) => return,
                    Err(e) => return log::warn!("playing {}: {e:#}", input.display()),
                };
                for f in frames {
                    let f = match f {
                        Ok(f) => f,
                        // Cut off or damaged: play what can be read.
                        Err(e) => {
                            log::debug!("playing {}: {e}", input.display());
                            break;
                        }
                    };
                    let (n, d) = f.delay().numer_denom_ms();
                    let mut pixels = f.into_buffer();
                    for p in pixels.pixels_mut() {
                        p.0.swap(0, 2);
                    }
                    if h.stopped() || tx.send(Picture { pixels, at }).is_err() {
                        return;
                    }
                    at += delay(n as f64 / d.max(1) as f64);
                }
                if at == begun {
                    return;
                }
            }
        });
        if let Err(e) = started {
            log::error!("playing an animation: {e}");
        }
        Pictures { helper, rx }
    }
}

/// The last picture of video `input` before second `before`, from where on it has none.
pub fn last_picture(helper: &Path, input: &Path, before: f64, size: (u32, u32), fps: f64) -> Result<Option<RgbaImage>> {
    let mut back = 1.0;
    loop {
        let from = (before - back).max(0.0);
        if let Some(p) = Pictures::video(helper, input, from, size, fps)?.rx.iter().last() {
            return Ok(Some(p.pixels));
        }
        if from <= 0.0 {
            return Ok(None);
        }
        back *= 4.0;
    }
}

impl Drop for Pictures {
    fn drop(&mut self) {
        self.helper.stop();
    }
}

/// How long a picture of an animation stays, in seconds. Like browsers: a delay of 10 ms or
/// less means "unset" and counts as 100 ms.
fn delay(ms: f64) -> f64 {
    if ms <= 10.0 { 0.1 } else { ms / 1000.0 }
}

type Frames = image::Frames<'static>;

/// The pictures of `input` and their size; `None` for a still image.
fn frames(input: &Path, limits: &Limits) -> Result<Option<(Frames, (u32, u32))>> {
    let reader = image::ImageReader::open(input)?.with_guessed_format()?;
    let format = reader.format();
    let file = reader.into_inner();
    fn ready<D: ImageDecoder>(d: &mut D, limits: &Limits) -> Result<(u32, u32)> {
        // Checks the size in the header before anything is decoded.
        d.set_limits(limits.clone())?;
        Ok(d.dimensions())
    }
    Ok(match format {
        Some(ImageFormat::Gif) => {
            let mut d = image::codecs::gif::GifDecoder::new(file)?;
            let size = ready(&mut d, limits)?;
            Some((d.into_frames(), size))
        }
        Some(ImageFormat::WebP) => {
            let mut d = image::codecs::webp::WebPDecoder::new(file)?;
            let size = ready(&mut d, limits)?;
            d.has_animation().then(|| (d.into_frames(), size))
        }
        Some(ImageFormat::Png) => {
            let mut d = image::codecs::png::PngDecoder::with_limits(file, limits.clone())?;
            let size = ready(&mut d, limits)?;
            if d.is_apng()? { Some((d.apng()?.into_frames(), size)) } else { None }
        }
        _ => None,
    })
}

/// The size of `input` when it is an animated image with more than one picture.
pub fn animation_size(input: &Path, limits: &Limits) -> Result<Option<(u32, u32)>> {
    let Some((mut frames, size)) = frames(input, limits)? else { return Ok(None) };
    Ok((frames.next().is_some_and(|f| f.is_ok()) && frames.next().is_some_and(|f| f.is_ok())).then_some(size))
}

/// The sound of a video, playing on the default output from some second on. Dropping it
/// stops the sound.
pub struct Sound {
    helper: Helper,
    /// Tells the sound's thread to begin; dropped unused, it ends.
    begin: Option<Sender<()>>,
    /// Microseconds heard so far; 0 until something is.
    heard: Arc<AtomicU64>,
}

/// Whether [`Sound::heard`] is known on this system.
pub const KNOWS_HEARD: bool = cfg!(windows);

impl Sound {
    /// Get the sound of `input` from second `from` on ready; [`Sound::play`] lets it be
    /// heard. Starting the decoder and the output takes a while (some 200 ms).
    pub fn ready(program: &Path, input: &Path, from: f64) -> Result<Sound> {
        let (begin, begun) = channel();
        let (helper, heard) = (Helper::default(), Arc::new(AtomicU64::new(0)));
        let args = input_args(input, from)?;
        let (h, n, program) = (helper.clone(), heard.clone(), program.to_path_buf());
        std::thread::Builder::new().name("captare-video-sound".into()).spawn(move || {
            // Debug builds only: the sound the output would play, written to a file (checks of
            // the player that make no noise).
            #[cfg(debug_assertions)]
            if let Some(file) = std::env::var_os("CAPTARE_TEST_SOUND_FILE") {
                let mut cmd = proc::tool_command(program);
                cmd.arg("sound").args(args);
                let r = (|| -> Result<()> {
                    if begun.recv().is_err() {
                        return Ok(());
                    }
                    let mut f = std::fs::File::create(&file)?;
                    if let Some(mut out) = h.run(cmd, "writing a video's sound")? {
                        std::io::copy(&mut out, &mut f)?;
                    }
                    Ok(())
                })();
                if let Err(e) = r {
                    log::warn!("the video's sound was not written: {e:#}");
                }
                h.stop();
                return;
            }
            if let Err(e) = output::play(&h, &n, program, args, &begun) {
                log::warn!("the video plays without sound: {e:#}");
            }
            h.stop();
        })?;
        Ok(Sound { helper, begin: Some(begin), heard })
    }

    /// Play it, unless it plays already.
    pub fn play(&mut self) {
        if let Some(b) = self.begin.take() {
            let _ = b.send(());
        }
    }

    /// How many seconds have been heard (only where [`KNOWS_HEARD`]).
    pub fn heard(&self) -> f64 {
        self.heard.load(Ordering::Relaxed) as f64 / 1e6
    }

    /// The sound has ended, or never started.
    pub fn ended(&self) -> bool {
        self.helper.stopped()
    }
}

impl Drop for Sound {
    fn drop(&mut self) {
        self.helper.stop();
    }
}

/// The helper plays the sound itself (GStreamer's sound output: PulseAudio, or PipeWire in
/// its place).
#[cfg(not(windows))]
mod output {
    use super::*;

    pub fn play(helper: &Helper, _heard: &AtomicU64, program: PathBuf, args: Vec<String>, begun: &Receiver<()>) -> Result<()> {
        // The helper would play right away.
        if begun.recv().is_err() {
            return Ok(());
        }
        let mut cmd = proc::tool_command(program);
        cmd.args(["sound", "--play", "1"]).args(args);
        if let Some(mut out) = helper.run(cmd, "playing a video's sound")? {
            // Ends when the helper does.
            let _ = std::io::copy(&mut out, &mut std::io::sink());
        }
        Ok(())
    }
}

/// The helper decodes (48 kHz stereo s16le), Windows' wave output plays.
#[cfg(windows)]
mod output {
    use super::*;
    use std::time::Duration;
    use windows::Win32::Media::Audio::*;
    use windows::Win32::Media::{MMTIME, TIME_SAMPLES};
    use windows::core::PSTR;

    const RATE: u32 = 48_000;
    /// Two channels of 16 bits.
    const ALIGN: u32 = 4;
    /// 40 ms.
    const CHUNK: usize = (RATE * ALIGN / 25) as usize;
    const CHUNKS: usize = 5;
    const HEADER: u32 = std::mem::size_of::<WAVEHDR>() as u32;

    /// An open output and the buffers it plays from.
    struct Device {
        out: HWAVEOUT,
        // Windows keeps the addresses of both while a buffer is queued: neither is ever
        // moved or resized, and `drop` takes them back before they go.
        headers: Box<[WAVEHDR]>,
        data: Vec<Box<[u8]>>,
    }

    impl Device {
        fn open() -> Result<Device> {
            let format = WAVEFORMATEX {
                wFormatTag: WAVE_FORMAT_PCM as u16,
                nChannels: 2,
                nSamplesPerSec: RATE,
                nAvgBytesPerSec: RATE * ALIGN,
                nBlockAlign: ALIGN as u16,
                wBitsPerSample: 16,
                cbSize: 0,
            };
            let mut out = HWAVEOUT::default();
            // SAFETY: both pointers are to values that outlive the call.
            let r = unsafe { waveOutOpen(Some(&mut out), WAVE_MAPPER, &format, None, None, CALLBACK_NULL) };
            if r != 0 {
                anyhow::bail!("no sound output (error {r})");
            }
            Ok(Device { out, headers: vec![WAVEHDR::default(); CHUNKS].into_boxed_slice(), data: (0..CHUNKS).map(|_| vec![0u8; CHUNK].into_boxed_slice()).collect() })
        }

        fn queued(&self, i: usize) -> bool {
            // SAFETY: a valid reference; Windows changes the flags from another thread.
            let flags = unsafe { std::ptr::read_volatile(&raw const self.headers[i].dwFlags) };
            flags & WHDR_INQUEUE != 0
        }

        /// Queue `chunk` in buffer `i`, which is free.
        fn write(&mut self, i: usize, chunk: &[u8]) -> Result<()> {
            let h = &raw mut self.headers[i];
            // SAFETY: the buffer isn't queued, and header and data stay where they are until
            // `drop` (see `Device`).
            unsafe {
                if (*h).dwFlags & WHDR_PREPARED != 0 {
                    waveOutUnprepareHeader(self.out, h, HEADER);
                }
                self.data[i][..chunk.len()].copy_from_slice(chunk);
                *h = WAVEHDR { lpData: PSTR(self.data[i].as_mut_ptr()), dwBufferLength: chunk.len() as u32, ..Default::default() };
                let mut r = waveOutPrepareHeader(self.out, h, HEADER);
                if r == 0 {
                    r = waveOutWrite(self.out, h, HEADER);
                }
                if r != 0 {
                    anyhow::bail!("the sound output failed (error {r})");
                }
            }
            Ok(())
        }

        fn heard(&self) -> Option<u64> {
            let mut t = MMTIME { wType: TIME_SAMPLES, ..Default::default() };
            // SAFETY: `t` outlives the call; `sample` is the field for TIME_SAMPLES.
            unsafe {
                (waveOutGetPosition(self.out, &mut t, std::mem::size_of::<MMTIME>() as u32) == 0 && t.wType == TIME_SAMPLES).then(|| t.u.sample as u64 * 1_000_000 / RATE as u64)
            }
        }
    }

    impl Drop for Device {
        fn drop(&mut self) {
            // SAFETY: the reset gives every buffer back before it is freed.
            unsafe {
                waveOutReset(self.out);
                for h in self.headers.iter_mut().filter(|h| h.dwFlags & WHDR_PREPARED != 0) {
                    waveOutUnprepareHeader(self.out, h, HEADER);
                }
                waveOutClose(self.out);
            }
        }
    }

    /// Read until `buf` is full or the sound ends; what was read, in whole samples.
    fn fill(out: &mut impl Read, buf: &mut [u8]) -> usize {
        let mut n = 0;
        while n < buf.len() {
            match out.read(&mut buf[n..]) {
                Ok(0) | Err(_) => break,
                Ok(r) => n += r,
            }
        }
        n - n % ALIGN as usize
    }

    pub fn play(helper: &Helper, heard: &AtomicU64, program: PathBuf, args: Vec<String>, begun: &Receiver<()>) -> Result<()> {
        let mut cmd = proc::tool_command(program);
        cmd.arg("sound").args(args);
        let Some(mut out) = helper.run(cmd, "decoding a video's sound")? else { return Ok(()) };
        // Opening takes about as long as the decoder needs to start.
        let mut dev = Device::open()?;
        let mut buf = vec![0u8; CHUNK];
        let mut n = fill(&mut out, &mut buf);
        if n == 0 {
            return Ok(());
        }
        if begun.recv().is_err() {
            return Ok(());
        }
        let wait = |dev: &Device, i: usize| {
            while dev.queued(i) && !helper.stopped() {
                if let Some(h) = dev.heard() {
                    heard.store(h, Ordering::Relaxed);
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        let mut i = 0;
        while n > 0 && !helper.stopped() {
            wait(&dev, i);
            if helper.stopped() {
                break;
            }
            dev.write(i, &buf[..n])?;
            i = (i + 1) % CHUNKS;
            n = fill(&mut out, &mut buf);
        }
        // Let the rest be heard.
        for i in 0..CHUNKS {
            wait(&dev, i);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;
    use std::time::Duration;

    fn gif(dir: &Path, n: u32) -> PathBuf {
        use image::codecs::gif::{GifEncoder, Repeat};
        let p = dir.join(format!("{n}.gif"));
        let mut e = GifEncoder::new(File::create(&p).unwrap());
        e.set_repeat(Repeat::Infinite).unwrap();
        for i in 0..n {
            let img = RgbaImage::from_pixel(8, 6, image::Rgba([250, (i * 60) as u8, 0, 255]));
            e.encode_frame(image::Frame::from_parts(img, 0, 0, image::Delay::from_numer_denom_ms(50, 1))).unwrap();
        }
        p
    }

    #[test]
    fn animations_repeat_with_their_own_timing() {
        let t = tempfile::tempdir().unwrap();
        let p = gif(t.path(), 3);
        assert_eq!(animation_size(&p, &Limits::default()).unwrap(), Some((8, 6)));
        let a = Pictures::animation(&p, Limits::default());
        let got: Vec<Picture> = (0..7).map(|_| a.rx.recv_timeout(Duration::from_secs(10)).unwrap()).collect();
        for (i, f) in got.iter().enumerate() {
            assert!((f.at - i as f64 * 0.05).abs() < 1e-6, "{i}: {}", f.at);
        }
        // BGRA, and the fourth picture is the first again.
        let px = |i: usize| got[i].pixels.get_pixel(0, 0).0;
        assert!(px(0)[2] > 240 && px(0)[0] < 10, "{:?}", px(0));
        assert_eq!(px(0), px(3));
        assert_ne!(px(0), px(1));
    }

    #[test]
    fn still_images_are_not_played() {
        let t = tempfile::tempdir().unwrap();
        assert_eq!(animation_size(&gif(t.path(), 1), &Limits::default()).unwrap(), None);
        for name in ["a.png", "a.webp"] {
            let p = t.path().join(name);
            RgbaImage::new(4, 4).save(&p).unwrap();
            assert_eq!(animation_size(&p, &Limits::default()).unwrap(), None, "{name}");
        }
        // A size beyond the limits is refused before decoding.
        let mut small = Limits::default();
        small.max_image_width = Some(4);
        assert!(animation_size(&gif(t.path(), 2), &small).is_err());
        assert_eq!((delay(0.0), delay(10.0), delay(20.0)), (0.1, 0.1, 0.02));
    }

    #[test]
    fn sound_that_was_never_begun_ends_when_dropped() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("a.mp4");
        std::fs::write(&p, b"x").unwrap();
        // No such program: nothing is started, and nothing may be left waiting.
        let mut s = Sound::ready(&t.path().join("none"), &p, 0.0).unwrap();
        s.play();
        s.play();
        for _ in 0..500 {
            if s.ended() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(s.ended() && s.heard() == 0.0);
        let s = Sound::ready(&t.path().join("none"), &p, 0.0).unwrap();
        let helper = s.helper.clone();
        drop(s);
        assert!(helper.stopped());
    }

    #[test]
    fn names_are_never_options() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("-x.mp4");
        assert!(video_args(&p, 0.0, (2, 2), 1.0).is_err(), "not there");
        std::fs::write(&p, b"x").unwrap();
        let a = video_args(&p, 1.5, (320, 180), 25.0).unwrap();
        let abs = std::path::absolute(&p).unwrap().display().to_string();
        assert_eq!(a, ["pictures", "--size", "320x180", "--fps", "25.0000", "--from", "1.500", "--", abs.as_str()]);
    }

    #[test]
    fn videos_come_as_pictures_from_any_second() {
        // The clip is made by a reference ffmpeg, the pictures come from Captare's helper.
        let (Some(ffmpeg), Ok(helper)) = (std::env::var_os("CAPTARE_REF_FFMPEG").map(PathBuf::from), captare_core::programs::media()) else { return };
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("clip.mp4");
        let st = Command::new(&ffmpeg).args(["-loglevel", "error", "-y", "-f", "lavfi", "-i", "testsrc=duration=2:size=160x120:rate=10", "-pix_fmt", "yuv420p"]).arg(&p).status().unwrap();
        assert!(st.success());
        let v = Pictures::video(&helper, &p, 1.0, (80, 60), 10.0).unwrap();
        let mut n = 0;
        while let Ok(f) = v.rx.recv_timeout(Duration::from_secs(20)) {
            assert_eq!(f.pixels.dimensions(), (80, 60));
            assert!((f.at - n as f64 / 10.0).abs() < 1e-6);
            n += 1;
        }
        assert!((8..=12).contains(&n), "{n} pictures");
        // Behind the last picture there is none; the one before is found, also from far behind.
        assert!(Pictures::video(&helper, &p, 3.0, (80, 60), 10.0).unwrap().rx.iter().next().is_none());
        let all: Vec<_> = Pictures::video(&helper, &p, 0.0, (80, 60), 10.0).unwrap().rx.iter().collect();
        for before in [2.0, 9.0] {
            assert_eq!(last_picture(&helper, &p, before, (80, 60), 10.0).unwrap().as_ref(), all.last().map(|l| &l.pixels), "{before}");
        }
        // Dropped in the middle: the process is gone, nothing hangs.
        let v = Pictures::video(&helper, &p, 0.0, (80, 60), 10.0).unwrap();
        v.rx.recv_timeout(Duration::from_secs(20)).unwrap();
        let helper = v.helper.clone();
        drop(v);
        assert!(helper.stopped() && helper.0.child.lock().unwrap().is_none());
    }

    #[test]
    fn helper_error_survives_finish_and_stop_sets_cancelled() {
        let h = Helper::default();
        h.set_error("decoder failed".into());
        h.finish();
        assert!(h.stopped() && !h.cancelled());
        assert_eq!(h.error().as_deref(), Some("decoder failed"));
        h.stop();
        assert!(h.cancelled());
    }
}
