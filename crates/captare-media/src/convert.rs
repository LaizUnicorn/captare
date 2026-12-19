//! Captare's video/audio converter, as its ffmpeg command did it
//! (`captare-tools/src/video.rs` `build_convert_args`):
//!
//! `[-ss S] -i IN [-t E-S] [-vf fps=F,scale=W:-2:flags=lanczos | scale=trunc(iw/2)*2:trunc(ih/2)*2]`
//! then, per preset:
//!
//! * MP4 H.264 / H.265: `-c:v libx264|libx265 -preset medium -crf Q -pix_fmt yuv420p
//!   [-tag:v hvc1] -c:a aac -b:a 160k -movflags +faststart`;
//! * WebM VP9: `-c:v libvpx-vp9 -b:v 0 -row-mt 1 -deadline good -cpu-used 2 -crf min(Q+8,63)
//!   -pix_fmt yuv420p -c:a libopus -b:a 128k`; WebM AV1: `-c:v libsvtav1 -preset 8
//!   -crf min(Q+10,63)` with the same sound;
//! * GIF: `split; palettegen=stats_mode=diff; paletteuse=dither=bayer:bayer_scale=5:
//!   diff_mode=rectangle -an -loop 0`; WebP: `-c:v libwebp_anim -loop 0 -q:v (100-Q*1.4)`;
//!   APNG: `-plays 0`;
//! * MP3: `libmp3lame -q:a 2`; Opus: `libopus -b:a 128k -f opus` (Ogg); WAV: `pcm_s16le`.
//!
//! The pictures go as ffmpeg sends them: the input timestamp offset and accurate seek
//! (fftools/ffmpeg_demux.c: `-ss` moves the start to 0, a `trim` drops what comes before it),
//! autorotate, vf_fps, the output `trim` of `-t` (libavfilter/trim.c), swscale, then the
//! variable-rate sync of fftools/ffmpeg_filter.c (`video_sync_process`, VSYNC_VFR: every
//! output format here is AVFMT_VARIABLE_FPS) in the time base `1/frame rate`
//! (`choose_out_timebase`). The sound: accurate seek to the sample (atrim), swresample to
//! the nearest rate and the channel layout the encoder takes (as libavfilter's format
//! negotiation picks them), the `-t` atrim, the encoder, the muxer.
//!
//! Inputs are decoded by the system ([`crate::decode::Reader`]: Media Foundation /
//! GStreamer), animated GIF / WebP / APNG with the `image` crate, timed as FFmpeg's gif,
//! webp_anim and apng demuxers time them. GIF's two passes (palettegen, then paletteuse) read
//! the input twice instead of keeping every picture in memory as ffmpeg's `split` does; the
//! first pass ignores `-t`, which trims the filter_complex's output (palettegen saw every
//! picture to the end of the input). The sample aspect ratio (container over H.264 VUI,
//! through autorotate and vf_scale) and the decoder's chroma siting / range reach the
//! encoders and muxers as ffmpeg_enc.c hands them on.
//!
//! Rust port of FFmpeg (LGPL-2.1-or-later), see NOTICE.

use std::collections::{HashMap, VecDeque};
use std::fs::File;
use std::io::{BufReader, BufWriter, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Context, Result, bail};

use crate::audio::aac::AacEncoder;
use crate::colour::ColourTags;
use crate::audio::resample::Resampler;
use crate::decode::{AudioInfo, Picture, Pixels, Reader, UndecodableSound, UndecodableVideo, VideoInfo};
use crate::demux::shown::Pictures;
use crate::filter::fps::Fps;
use crate::filter::scale::{ChromaLoc, Filter, ScaleOptions, Scaler, scaled_size};
use crate::mux::mkv::{BlockExtra, MkvOptions, MkvTrackOptions, MkvVideoProps, MkvWriter};
use crate::mux::mp3::{MpaHeader, Mp3Writer};
use crate::mux::mp4::{Mp4Options, Mp4TrackOptions, Mp4Writer, PacketExtra};
use crate::mux::ogg::OggOpusWriter;
use crate::mux::wav::{WavOptions, WavWriter};
use crate::play::{autorotate, StreamColour, stream_facts, to_pts};
use crate::types::{Codec, Packet, PixelFormat, Rational, Track, TrackKind, VideoFrame, annexb_to_lengths, rescale_q};

/// The output formats, Captare's `ConvertPreset`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Preset {
    Mp4H264,
    Mp4H265,
    WebmVp9,
    WebmAv1,
    Gif,
    Webp,
    Apng,
    Mp3,
    Opus,
    Wav,
}

impl Preset {
    pub const ALL: [Preset; 10] = [Preset::Mp4H264, Preset::Mp4H265, Preset::WebmVp9, Preset::WebmAv1, Preset::Gif, Preset::Webp, Preset::Apng, Preset::Mp3, Preset::Opus, Preset::Wav];

    /// The command-line name (`mp4-h264`, `webm-vp9`, `gif`...).
    pub fn name(self) -> &'static str {
        match self {
            Preset::Mp4H264 => "mp4-h264",
            Preset::Mp4H265 => "mp4-h265",
            Preset::WebmVp9 => "webm-vp9",
            Preset::WebmAv1 => "webm-av1",
            Preset::Gif => "gif",
            Preset::Webp => "webp",
            Preset::Apng => "apng",
            Preset::Mp3 => "mp3",
            Preset::Opus => "opus",
            Preset::Wav => "wav",
        }
    }

    pub fn from_name(name: &str) -> Option<Preset> {
        Preset::ALL.into_iter().find(|p| p.name() == name)
    }

    fn video(self) -> bool {
        !matches!(self, Preset::Mp3 | Preset::Opus | Preset::Wav)
    }

    /// Takes sound (the MP4 / WebM presets and the sound-only ones).
    fn audio(self) -> bool {
        !matches!(self, Preset::Gif | Preset::Webp | Preset::Apng)
    }

    /// yuv420p encoders: width and height kept even.
    fn even(self) -> bool {
        matches!(self, Preset::Mp4H264 | Preset::Mp4H265 | Preset::WebmVp9 | Preset::WebmAv1)
    }
}

/// What to make, as Captare's `ConvertOptions` (without the VA-API switch: encoding is
/// always in software).
#[derive(Debug, Clone, PartialEq)]
pub struct Options {
    pub preset: Preset,
    /// CRF-like quality, 0 (best) - 51 (worst).
    pub quality: u32,
    /// `fps=F` (1-240; else ignored, as Captare did).
    pub fps: Option<u32>,
    /// `scale=W:-2` (16-16384; else ignored).
    pub width: Option<u32>,
    /// Seconds (`-ss`, used when above 0).
    pub start: Option<f64>,
    /// Seconds; `-t end-start` when after the start.
    pub end: Option<f64>,
}

impl Options {
    pub fn new(preset: Preset) -> Options {
        Options { preset, quality: 23, fps: None, width: None, start: None, end: None }
    }
}

/// Convert `input` to `output`. `progress` gets the seconds of output done so far. On an
/// error or when `cancel` is set the output is removed.
pub fn convert(input: &Path, output: &Path, opts: &Options, progress: &mut dyn FnMut(f64), cancel: &AtomicBool) -> Result<()> {
    if !input.is_file() {
        bail!("{} does not exist", input.display());
    }
    // (What FFmpeg leaves of a recording cut after its last key frame.)
    if input.metadata()?.len() == 0 {
        bail!("no {} in the chosen part of {}: the file is empty", if opts.preset.video() { "pictures" } else { "sound" }, input.display());
    }
    let parent = output.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    if !parent.is_dir() {
        bail!("output directory {} does not exist", parent.display());
    }
    if output.canonicalize().ok().is_some_and(|o| input.canonicalize().ok() == Some(o)) {
        bail!("output must differ from input");
    }
    let result = run(input, output, opts, progress, cancel);
    if result.is_err() {
        let _ = std::fs::remove_file(output);
    }
    result
}

/// Captare's options as its ffmpeg command line wrote them (`{:.3}` seconds, read back by
/// ffmpeg to the microsecond).
#[derive(Debug, Clone, Copy)]
struct Plan {
    preset: Preset,
    q: u32,
    fps: Option<u32>,
    width: Option<u32>,
    /// `-ss`, microseconds.
    start_us: Option<i64>,
    /// `-t`, microseconds.
    duration_us: Option<i64>,
}

fn micros(secs: f64) -> i64 {
    // "{:.3}" then av_parse_time: whole milliseconds.
    format!("{secs:.3}").parse::<f64>().map(|s| (s * 1e6).round() as i64).unwrap_or(0)
}

impl Plan {
    fn new(o: &Options) -> Plan {
        let start = o.start.filter(|s| *s > 0.0);
        let duration = o.end.and_then(|e| {
            let s = o.start.unwrap_or(0.0).max(0.0);
            (e > s).then(|| micros(e - s))
        });
        Plan {
            preset: o.preset,
            q: o.quality.min(51),
            fps: o.fps.filter(|f| *f > 0 && *f <= 240),
            width: o.width.filter(|w| *w >= 16 && *w <= 16384),
            start_us: start.map(micros),
            duration_us: duration.filter(|d| *d > 0),
        }
    }
}

fn cancelled(cancel: &AtomicBool) -> Result<()> {
    if cancel.load(Ordering::Relaxed) {
        bail!("cancelled");
    }
    Ok(())
}

// ------------------------------------------------------------------------------------------
// Input timing

/// `AVFormatContext.start_time`: the earliest first timestamp of the streams, in
/// microseconds (0 when our demuxers don't read the file). Sound packets before 0 count as 0:
/// FFmpeg's demuxers trim that priming (edit list, codec delay) and start the stream at 0.
pub(crate) fn container_start(path: &Path) -> i64 {
    let Ok(Some(mut d)) = crate::demux::any::Demuxer::open(path) else { return 0 };
    let n = d.tracks().len();
    let mut first: Vec<Option<i64>> = d.tracks().iter().enumerate().map(|(i, t)| Some(rescale_q(d.start_time(i)?, t.time_base, Rational::new(1, 1_000_000)))).collect();
    let known: Vec<bool> = first.iter().map(Option::is_some).collect();
    for _ in 0..256 {
        if known.iter().all(|k| *k) {
            break;
        }
        match d.next() {
            Ok(Some((p, _))) if p.track < n && !known[p.track] => {
                let t = &d.tracks()[p.track];
                let mut pts = p.pts;
                if let TrackKind::Audio { sample_rate, .. } = t.kind {
                    // Encoder priming before 0 (an edit list's or Matroska's codec delay) is
                    // not where the stream starts for FFmpeg.
                    let rate = if t.codec == Codec::Opus { 48000 } else { sample_rate.max(1) };
                    pts = (pts + rescale_q(d.start_padding(p.track).unwrap_or(0) as i64, Rational::new(1, rate as i64), t.time_base)).max(0);
                }
                let us = rescale_q(pts, t.time_base, Rational::new(1, 1_000_000));
                // Of the first in the file, though one shown before it may follow, as in a cut
                // (demux.c `update_initial_timestamps`).
                first[p.track].get_or_insert(us);
            }
            Ok(Some(_)) => {}
            _ => break,
        }
    }
    let tracks = d.tracks();
    first.iter().enumerate().filter(|(i, _)| tracks[*i].is_video() || tracks[*i].is_audio()).filter_map(|(_, f)| *f).min().unwrap_or(0)
}

/// ffmpeg's `ts_offset` (`-(start + container start)`, microseconds) and where to seek.
#[derive(Debug, Clone, Copy)]
struct Timing {
    offset_us: i64,
    seek: Option<f64>,
    trim_start: bool,
}

fn timing(path: &Path, plan: &Plan) -> Timing {
    let mut start_time = container_start(path);
    // `start_time_effective` (ffmpeg_demux.c): in MPEG streams the times count from the first
    // stream that is used. (With `-ss` too, but then the place asked for is another than the one
    // the player shows, which counts from the first of all.)
    if plan.start_us.is_none()
        && plan.preset.video() != plan.preset.audio()
        && let Some(s) = crate::demux::start::start(path)
        && let Some(first) = if plan.preset.video() { s.video } else { s.audio }
    {
        start_time = (first * 1e6).round() as i64;
    }
    let s = plan.start_us.unwrap_or(0);
    Timing { offset_us: -(s + start_time), seek: plan.start_us.map(|s| (s + start_time) as f64 / 1e6), trim_start: plan.start_us.is_some() }
}

/// av_guess_frame_rate as it comes out for ordinary files: the nominal rate snapped to the
/// standard rates `ff_rfps_calculate` tries (multiples of 1/12 and the NTSC 1001 ones).
pub(crate) fn snap_rate(r: Rational) -> Rational {
    let x = r.as_f64();
    if !(x.is_finite() && x > 0.0) {
        return Rational::new(25, 1);
    }
    for num in [24_000, 30_000, 48_000, 60_000, 120_000] {
        let c = num as f64 / 1001.0;
        if (x - c).abs() < c * 5e-4 {
            return Rational::new(num, 1001);
        }
    }
    let twelfths = (x * 12.0).round();
    if twelfths >= 1.0 && (x - twelfths / 12.0).abs() < x * 5e-4 {
        return reduce(twelfths as i64, 12);
    }
    reduce(r.num, r.den)
}

fn reduce(num: i64, den: i64) -> Rational {
    fn gcd(a: i64, b: i64) -> i64 {
        if b == 0 { a.abs().max(1) } else { gcd(b, a % b) }
    }
    let g = gcd(num, den);
    Rational::new(num / g, den / g)
}

// ------------------------------------------------------------------------------------------
// Pictures in

/// A decoded picture: yuv420p (system decoders) or BGRA (animated images), its pts (after
/// the input offset) in the source time base.
struct InPicture {
    pic: VideoFrame,
    pts: i64,
    /// See [`crate::decode::Picture`].
    interlaced: Option<bool>,
    /// When the file shows it.
    time: f64,
}

#[allow(clippy::large_enum_variant)] // one per conversion
enum Source {
    System(SystemSource),
    Image(ImageSource),
}

struct SystemSource {
    path: std::path::PathBuf,
    r: Reader,
    v: VideoInfo,
    /// The size the container gives (odd sizes too), when known.
    size: Option<(u32, u32)>,
    turn: u32,
    tb: Rational,
    offset: i64,
    /// The first picture is not before the start, whatever its time.
    first_is_start: bool,
    /// What the file says of each picture, when it has that (MP4, MOV).
    stored: Option<Pictures>,
    /// How long a picture lasts in an AVI, in `tb`.
    tick: Option<i64>,
}

struct ImageSource {
    frames: image::Frames<'static>,
    tb: Rational,
    next_pts: i64,
    offset: i64,
    /// GIF: delays under 2 cs become 10 cs (the gif demuxer's min_delay / default_delay).
    gif: bool,
}

/// The facts of the picture stream the filters need.
struct SourceInfo {
    tb: Rational,
    rate: Rational,
    colour: Option<StreamColour>,
    /// Primaries and transfer of the decoded pictures.
    tags: ColourTags,
    /// The duration of a picture whose length is not otherwise known.
    default_duration: i64,
    /// The last picture lasts that long, not as long as the one before it: in an MPEG stream FFmpeg
    /// gives each packet one picture's length (`compute_frame_duration`) and the decoder prefers
    /// it (ffmpeg_dec.c `video_duration_estimate`).
    last_is_one: bool,
    /// The decoded pictures' sample aspect ratio (after autorotate), 0/1 = unknown.
    sar: Rational,
}

// ------------------------------------------------------------------------------------------
// Sample aspect ratio

/// What FFmpeg puts on the decoded pictures of `path` as their sample aspect ratio: the
/// container's (mov `pasp`, Matroska's display size, the GIF screen aspect byte, PNG `pHYs`)
/// overriding the bitstream's (H.264 / HEVC VUI), 0/1 when neither says (fftools/ffmpeg_demux.c
/// `sar_override`, ffmpeg_dec.c); and the primaries / transfer the decoder leaves
/// ([`crate::colour::stream_tags`]).
fn input_facts(path: &Path) -> (Rational, ColourTags) {
    use std::io::Read;
    let unknown = (Rational::new(0, 1), ColourTags::UNSPECIFIED);
    let mut head = Vec::with_capacity(4096);
    if File::open(path).and_then(|f| f.take(4096).read_to_end(&mut head)).is_err() {
        return unknown;
    }
    if head.starts_with(b"GIF8") {
        // libavformat/gifdec.c: aspect byte n (non-zero) = (n + 15) / 64.
        return match head.get(12) {
            Some(&n) if n != 0 => (Rational::new(n as i64 + 15, 64), ColourTags::UNSPECIFIED),
            _ => unknown,
        };
    }
    if head.starts_with(b"\x89PNG\r\n\x1a\n") {
        // pngdec.c `decode_phys_chunk`: the two numbers as they are, whatever the unit.
        let mut at = 8;
        while at + 8 <= head.len() {
            let len = u32::from_be_bytes([head[at], head[at + 1], head[at + 2], head[at + 3]]) as usize;
            let kind = &head[at + 4..at + 8];
            if kind == b"IDAT" {
                break;
            }
            if kind == b"pHYs" && at + 16 <= head.len() {
                let n = u32::from_be_bytes([head[at + 8], head[at + 9], head[at + 10], head[at + 11]]) as i64;
                let d = u32::from_be_bytes([head[at + 12], head[at + 13], head[at + 14], head[at + 15]]) as i64;
                return if n > i32::MAX as i64 || d > i32::MAX as i64 { unknown } else { (Rational::new(n, d), ColourTags::UNSPECIFIED) };
            }
            at += 12 + len;
        }
        return unknown;
    }
    let Some(f) = crate::play::VideoFacts::read(path) else { return unknown };
    let tags = crate::colour::stream_tags(&f.track, f.key.as_deref(), f.tags);
    let sar = match f.sar.filter(|s| s.num > 0 && s.den > 0) {
        Some(s) => s,
        None => crate::colour::stream_sar(&f.track, f.key.as_deref()).map_or(unknown.0, |(n, d)| Rational::new(n as i64, d as i64)),
    };
    (sar, tags)
}

/// vf_transpose: a quarter turn swaps the sample aspect ratio.
fn turn_sar(sar: Rational, degrees: u32) -> Rational {
    if sar.num != 0 && (degrees == 90 || degrees == 270) { Rational::new(sar.den, sar.num) } else { sar }
}

/// An animated image: `Some(Ok(...))` for GIF / animated WebP / APNG, `Some(Err)` for a still
/// image, `None` for anything else.
fn open_image(path: &Path, offset_us: i64) -> Option<Result<(ImageSource, Rational)>> {
    use image::{AnimationDecoder, ImageFormat};
    let reader = image::ImageReader::open(path).ok()?.with_guessed_format().ok()?;
    let format = reader.format()?;
    let file = BufReader::new(File::open(path).ok()?);
    let still = || Err(anyhow::anyhow!("{} is a still image, not a video", path.display()));
    let (frames, tb, gif): (image::Frames<'static>, Rational, bool) = match format {
        ImageFormat::Gif => match image::codecs::gif::GifDecoder::new(file) {
            Ok(d) => (d.into_frames(), Rational::new(1, 100), true),
            Err(e) => return Some(Err(e.into())),
        },
        ImageFormat::WebP => match image::codecs::webp::WebPDecoder::new(file) {
            Ok(d) if d.has_animation() => (d.into_frames(), Rational::new(1, 1000), false),
            Ok(_) => return Some(still()),
            Err(e) => return Some(Err(e.into())),
        },
        ImageFormat::Png => match image::codecs::png::PngDecoder::new(file) {
            Ok(d) => match d.is_apng() {
                Ok(true) => match d.apng() {
                    Ok(a) => (a.into_frames(), Rational::new(1, 100_000), false),
                    Err(e) => return Some(Err(e.into())),
                },
                _ => return Some(still()),
            },
            Err(e) => return Some(Err(e.into())),
        },
        _ => return Some(still()),
    };
    let src = ImageSource { frames, tb, next_pts: 0, offset: rescale_q(offset_us, Rational::new(1, 1_000_000), tb), gif };
    Some(Ok((src, tb)))
}

impl ImageSource {
    fn delay(&self, f: &image::Frame) -> i64 {
        let (n, d) = f.delay().numer_denom_ms();
        let ms = n as f64 / d.max(1) as f64;
        let ticks = (ms / 1000.0 * self.tb.den as f64 / self.tb.num as f64).round() as i64;
        if self.gif && ticks < 2 { 10 } else { ticks.max(0) }
    }

    fn next(&mut self) -> Result<Option<(InPicture, i64)>> {
        let Some(f) = self.frames.next() else { return Ok(None) };
        let f = f.context("decoding the animation")?;
        let dur = self.delay(&f);
        let buf = f.into_buffer();
        let (w, h) = buf.dimensions();
        let mut px = buf.into_raw();
        crate::filter::scale::bgra_to_rgba(&mut px);
        let pts = self.next_pts + self.offset;
        self.next_pts += dur;
        Ok(Some((InPicture { pic: VideoFrame::bgra(w, h, px, pts), pts, interlaced: None, time: 0.0 }, dur)))
    }
}

/// A decoded picture as FFmpeg's decoders give them; the system's NV12 as yuv420p of the
/// stream's size (odd sizes kept: chroma rounded up).
fn planar(v: &VideoInfo, size: Option<(u32, u32)>, p: Picture, pts: i64) -> Result<VideoFrame> {
    let data = match p.pixels {
        Pixels::Nv12(d) => d,
        Pixels::Planes(f) => return Ok(VideoFrame { pts, ..f }),
    };
    let (stride, ox, oy) = (v.stride as usize, v.offset_x as usize & !1, v.offset_y as usize & !1);
    let (cw, ch) = (v.coded_width as usize, v.coded_height as usize);
    let (mut w, mut h) = (v.width as usize, v.height as usize);
    if let Some((sw, sh)) = size {
        let (sw, sh) = (sw as usize, sh as usize);
        // The container's size when the decoder rounded it (MF keeps odd sizes even).
        if sw > 0 && sh > 0 && sw <= cw.saturating_sub(ox) && sh <= ch.saturating_sub(oy) && sw.abs_diff(w) <= 16 && sh.abs_diff(h) <= 16 {
            (w, h) = (sw, sh);
        }
    }
    let (uw, uh) = (w.div_ceil(2), h.div_ceil(2));
    let uv_at = stride * ch;
    if w == 0 || h == 0 || data.len() < uv_at + stride * (oy / 2 + uh) || ox + uw * 2 > stride {
        bail!("a picture smaller than its stream says");
    }
    let mut y = Vec::with_capacity(w * h);
    for r in 0..h {
        let s = (oy + r) * stride + ox;
        y.extend_from_slice(&data[s..s + w]);
    }
    let (mut u, mut vv) = (Vec::with_capacity(uw * uh), Vec::with_capacity(uw * uh));
    for r in 0..uh {
        let s = uv_at + (oy / 2 + r) * stride + ox;
        for c in data[s..s + uw * 2].as_chunks::<2>().0 {
            u.push(c[0]);
            vv.push(c[1]);
        }
    }
    Ok(VideoFrame { format: PixelFormat::Yuv420p, width: w as u32, height: h as u32, planes: vec![y, u, vv], strides: vec![w, uw, uw], pts })
}

/// Whether an MP4's or Matroska's pictures are only announced, as after a cut behind the last one.
fn empty(path: &Path) -> bool {
    let Ok(Some(mut d)) = crate::demux::any::Demuxer::open(path) else { return false };
    let Some(track) = d.tracks().iter().position(|t| t.is_video()) else { return false };
    loop {
        match d.next() {
            Ok(Some((p, _))) if p.track == track => return false,
            Ok(Some(_)) => {}
            Ok(None) => return true,
            Err(_) => return false,
        }
    }
}

/// Opens the picture stream of `path`; `None` when it has none.
fn open_source(path: &Path, t: &Timing) -> Result<Option<(Source, SourceInfo)>> {
    if let Some(img) = open_image(path, t.offset_us) {
        let (src, tb) = img?;
        // The rate of the first picture (the demuxer guesses from the first ones).
        let mut probe = open_image(path, 0).context("reopening the animation")??.0;
        let rate = match probe.next()? {
            Some((_, d)) if d > 0 => reduce(tb.den, d * tb.num),
            _ => Rational::new(10, 1),
        };
        let default_duration = rescale_q(1, rate.inv(), tb).max(1);
        return Ok(Some((Source::Image(src), SourceInfo { tb, rate, colour: None, tags: ColourTags::UNSPECIFIED, default_duration, last_is_one: false, sar: input_facts(path).0 })));
    }
    let mut r = match Reader::open(path, true, false) {
        Ok(r) => r,
        // FFmpeg writes a file with only the sound then.
        Err(_) if crate::demux::es::keyless(path) || empty(path) => bail!("no pictures in the chosen part of {}", path.display()),
        Err(e) => {
            // Pictures nothing here decodes are not left out without a word. (Unless there are none
            // at all, though the file says there is video: then no decoder was asked.)
            if e.is::<UndecodableVideo>() {
                if crate::demux::es::pictureless(path) {
                    bail!("no pictures in the chosen part of {}", path.display());
                }
                return Err(e);
            }
            // (GStreamer says it can't decode a stream that says it has pictures and has none,
            // where Windows' reader finds their codec and none decodes them: the same as there.)
            #[cfg(target_os = "linux")]
            if crate::demux::es::pictureless(path) && crate::demux::es::declares_video(path) {
                bail!("no pictures in the chosen part of {}", path.display());
            }
            // A sound-only file is fine for the formats with sound.
            log::debug!("{}: no pictures: {e:#}", path.display());
            return match Reader::open(path, false, true) {
                Ok(r) if r.audio.is_some() => Ok(None),
                Err(s) if s.is::<UndecodableSound>() => Err(s),
                _ => Err(e),
            };
        }
    };
    let Some(v) = r.video.clone() else {
        if crate::demux::es::keyless(path) {
            bail!("no pictures in the chosen part of {}", path.display());
        }
        log::debug!("{}: the system decoder gives no pictures", path.display());
        return Ok(None);
    };
    let (tb, colour, turn) = stream_facts(path);
    let track = crate::demux::any::Demuxer::open(path).ok().flatten().and_then(|d| {
        let i = d.tracks().iter().position(|t| t.is_video())?;
        // Matroska's DefaultDuration is the rate as it is (matroskadec sets `r_frame_rate`, and
        // then nothing guesses another).
        let kept = match d.tracks()[i].kind {
            TrackKind::Video { frame_rate: Some(r), .. } if d.is_matroska() && r.num > 0 && r.den > 0 && r.num < r.den.saturating_mul(1000) => Some(r),
            _ => None,
        };
        Some((d.tracks()[i].kind.clone(), d.guessed_rate(i).or(kept)))
    });
    let (size, rate, guessed) = match track {
        Some((TrackKind::Video { width, height, frame_rate }, guessed)) => (Some((width, height)), frame_rate, guessed),
        _ => (None, None, None),
    };
    let rate = guessed.unwrap_or_else(|| snap_rate(rate.or(v.fps.map(|(a, b)| Rational::new(a as i64, b.max(1) as i64))).unwrap_or(Rational::new(25, 1))));
    if let Some(s) = t.seek {
        r.seek(s)?;
    }
    let offset = match t.seek {
        // (`-ss` becomes a whole number of an AVI's ticks.)
        Some(_) => to_pts(crate::demux::es::on_avi_tick(path, t.offset_us as f64 / 1e6), tb),
        None => rescale_q(t.offset_us, Rational::new(1, 1_000_000), tb),
    };
    let default_duration = rescale_q(1, rate.inv(), tb).max(1);
    let (sar, tags) = input_facts(path);
    let last_is_one = matches!(crate::demux::es::Frames::open_video(path), Ok(Some(f)) if f.mpeg_stream());
    let info = SourceInfo { tb, rate, colour: Some(colour), tags, default_duration, last_is_one, sar: turn_sar(sar, turn) };
    // A picture of an AVI lasts one tick for FFmpeg (demux.c `compute_frame_duration`), even where
    // the next is further away.
    let tick = crate::demux::es::avi_tick(path).map(|t| to_pts(crate::demux::mpeg_video::picture_lasts(t, rate.inv().as_f64()), tb).max(1));
    Ok(Some((Source::System(SystemSource { path: path.to_path_buf(), r, v, size, turn, tb, offset, first_is_start: false, stored: Pictures::open(path), tick }), info)))
}

impl Source {
    /// The next picture and its own duration, when the file has one.
    fn next(&mut self) -> Result<Option<(InPicture, Option<i64>)>> {
        match self {
            Source::System(s) => {
                let Some(p) = s.r.next_picture()? else { return Ok(None) };
                if let Some(now) = s.r.video.as_ref().filter(|now| **now != s.v) {
                    s.v = now.clone();
                }
                let pts = to_pts(p.time, s.tb);
                let (pts, lasts) = s.stored.as_mut().map_or((pts, None), |k| k.next(pts));
                if std::mem::take(&mut s.first_is_start) {
                    s.offset = s.offset.max(-pts);
                }
                let pts = pts + s.offset;
                let (interlaced, time) = (p.interlaced, p.time);
                let pic = autorotate(planar(&s.v, s.size, p, pts)?, s.turn);
                Ok(Some((InPicture { pic, pts, interlaced, time }, lasts.or(s.tick))))
            }
            Source::Image(s) => Ok(s.next()?.map(|(p, d)| (p, Some(d)))),
        }
    }

    fn video_info(&self) -> Option<&VideoInfo> {
        match self {
            Source::System(s) => Some(&s.v),
            Source::Image(_) => None,
        }
    }
}

// ------------------------------------------------------------------------------------------
// Pictures through the filters

/// `video_sync_process` with VSYNC_VFR and `adjust_frame_pts_to_encoder_tb`
/// (fftools/ffmpeg_filter.c).
struct VfrSync {
    tb_out: Rational,
    next_pts: i64,
}

impl VfrSync {
    /// A filtered picture at `pts` lasting `duration` (both in `tb`): its output pts and
    /// duration in `tb_out`, `None` when dropped.
    fn push(&mut self, pts: i64, duration: i64, tb: Rational) -> Option<(i64, i64)> {
        let out = self.tb_out;
        let mut dur = duration as f64 * tb.as_f64() / out.as_f64();
        let log2 = 63 - (out.den.max(1) as u64).leading_zeros() as i64;
        let extra = (29 - log2).clamp(0, 16);
        let fine = Rational::new(out.num, out.den << extra);
        let mut sync = rescale_q(pts, tb, fine) as f64 / (1i64 << extra) as f64;
        if sync != sync.round_ties_even() {
            sync += sync.signum() / (1 << 17) as f64;
        }
        let delta0 = sync - self.next_pts as f64;
        let delta = delta0 + dur;
        if delta0 < 0.0 && delta > 0.0 {
            // "Clipping frame in rate conversion".
            sync = self.next_pts as f64;
            dur += delta0;
        }
        if delta <= -0.6 {
            return None;
        } else if delta > 0.6 {
            self.next_pts = sync.round_ties_even() as i64;
        }
        let p = self.next_pts;
        self.next_pts += 1;
        Some((p, dur.round_ties_even() as i64))
    }
}

/// A picture ready for the encoder: pts and duration in the output time base.
struct OutPicture {
    pic: VideoFrame,
    duration: i64,
    /// Its sample aspect ratio, 0/1 = unknown.
    sar: Rational,
    /// Left out of the file, its time being taken (only with [`VideoPipe::keep_left_out`]).
    left_out: bool,
}

/// The colour values the encoder is opened with (`enc_ctx->chroma_sample_location`,
/// `color_range`, `colorspace` from the first frame, ffmpeg_enc.c): what the decoder put on
/// the frames, which scaling between YUV formats keeps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct OutColour {
    /// `AVChromaLocation` (0 unspecified, 1 left...).
    chroma_loc: u8,
    full_range: Option<bool>,
    /// `AVColorSpace` (2 unspecified).
    matrix: u8,
    /// `AVColorPrimaries` / `AVColorTransferCharacteristic` (2 unspecified).
    primaries: u8,
    transfer: u8,
}

impl OutColour {
    const UNKNOWN: OutColour = OutColour { chroma_loc: 0, full_range: None, matrix: 2, primaries: 2, transfer: 2 };
}

/// x264.h `x264_colmatrix_names` / `x264_colorprim_names` / `x264_transfer_names`.
const X264_COLMATRIX: &[&str] =
    &["GBR", "bt709", "undef", "", "fcc", "bt470bg", "smpte170m", "smpte240m", "YCgCo", "bt2020nc", "bt2020c", "smpte2085", "chroma-derived-nc", "chroma-derived-c", "ICtCp"];
const X264_COLORPRIM: &[&str] = &["", "bt709", "undef", "", "bt470m", "bt470bg", "smpte170m", "smpte240m", "film", "bt2020", "smpte428", "smpte431", "smpte432"];
const X264_TRANSFER: &[&str] = &[
    "", "bt709", "undef", "", "bt470m", "bt470bg", "smpte170m", "smpte240m", "linear", "log100", "log316", "iec61966-2-4", "bt1361e", "iec61966-2-1", "bt2020-10", "bt2020-12", "smpte2084", "smpte428",
    "arib-std-b67",
];

/// What the encoder takes.
#[derive(Debug, Clone, Copy)]
struct Target {
    format: PixelFormat,
    even: bool,
    width: Option<u32>,
    /// BGRA computed as swscale's RGB24 output (APNG from video: no alpha, so rgb24).
    rgb24: bool,
}

/// The picture side of the filter graph: accurate-seek trim, vf_fps, the `-t` trim, scale /
/// format, the VFR sync.
struct VideoPipe {
    src: Source,
    info: SourceInfo,
    trim_start: bool,
    /// The picture waiting for the next one to know its duration.
    pending: Option<(InPicture, Option<i64>)>,
    last_step: i64,
    fps: Option<Fps<VideoFrame>>,
    /// Time base after vf_fps (the sink's).
    sink_tb: Rational,
    /// `-t` in `sink_tb`, and the first pts it counts from.
    trim_duration: Option<i64>,
    /// The same, in microseconds.
    duration_us: Option<i64>,
    first_pts: Option<i64>,
    target: Target,
    size: Option<(u32, u32)>,
    filter: Filter,
    scaler: Option<Scaler>,
    sync: VfrSync,
    /// The input has no more pictures (or `-t` ended it).
    ended: bool,
    fps_fed: bool,
    queue: VecDeque<OutPicture>,
    /// FFmpeg leaves pictures out behind the filters: a GIF's palette and dithering see them.
    keep_left_out: bool,
    /// End of the last picture out, seconds.
    time: f64,
    /// The first picture's sample aspect ratio (what the encoder is opened with).
    sar: Rational,
    /// Whether the first picture is made of two fields, the top one first or not.
    interlaced: Option<Option<bool>>,
}

impl VideoPipe {
    fn new(src: Source, info: SourceInfo, plan: &Plan, t: &Timing, target: Target) -> VideoPipe {
        let (fps, sink_tb, rate) = match plan.fps {
            Some(f) => {
                let rate = Rational::new(f as i64, 1);
                (Some(Fps::new(info.tb, rate)), rate.inv(), rate)
            }
            None => (None, info.tb, info.rate),
        };
        let trim_duration = plan.duration_us.map(|d| match &src {
            // (`-t` becomes a whole number of an AVI's ticks, like `-ss`.)
            Source::System(s) if plan.fps.is_none() => to_pts(crate::demux::es::on_avi_tick(&s.path, d as f64 / 1e6), sink_tb),
            _ => rescale_q(d, Rational::new(1, 1_000_000), sink_tb),
        });
        let filter = if target.width.is_some() { Filter::Lanczos } else { Filter::Bicubic };
        VideoPipe {
            src,
            info,
            trim_start: t.trim_start,
            pending: None,
            last_step: 0,
            fps,
            sink_tb,
            trim_duration,
            duration_us: plan.duration_us,
            first_pts: None,
            target,
            size: None,
            filter,
            scaler: None,
            sync: VfrSync { tb_out: rate.inv(), next_pts: 0 },
            ended: false,
            fps_fed: false,
            queue: VecDeque::new(),
            keep_left_out: false,
            time: 0.0,
            sar: Rational::new(0, 1),
            interlaced: None,
        }
    }

    fn tb_out(&self) -> Rational {
        self.sync.tb_out
    }

    /// The encoder's frame rate (`AVCodecContext.framerate`).
    fn rate(&self) -> Rational {
        self.sync.tb_out.inv()
    }

    fn done(&self) -> bool {
        self.ended && self.queue.is_empty()
    }

    /// Reads one picture and runs it through.
    fn pump(&mut self) -> Result<()> {
        if self.ended {
            return Ok(());
        }
        match self.src.next()? {
            Some(next) => {
                if let Some((p, own)) = self.pending.take() {
                    let d = own.unwrap_or_else(|| {
                        let step = next.0.pts - p.pts;
                        if step > 0 {
                            self.last_step = step;
                            step
                        } else if self.last_step > 0 {
                            self.last_step
                        } else {
                            self.info.default_duration
                        }
                    });
                    self.stage(p, d)?;
                }
                self.pending = Some(next);
            }
            None => {
                if let Some((p, own)) = self.pending.take() {
                    let d = own.unwrap_or(if self.last_step > 0 && !self.info.last_is_one { self.last_step } else { self.info.default_duration });
                    let end = p.pts + d;
                    self.stage(p, d)?;
                    if self.fps_fed
                        && let Some(f) = self.fps.as_mut()
                    {
                        for o in f.finish_frames(end) {
                            let pts = o.pts;
                            self.after_fps(o, pts, 1)?;
                        }
                    }
                }
                self.ended = true;
            }
        }
        Ok(())
    }

    fn stage(&mut self, p: InPicture, duration: i64) -> Result<()> {
        // Accurate seek: what is before the asked time was decoded only to get there.
        if self.trim_start && p.pts < 0 {
            return Ok(());
        }
        if self.interlaced.is_none() {
            self.interlaced = Some(match &self.src {
                Source::System(s) if p.interlaced.is_none() && matches!(s.v.codec.as_str(), "h264" | "hevc") => crate::fields::shown_at(&s.path, p.time, !self.trim_start),
                _ => p.interlaced,
            });
        }
        match self.fps.as_mut() {
            Some(f) => {
                self.fps_fed = true;
                let mut pic = p.pic;
                pic.pts = p.pts;
                for o in f.push_frame(pic) {
                    let pts = o.pts;
                    self.after_fps(o, pts, 1)?;
                }
            }
            None => self.after_fps(p.pic, p.pts, duration)?,
        }
        Ok(())
    }

    fn after_fps(&mut self, pic: VideoFrame, pts: i64, duration: i64) -> Result<()> {
        if self.ended {
            return Ok(());
        }
        if let Some(d) = self.trim_duration {
            let first = *self.first_pts.get_or_insert(pts);
            if pts - first >= d {
                self.ended = true;
                return Ok(());
            }
        }
        let Some((out_pts, out_dur)) = self.sync.push(pts, duration, self.sink_tb) else {
            if self.keep_left_out {
                let pic = self.scale(pic)?;
                self.queue.push_back(OutPicture { pic, duration: 0, sar: self.info.sar, left_out: true });
            }
            return Ok(());
        };
        // ffmpeg_enc.c `check_recording_time`: the time rounded for the encoder may reach the end.
        let tb = self.sync.tb_out;
        if self.duration_us.is_some_and(|d| out_pts as i128 * tb.num as i128 * 1_000_000 >= d as i128 * tb.den as i128) {
            self.ended = true;
            return Ok(());
        }
        let (iw, ih) = (pic.width as i64, pic.height as i64);
        let mut pic = self.scale(pic)?;
        pic.pts = out_pts;
        let mut sar = self.info.sar;
        if (self.target.width.is_some() || self.target.even) && sar.num != 0 {
            // vf_scale `scale_frame`: av_reduce(sar.num * oh * iw, sar.den * ow * ih, INT_MAX).
            let (n, d) = crate::demux::ebml::av_reduce(sar.num * pic.height as i64 * iw, sar.den * pic.width as i64 * ih, i32::MAX as i64);
            sar = Rational::new(n, d);
        }
        self.time = (out_pts + out_dur.max(1)) as f64 * self.sync.tb_out.as_f64();
        self.queue.push_back(OutPicture { pic, duration: out_dur, sar, left_out: false });
        Ok(())
    }

    /// The scale filter (`scale=W:-2:flags=lanczos` or the even-size one) and the format
    /// conversion, in one swscale pass as the negotiated graph runs it.
    fn scale(&mut self, pic: VideoFrame) -> Result<VideoFrame> {
        let size = *self.size.get_or_insert_with(|| {
            let (w, h) = (pic.width, pic.height);
            match self.target.width {
                Some(tw) => scaled_size(w, h, if self.target.even { (tw & !1) as i32 } else { tw as i32 }, -2),
                None if self.target.even => ((w / 2 * 2).max(2), (h / 2 * 2).max(2)),
                None => (w, h),
            }
        });
        if self.scaler.as_ref().is_none_or(|s| s.src_size() != (pic.width, pic.height) || s.src_format() != pic.format) {
            let opts = self.scale_options(pic.format);
            self.scaler = Some(Scaler::with_options(pic.width, pic.height, pic.format, size.0, size.1, self.target.format, self.filter, opts)?);
        }
        let s = self.scaler.as_ref().context("no scaler")?;
        if pic.format == self.target.format && s.src_size() == s.dst_size() {
            return Ok(pic);
        }
        s.run(&pic)
    }

    /// The colour values of the pictures out (see [`OutColour`]).
    fn out_colour(&self) -> OutColour {
        if self.target.format == PixelFormat::Bgra {
            return OutColour::UNKNOWN;
        }
        // Gray and RGB pictures (full range, without YUV's matrix) become ordinary YUV.
        if self.scaler.as_ref().is_some_and(|s| matches!(s.src_format(), PixelFormat::Bgra | PixelFormat::Gray { .. })) {
            let t = self.info.tags;
            return if self.info.colour.is_some() { OutColour { primaries: t.primaries, transfer: t.transfer, ..OutColour::UNKNOWN } } else { OutColour::UNKNOWN };
        }
        match (self.info.colour, self.src.video_info()) {
            (Some(StreamColour(Some(c))), _) => OutColour {
                chroma_loc: c.chroma_loc,
                full_range: c.full_range,
                matrix: c.matrix,
                primaries: self.info.tags.primaries,
                transfer: self.info.tags.transfer,
            },
            (Some(c), Some(v)) => {
                let o = c.scale_options(v);
                OutColour { chroma_loc: if o.src_chroma_loc == ChromaLoc::Left { 1 } else { 0 }, ..OutColour::UNKNOWN }
            }
            // RGB pictures (animated images) into YUV: nothing is tagged.
            _ => OutColour::UNKNOWN,
        }
    }

    fn scale_options(&self, src: PixelFormat) -> ScaleOptions {
        if src == PixelFormat::Bgra {
            return ScaleOptions::default();
        }
        let mut o = match (self.info.colour, self.src.video_info()) {
            (Some(c), Some(v)) => c.scale_options(v),
            _ => ScaleOptions::default(),
        };
        o.rgb24 = self.target.rgb24;
        if self.target.format != PixelFormat::Bgra {
            // YUV to YUV: the chroma siting stays (vf_scale negotiates the input's), and the
            // range is not converted (see the notes: full-range input is rare).
            o.dst_chroma_loc = o.src_chroma_loc;
            o.full_to_full = std::mem::take(&mut o.src_full_range);
        } else {
            o.dst_chroma_loc = ChromaLoc::Unspecified;
        }
        o
    }

    /// Pumps until a picture is ready or the input ends.
    fn first(&mut self, cancel: &AtomicBool) -> Result<()> {
        while self.queue.is_empty() && !self.ended {
            cancelled(cancel)?;
            self.pump()?;
        }
        Ok(())
    }
}

// ------------------------------------------------------------------------------------------
// Sound in

/// The sound side: accurate-seek atrim, swresample to the encoder's rate and layout, the
/// `-t` atrim (counted at the output rate, after the resampler, as in the negotiated graph).
struct AudioPipe {
    r: Reader,
    /// Read already, while opening.
    ahead: VecDeque<(Vec<f32>, f64)>,
    /// The output holds whole numbers: what is mixed into fewer channels is made quieter, so
    /// that nothing is cut off (swresample's maxval).
    int_out: bool,
    in_rate: u32,
    in_channels: usize,
    out_rate: u32,
    out_channels: usize,
    /// The output's channel positions when they are the input's (the decoder's layout,
    /// carried to the WAV header as ffmpeg does); 0 for the count's default layout.
    out_mask: u64,
    offset: f64,
    trim_start: bool,
    rs: Resampler,
    /// What `rs` takes.
    from: AudioInfo,
    /// How long the output may be (`-t`), in samples.
    len: Option<u64>,
    /// How many samples the encoder takes at once (0: as they come).
    frame: u64,
    /// Where the input's sound goes next when it follows on, seconds.
    expected: Option<f64>,
    /// Output samples from which the sound is moved, and by how many: the input's times jump
    /// there (a hole, or where clips were joined).
    jumps: Vec<(u64, i64)>,
    /// Where the first sample kept sits (seconds, after the offset).
    first_time: Option<f64>,
    written: u64,
    ended: bool,
    /// The sound track's time base (seconds per tick) as the demuxer gives it.
    tb: f64,
    /// Opus pre-skip, dropped from the first packet decoded after a seek (`avctx->delay` as
    /// libavcodec's skip_samples when the decoder opens, decode.c).
    preskip: usize,
    /// A seek was done and the first sound is still to come.
    after_seek: bool,
    /// Where the next samples are expected (fftools' `audio_ts_process`), seconds.
    next_time: Option<f64>,
}

/// The rate libavfilter's negotiation picks from an encoder's list: the closest.
fn nearest_rate(rate: u32, supported: &[u32]) -> u32 {
    if supported.is_empty() || supported.contains(&rate) {
        return rate;
    }
    *supported.iter().min_by_key(|r| (**r as i64 - rate as i64).abs()).unwrap_or(&rate)
}

impl AudioPipe {
    /// `None` when `path` has no sound.
    fn open(path: &Path, plan: &Plan, t: &Timing) -> Result<Option<AudioPipe>> {
        let mut r = match Reader::open(path, false, true) {
            Ok(r) => r,
            // Sound nothing here decodes is not left out without a word.
            Err(e) if e.is::<UndecodableSound>() => return Err(e),
            // Nor what only Windows could have read.
            #[cfg(windows)]
            Err(e) if e.is::<crate::win::mf::Unusable>() => return Err(e),
            Err(_) => return Ok(None),
        };
        if r.audio.is_none() {
            return Ok(None);
        }
        if !plan.preset.video() {
            r.no_pictures();
        }
        let mut ahead = VecDeque::new();
        if let Some(s) = t.seek {
            // A little early: the system decoders seek sound to the sample at or after the
            // time, FFmpeg's trim keeps the one the rounded offset names (it may be before).
            r.seek((s - 0.1).max(0.0))?;
            // The output takes its form from the sound there, not from the file's first.
            loop {
                let was = r.audio.clone();
                let Some((b, time)) = r.next_sound()? else { break };
                if r.audio != was {
                    ahead.clear();
                }
                let end = r.audio.as_ref().map_or(0.0, |a| time + (b.len() / a.channels.max(1) as usize) as f64 / a.sample_rate.max(1) as f64);
                ahead.push_back((b, time));
                if end > s {
                    break;
                }
            }
        }
        let Some(a) = r.audio.clone() else { return Ok(None) };
        let in_channels = a.channels.max(1) as usize;
        let (rates, max_ch): (&[u32], usize) = match plan.preset {
            Preset::Mp4H264 | Preset::Mp4H265 => (&[96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000, 7350], 8),
            Preset::WebmVp9 | Preset::WebmAv1 | Preset::Opus => (&[48000, 24000, 16000, 12000, 8000], 8),
            Preset::Mp3 => (&[44100, 48000, 32000, 22050, 24000, 16000, 11025, 12000, 8000], 2),
            _ => (&[], 64),
        };
        let out_rate = nearest_rate(a.sample_rate, rates);
        let out_channels = if in_channels <= max_ch { in_channels } else if max_ch >= 2 { 2 } else { bail!("{in_channels} sound channels are more than the format takes") };
        if in_channels > 8 && out_channels != in_channels {
            bail!("{in_channels} sound channels can't be mixed down");
        }
        // by the decoder's channel positions; float samples reach the encoders, so the mix
        // is not scaled (swresample's maxval INT_MAX)
        let rs = Resampler::mixing((a.sample_rate, in_channels, a.channel_mask), (out_rate, out_channels, 0), a.mix, false)?;
        let track = crate::demux::any::Demuxer::open(path).ok().flatten().and_then(|d| d.tracks().iter().find(|t| t.is_audio()).cloned());
        let tb = track.as_ref().map_or(1e-6, |t| t.time_base.as_f64()).clamp(1e-9, 1.0);
        // ts_offset is added to the packet timestamps in the stream's time base.
        let offset = (t.offset_us as f64 / 1e6 / tb).round() * tb;
        let preskip = match &track {
            Some(t) if t.codec == Codec::Opus && t.extradata.len() >= 12 => u16::from_le_bytes([t.extradata[10], t.extradata[11]]) as usize,
            _ => 0,
        };
        let frame = match plan.preset {
            Preset::Mp4H264 | Preset::Mp4H265 => crate::audio::aac::FRAME_SIZE as u64,
            Preset::WebmVp9 | Preset::WebmAv1 | Preset::Opus => out_rate as u64 / 50,
            Preset::Mp3 => if out_rate >= 32000 { 1152 } else { 576 },
            _ => 0,
        };
        let len = plan.duration_us.map(|d| rescale_q(d, Rational::new(1, 1_000_000), Rational::new(1, out_rate as i64)).max(0) as u64);
        let out_mask = if out_channels == in_channels && a.channel_mask.count_ones() as usize == in_channels { a.channel_mask } else { 0 };
        // libopusenc.c `libopus_check_vorbis_layout`: Opus takes only the Vorbis layout for
        // its channel count (FFmpeg then fails to open the encoder; ffmpeg had no layout to
        // convert to, since libopus lists none). An unknown order is taken as Vorbis's.
        if matches!(plan.preset, Preset::WebmVp9 | Preset::WebmAv1 | Preset::Opus) && out_mask != 0 && out_mask != crate::audio::resample::ch::vorbis_layout(out_channels) {
            bail!("the sound's {out_channels} channels are in a layout Opus can't store ({}): pick MP4, WAV or MP3", crate::audio::resample::ch::describe(out_mask));
        }
        // aacenc.c: a standard configuration or one of its PCE layouts, else it refuses
        if matches!(plan.preset, Preset::Mp4H264 | Preset::Mp4H265) && out_mask != 0 && !crate::audio::aac::layout_supported(out_mask) {
            bail!("the sound's {out_channels} channels are in a layout AAC can't store ({}): pick WAV or MP3", crate::audio::resample::ch::describe(out_mask));
        }
        Ok(Some(AudioPipe { r, ahead, int_out: plan.preset == Preset::Wav, in_rate: a.sample_rate, in_channels, out_rate, out_channels, out_mask, offset, trim_start: t.trim_start, rs, from: a, len, frame, expected: None, jumps: Vec::new(), first_time: None, written: 0, ended: false, tb, preskip, after_seek: t.seek.is_some(), next_time: None }))
    }

    /// The next samples at the output rate (empty while the resampler fills), `None` at the
    /// end.
    fn pump(&mut self) -> Result<Option<Vec<f32>>> {
        if self.ended {
            return Ok(None);
        }
        let out = loop {
            let next = match self.ahead.pop_front() {
                Some(b) => Some(b),
                None => self.r.next_sound()?,
            };
            match next {
                Some((mut s, time)) => {
                    if self.r.audio.as_ref().is_some_and(|a| *a != self.from) {
                        self.reformat()?;
                    }
                    let time = self.stamp(&mut s, time);
                    if s.is_empty() {
                        continue;
                    }
                    let mut time = time + self.offset;
                    let ch = self.in_channels;
                    // Accurate seek: drop what is before the start, to the sample.
                    if self.trim_start && time < 0.0 {
                        let drop = ((-time * self.in_rate as f64).round() as usize).min(s.len() / ch);
                        s.drain(..drop * ch);
                        time += drop as f64 / self.in_rate as f64;
                    }
                    if s.is_empty() {
                        continue;
                    }
                    self.first_time.get_or_insert(time.max(0.0));
                    let lasts = (s.len() / ch) as f64 / self.in_rate as f64;
                    let at = self.expected.unwrap_or(time);
                    if (time - at).abs() > 1.5 * self.tb.max(1.0 / self.in_rate as f64) {
                        let by = self.jumps.last().map_or(0, |j| j.1) + ((time - at) * self.out_rate as f64).round() as i64;
                        self.jumps.push((self.written, by));
                        self.expected = Some(time + lasts);
                    } else {
                        self.expected = Some(at + lasts);
                    }
                    break self.rs.process(&s);
                }
                None => {
                    self.ended = true;
                    break self.rs.flush();
                }
            }
        };
        Ok(Some(self.limit(out)))
    }

    /// The sound became another: FFmpeg makes its filters anew, with the output as it was
    /// (ffmpeg_filter.c `send_frame`; what the old resampler still holds is not played).
    fn reformat(&mut self) -> Result<()> {
        let Some(a) = self.r.audio.clone() else { return Ok(()) };
        let mask = |count: usize, mask: u64| if mask.count_ones() as usize == count { mask } else { crate::audio::resample::ch::default_layout(count) };
        let was = (self.from.channels as usize, self.from.channel_mask);
        let out = if self.out_channels == was.0 { mask(was.0, if self.out_mask != 0 { self.out_mask } else { was.1 }) } else { mask(self.out_channels, 0) };
        // The output's own positions stay those of the sound it started with.
        self.out_mask = if self.out_mask == 0 && self.out_channels != 2 { out } else { self.out_mask };
        self.rs = Resampler::mixing((a.sample_rate, a.channels.max(1) as usize, a.channel_mask), (self.out_rate, self.out_channels, out), a.mix, self.int_out)?;
        (self.in_rate, self.in_channels) = (a.sample_rate, a.channels.max(1) as usize);
        self.from = a;
        Ok(())
    }

    /// The time FFmpeg gives a decoded chunk: after a seek an Opus decoder drops its pre-skip
    /// from the first packet and moves its pts on by it, in the stream's time base
    /// (decode.c `discard_samples`); then fftools' `audio_ts_process` / `av_rescale_delta`
    /// keep the samples continuous while the stamps stay within half a tick.
    fn stamp(&mut self, s: &mut Vec<f32>, time: f64) -> f64 {
        let ch = self.in_channels;
        let sr = self.in_rate as f64;
        let ticks = |t: f64| t / self.tb;
        let mut time = time;
        if std::mem::take(&mut self.after_seek) && self.preskip > 0 && time > (self.preskip as f64 / sr) {
            // (A seek that went back to the start gets the pre-skip dropped by the decoder
            // already, its first chunk at 0.)
            let drop = self.preskip.min(s.len() / ch);
            s.drain(..drop * ch);
            let moved = (drop as f64 / sr / self.tb).round();
            time = (ticks(time).round() + moved) * self.tb;
        }
        if s.is_empty() {
            return time;
        }
        if let Some(next) = self.next_time {
            let half = self.tb / 2.0;
            let gap = time > (ticks(next) - 1e-9).ceil() * self.tb + 1e-12;
            if !gap && next >= time - 3.0 * half && next <= time + 3.0 * half {
                time = next.clamp(time - half, time + half);
            }
        }
        self.next_time = Some(time + (s.len() / ch) as f64 / sr);
        time
    }

    fn limit(&mut self, mut s: Vec<f32>) -> Vec<f32> {
        let ch = self.out_channels;
        if let Some(len) = self.len {
            // (atrim counts by the times.)
            let at = self.written as i64 + self.jumps.last().map_or(0, |j| j.1);
            let keep = ((len as i64 - at).max(0) as usize).min(s.len() / ch);
            s.truncate(keep * ch);
            if at + keep as i64 >= len as i64 {
                self.ended = true;
            }
            // ffmpeg_enc.c `check_recording_time`: no frame of the encoder begins at the end or
            // after it, which is sooner for sound that starts late.
            let (from, to, offset) = (self.written, self.written + (s.len() / ch) as u64, self.offset_samples());
            let begins = |at: &u64| at.is_multiple_of(self.frame);
            let late = |at: &u64| *at as i64 + offset + self.jumps.iter().rev().find(|j| j.0 <= *at).map_or(0, |j| j.1) >= len as i64;
            let end = if self.frame == 0 { (from < to && late(&from)).then_some(from) } else { (from..to).filter(begins).find(late) };
            if let Some(end) = end {
                s.truncate((end - from) as usize * ch);
                self.ended = true;
            }
        }
        self.written += (s.len() / ch) as u64;
        s
    }

    /// Where the first sample goes in the output, in output samples.
    fn offset_samples(&self) -> i64 {
        (self.first_time.unwrap_or(0.0) * self.out_rate as f64).round() as i64
    }

    fn time(&self) -> f64 {
        self.first_time.unwrap_or(0.0) + (self.written as i64 + self.jumps.last().map_or(0, |j| j.1)) as f64 / self.out_rate as f64
    }
}

// ------------------------------------------------------------------------------------------
// Encoders and muxers

/// One encoded picture with the facts the muxers want.
struct VideoPacket {
    pkt: Packet,
    disposable: bool,
}

enum VideoEncoder {
    X264(captare_codecs::x264::Encoder),
    X265(captare_codecs::x265::Encoder),
    Vp9(captare_codecs::vpx::Encoder),
    Av1(captare_codecs::svtav1::Encoder),
}

/// The video encoder as `-c:v ... ` set it up for the first picture's size, and its track.
struct Video {
    enc: VideoEncoder,
    /// Picture durations by pts (libx264 / libx265 / libvpxenc carry them to the packet).
    durations: HashMap<i64, i64>,
    track: Track,
}

impl Video {
    fn new(plan: &Plan, w: u32, h: u32, rate: Rational, tb: Rational, sar: Rational, colour: OutColour) -> Result<Video> {
        let fps = (rate.num as u32, rate.den as u32);
        let tbu = (tb.num as u32, tb.den as u32);
        let (enc, codec, extradata) = match plan.preset {
            Preset::Mp4H264 => {
                let e = captare_codecs::x264::Encoder::new(&captare_codecs::x264::Settings {
                    width: w,
                    height: h,
                    csp: captare_codecs::x264::Csp::I420,
                    fps,
                    time_base: tbu,
                    preset: "medium".into(),
                    tune: None,
                    options: {
                        let mut o = vec![("crf".into(), plan.q.to_string())];
                        // libx264.c: av_reduce(sar, 4096) into vui.i_sar_width / height.
                        let (n, d) = crate::demux::ebml::av_reduce(sar.num, sar.den, 4096);
                        if n > 0 && d > 0 {
                            o.push(("sar".into(), format!("{n}:{d}")));
                        }
                        // libx264.c: vui.i_chroma_loc = loc - 1 when known, b_fullrange for
                        // full-range pictures.
                        if (1..=6).contains(&colour.chroma_loc) {
                            o.push(("chromaloc".into(), (colour.chroma_loc - 1).to_string()));
                        }
                        if colour.full_range == Some(true) {
                            o.push(("fullrange".into(), "on".into()));
                        }
                        // vui.i_colmatrix / i_colorprim / i_transfer when known (by name: x264's
                        // parser takes no numbers; codes x264 has no name for are left out).
                        let named = |names: &[&str], code: u8| names.get(code as usize).filter(|n| !n.is_empty()).map(|n| n.to_string());
                        if colour.matrix != 2
                            && let Some(n) = named(X264_COLMATRIX, colour.matrix)
                        {
                            o.push(("colormatrix".into(), n));
                        }
                        if colour.primaries != 2
                            && let Some(n) = named(X264_COLORPRIM, colour.primaries)
                        {
                            o.push(("colorprim".into(), n));
                        }
                        if colour.transfer != 2
                            && let Some(n) = named(X264_TRANSFER, colour.transfer)
                        {
                            o.push(("transfer".into(), n));
                        }
                        #[cfg(test)]
                        o.extend(crate::x264_banner::asm(w).map(|a| ("asm".to_string(), a.to_string())));
                        o
                    },
                })?;
                let x = crate::avc::avcc(e.headers())?;
                (VideoEncoder::X264(e), Codec::H264, x)
            }
            Preset::Mp4H265 => {
                let e = captare_codecs::x265::Encoder::new(&captare_codecs::x265::Settings {
                    width: w,
                    height: h,
                    fps,
                    time_base: tbu,
                    preset: "medium".into(),
                    tune: None,
                    crf: Some(plan.q as f32),
                    qp: None,
                    keyint: None,
                    global_headers: true,
                    forced_idr: false,
                    options: {
                        // libx265.c: av_reduce(sar, 65535) as the "sar" parameter.
                        let (n, d) = crate::demux::ebml::av_reduce(sar.num, sar.den, 65535);
                        let mut o: Vec<(String, String)> = if sar.num > 0 && sar.den > 0 { vec![("sar".into(), format!("{n}:{d}"))] } else { Vec::new() };
                        // bEnableChromaLocInfoPresentFlag for a known 4:2:0 siting,
                        // bEnableVideoFullRangeFlag from the range.
                        if (1..=6).contains(&colour.chroma_loc) {
                            o.push(("chromaloc".into(), (colour.chroma_loc - 1).to_string()));
                        }
                        if colour.full_range == Some(true) {
                            o.push(("range".into(), "full".into()));
                        }
                        // bEnableColorDescriptionPresentFlag with all three as soon as one is
                        // known (x265 validates them).
                        if colour.primaries != 2 || colour.transfer != 2 || colour.matrix != 2 {
                            o.push(("colorprim".into(), colour.primaries.to_string()));
                            o.push(("transfer".into(), colour.transfer.to_string()));
                            o.push(("colormatrix".into(), colour.matrix.to_string()));
                        }
                        o
                    },
                })?;
                let x = crate::hevc::hvcc_from_annexb(e.headers(), true)?;
                (VideoEncoder::X265(e), Codec::Hevc, x)
            }
            Preset::WebmVp9 => {
                let e = captare_codecs::vpx::Encoder::new(&captare_codecs::vpx::Settings {
                    width: w,
                    height: h,
                    time_base: tbu,
                    fps,
                    crf: (plan.q + 8).min(63),
                    deadline: captare_codecs::vpx::Deadline::Good,
                    cpu_used: 2,
                    row_mt: true,
                    keyint: None,
                })?;
                let mut e = e;
                e.set_colour(colour.matrix, colour.full_range)?;
                (VideoEncoder::Vp9(e), Codec::Vp9, Vec::new())
            }
            Preset::WebmAv1 => {
                let mut s = captare_codecs::svtav1::Settings::converter(w, h, fps, plan.q);
                s.time_base = tbu;
                // libsvtav1.c: primaries / matrix / transfer as they are, range studio unless
                // full, chroma_sample_position for left / topleft.
                s.options.push(("color-primaries".into(), colour.primaries.to_string()));
                s.options.push(("matrix-coefficients".into(), colour.matrix.to_string()));
                s.options.push(("transfer-characteristics".into(), colour.transfer.to_string()));
                s.options.push(("color-range".into(), ((colour.full_range == Some(true)) as u8).to_string()));
                match colour.chroma_loc {
                    1 => s.options.push(("chroma-sample-position".into(), "vertical".into())),
                    3 => s.options.push(("chroma-sample-position".into(), "colocated".into())),
                    _ => {}
                }
                let e = captare_codecs::svtav1::Encoder::new(&s)?;
                let x = e.sequence_header().to_vec();
                (VideoEncoder::Av1(e), Codec::Av1, x)
            }
            _ => bail!("not a video encoder"),
        };
        let track = Track { codec, kind: TrackKind::Video { width: w, height: h, frame_rate: Some(rate) }, time_base: tb, extradata, duration: None, codec_tag: String::new() };
        Ok(Video { enc, durations: HashMap::new(), track })
    }

    fn encode(&mut self, p: &OutPicture, out: &mut Vec<VideoPacket>) -> Result<()> {
        let f = &p.pic;
        let planes: Vec<&[u8]> = f.planes.iter().map(|p| p.as_slice()).collect();
        self.durations.insert(f.pts, p.duration);
        match &mut self.enc {
            VideoEncoder::X264(e) => {
                if let Some(x) = e.encode(&planes, &f.strides, f.pts, false)? {
                    out.push(self.packet(x.pts, x.dts, x.keyframe, false, annexb_to_lengths(&x.data)));
                }
            }
            VideoEncoder::X265(e) => {
                if let Some(x) = e.encode(&planes, &f.strides, f.pts, false)? {
                    out.push(self.packet(x.pts, x.dts, x.keyframe, x.disposable, annexb_to_lengths(&x.data)));
                }
            }
            VideoEncoder::Vp9(e) => {
                for x in e.encode(&planes, &f.strides, f.pts, p.duration.max(1) as u64, false)? {
                    out.push(self.packet(x.pts, x.pts, x.keyframe, false, x.data));
                }
            }
            VideoEncoder::Av1(e) => {
                if let Some(x) = e.encode(&planes, &f.strides, f.pts, false)? {
                    out.push(self.packet(x.pts, x.dts, x.keyframe, x.disposable, x.data));
                }
            }
        }
        Ok(())
    }

    fn finish(&mut self, out: &mut Vec<VideoPacket>) -> Result<()> {
        loop {
            let got = match &mut self.enc {
                VideoEncoder::X264(e) => e.flush()?.map(|x| (x.pts, x.dts, x.keyframe, false, annexb_to_lengths(&x.data))),
                VideoEncoder::X265(e) => e.flush()?.map(|x| (x.pts, x.dts, x.keyframe, x.disposable, annexb_to_lengths(&x.data))),
                VideoEncoder::Av1(e) => e.flush()?.map(|x| (x.pts, x.dts, x.keyframe, x.disposable, x.data)),
                VideoEncoder::Vp9(e) => {
                    for x in e.flush()? {
                        out.push(self.packet(x.pts, x.pts, x.keyframe, false, x.data));
                    }
                    None
                }
            };
            match got {
                Some((pts, dts, key, disp, data)) => {
                    out.push(self.packet(pts, dts, key, disp, data));
                }
                None => return Ok(()),
            }
        }
    }

    fn packet(&mut self, pts: i64, dts: i64, keyframe: bool, disposable: bool, data: Vec<u8>) -> VideoPacket {
        let duration = self.durations.remove(&pts).unwrap_or(0);
        VideoPacket { pkt: Packet { track: 0, pts, dts, duration, keyframe, data }, disposable }
    }
}

/// An encoded block of sound, with its end padding (the last packets).
struct AudioPacket {
    pkt: Packet,
    discard: u32,
}

#[allow(clippy::large_enum_variant)] // one per conversion
enum AudioEncoder {
    Aac(AacEncoder),
    Opus(captare_codecs::opus::Encoder),
    Mp3 { enc: captare_codecs::lame::Encoder, bytes: Vec<u8> },
    Pcm,
}

struct Audio {
    enc: AudioEncoder,
    rate: u32,
    channels: u16,
    /// Output samples before the first one (the sound starts later than the pictures).
    offset: i64,
}

impl Audio {
    /// `mask`: the channels' positions (0: FFmpeg's default for the count).
    fn new(preset: Preset, rate: u32, channels: usize, mask: u64) -> Result<Audio> {
        let enc = match preset {
            Preset::Mp4H264 | Preset::Mp4H265 => AudioEncoder::Aac(AacEncoder::with_layout(rate, channels as u16, mask, 160_000)?),
            Preset::WebmVp9 | Preset::WebmAv1 | Preset::Opus => AudioEncoder::Opus(captare_codecs::opus::Encoder::new(rate, channels as u32, 128_000)?),
            Preset::Mp3 => AudioEncoder::Mp3 { enc: captare_codecs::lame::Encoder::new(rate, channels as u32, 2.0)?, bytes: Vec::new() },
            Preset::Wav => AudioEncoder::Pcm,
            _ => bail!("no sound in this format"),
        };
        Ok(Audio { enc, rate, channels: channels as u16, offset: 0 })
    }

    fn track(&self) -> Option<Track> {
        let (codec, extradata) = match &self.enc {
            AudioEncoder::Aac(e) => (Codec::Aac, e.extradata().to_vec()),
            AudioEncoder::Opus(e) => (Codec::Opus, e.head()),
            _ => return None,
        };
        Some(Track { codec, kind: TrackKind::Audio { sample_rate: self.rate, channels: self.channels }, time_base: Rational::new(1, self.rate as i64), extradata, duration: None, codec_tag: String::new() })
    }

    /// Encodes `s`; packets for the container ones, MP3 frames as packets without timing.
    /// `jumps`: see [`AudioPipe::jumps`].
    fn encode(&mut self, s: &[f32], jumps: &[(u64, i64)], out: &mut Vec<AudioPacket>) -> Result<()> {
        let off = self.offset;
        match &mut self.enc {
            AudioEncoder::Aac(e) => out.extend(e.encode(s)?.into_iter().map(|p| aac_packet(p, off, jumps))),
            AudioEncoder::Opus(e) => {
                let frame = e.frame_size() as i64;
                out.extend(e.encode(s)?.into_iter().map(|p| (off + moved(p.pts, frame, jumps), p)).map(|(by, p)| opus_packet(p, by)));
            }
            AudioEncoder::Mp3 { enc, bytes } => {
                bytes.extend(enc.encode(s)?);
                mp3_frames(bytes, out);
            }
            AudioEncoder::Pcm => {}
        }
        Ok(())
    }

    fn finish(&mut self, jumps: &[(u64, i64)], out: &mut Vec<AudioPacket>) -> Result<()> {
        let off = self.offset;
        match &mut self.enc {
            AudioEncoder::Aac(e) => out.extend(e.flush()?.into_iter().map(|p| aac_packet(p, off, jumps))),
            AudioEncoder::Opus(e) => {
                let frame = e.frame_size() as i64;
                out.extend(e.flush()?.into_iter().map(|p| (off + moved(p.pts, frame, jumps), p)).map(|(by, p)| opus_packet(p, by)));
            }
            AudioEncoder::Mp3 { enc, bytes } => {
                bytes.extend(enc.flush()?);
                mp3_frames(bytes, out);
                if !bytes.is_empty() {
                    out.push(AudioPacket { pkt: Packet { data: std::mem::take(bytes), ..Packet::default() }, discard: 0 });
                }
            }
            AudioEncoder::Pcm => {}
        }
        Ok(())
    }
}

/// Packets never go back in time in a file (ffmpeg_mux.c `mux_fixup_ts`); in an MP4 each is a
/// tick later than the one before at least.
fn forward<'a>(all: &'a mut Vec<AudioPacket>, last: &'a mut Option<i64>, strict: bool) -> impl Iterator<Item = AudioPacket> + 'a {
    all.drain(..).map(move |mut p| {
        let at = last.map_or(p.pkt.pts, |l| p.pkt.pts.max(l + strict as i64));
        *last = Some(at);
        (p.pkt.pts, p.pkt.dts) = (at, at);
        p
    })
}

/// How far the packet at `pts` is moved: as the first sample of the encoder's frame that is in it
/// (libavcodec/audio_frame_queue.c).
fn moved(pts: i64, frame: i64, jumps: &[(u64, i64)]) -> i64 {
    let start = pts.max(0) / frame.max(1) * frame;
    jumps.iter().rev().find(|j| j.0 as i64 <= start).map_or(0, |j| j.1)
}

/// AAC: pts from -1024 (the encoder delay); the last packet's missing samples become its
/// discard padding (libavcodec/encode.c).
fn aac_packet(mut p: Packet, offset: i64, jumps: &[(u64, i64)]) -> AudioPacket {
    let offset = offset + moved(p.pts, crate::audio::aac::FRAME_SIZE as i64, jumps);
    p.pts += offset;
    p.dts += offset;
    let discard = if p.duration > 0 && p.duration < crate::audio::aac::FRAME_SIZE as i64 { (crate::audio::aac::FRAME_SIZE as i64 - p.duration) as u32 } else { 0 };
    AudioPacket { pkt: p, discard }
}

fn opus_packet(p: captare_codecs::opus::Packet, offset: i64) -> AudioPacket {
    let pts = p.pts + offset;
    AudioPacket { pkt: Packet { track: 0, pts, dts: pts, duration: p.duration as i64, keyframe: true, data: p.data }, discard: p.discard_padding }
}

/// Whole MP3 frames out of LAME's byte stream (libmp3lame.c splits it the same way).
fn mp3_frames(bytes: &mut Vec<u8>, out: &mut Vec<AudioPacket>) {
    let mut at = 0;
    while bytes.len() - at >= 4 {
        let h = u32::from_be_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]);
        let Some(hdr) = MpaHeader::parse(h) else { break };
        let n = hdr.frame_size;
        if n == 0 || bytes.len() - at < n {
            break;
        }
        out.push(AudioPacket { pkt: Packet { data: bytes[at..at + n].to_vec(), ..Packet::default() }, discard: 0 });
        at += n;
    }
    bytes.drain(..at);
}

#[allow(clippy::large_enum_variant)] // one per conversion
enum Muxer {
    Mp4(Mp4Writer<File>),
    Mkv(MkvWriter<BufWriter<File>>),
    /// With the encoder's time base: Ogg Opus counts 48 kHz samples whatever rate the
    /// encoder runs at (FFmpeg rescales the packets into the stream's 1/48000).
    Ogg(OggOpusWriter<BufWriter<File>>, Rational),
    Mp3(Mp3Writer<BufWriter<File>>),
    Wav(WavWriter<BufWriter<File>>),
}

impl Muxer {
    fn video(&mut self, track: usize, p: VideoPacket) -> Result<()> {
        let mut pkt = p.pkt;
        pkt.track = track;
        match self {
            Muxer::Mp4(m) => m.write_packet_ext(pkt, PacketExtra { disposable: p.disposable, ..PacketExtra::default() }),
            Muxer::Mkv(m) => m.write_packet(&pkt),
            _ => Ok(()),
        }
    }

    fn audio(&mut self, track: usize, p: AudioPacket) -> Result<()> {
        let mut pkt = p.pkt;
        pkt.track = track;
        match self {
            Muxer::Mp4(m) => m.write_packet_ext(pkt, PacketExtra { discard_padding: (p.discard > 0).then_some(p.discard), ..PacketExtra::default() }),
            Muxer::Mkv(m) => m.write_packet_with(&pkt, BlockExtra { discard_padding: p.discard as i64 }),
            Muxer::Ogg(m, tb) => {
                let ticks = |t: i64| rescale_q(t, *tb, Rational::new(1, 48000));
                m.write_packet_at(ticks(pkt.pts), &pkt.data, ticks(pkt.duration.max(0)) as u32)
            }
            Muxer::Mp3(m) => m.write_frame(&pkt.data),
            Muxer::Wav(_) => Ok(()),
        }
    }

    fn finish(self, samples: u64) -> Result<()> {
        match self {
            Muxer::Mp4(m) => drop(m.finish()?),
            Muxer::Mkv(m) => drop(m.finish()?),
            Muxer::Ogg(m, _) => m.finish()?.flush()?,
            Muxer::Mp3(m) => m.finish_with_samples(samples)?.flush()?,
            Muxer::Wav(m) => m.finish()?.flush()?,
        }
        Ok(())
    }
}

fn create(path: &Path) -> Result<BufWriter<File>> {
    Ok(BufWriter::with_capacity(1 << 16, File::create(path).with_context(|| format!("creating {}", path.display()))?))
}

// ------------------------------------------------------------------------------------------
// The conversion

fn run(input: &Path, output: &Path, o: &Options, progress: &mut dyn FnMut(f64), cancel: &AtomicBool) -> Result<()> {
    let plan = Plan::new(o);
    let t = timing(input, &plan);
    log::info!("converting {} to {} ({:?})", input.display(), output.display(), plan.preset);
    match plan.preset {
        Preset::Gif => return gif(input, output, &plan, &t, progress, cancel),
        Preset::Webp | Preset::Apng => return animation(input, output, &plan, &t, progress, cancel),
        _ => {}
    }
    let mut video = None;
    if plan.preset.video()
        && let Some((src, info)) = open_source(input, &t)?
    {
        let mut v = VideoPipe::new(src, info, &plan, &t, Target { format: PixelFormat::Yuv420p, even: plan.preset.even(), width: plan.width, rgb24: false });
        v.first(cancel)?;
        if v.queue.is_empty() {
            bail!("no pictures in the chosen part of {}", input.display());
        }
        v.sar = v.queue[0].sar;
        video = Some(v);
    }
    let mut audio = if plan.preset.audio() { crate::demux::clock::following([plan.preset.video(), true], || AudioPipe::open(input, &plan, &t))? } else { None };
    if video.is_none() && audio.is_none() {
        bail!("{} has {}", input.display(), if plan.preset.video() { "no pictures or sound" } else { "no sound" });
    }

    let mut venc = match &video {
        Some(v) => {
            let f = &v.queue[0].pic;
            Some(Video::new(&plan, f.width, f.height, v.rate(), v.tb_out(), v.queue[0].sar, v.out_colour())?)
        }
        None => None,
    };
    let mut aenc = match &audio {
        Some(a) => Some(Audio::new(plan.preset, a.out_rate, a.out_channels, a.out_mask)?),
        None => None,
    };
    let mut tracks = Vec::new();
    let vtrack = venc.as_ref().map(|v| {
        tracks.push(v.track.clone());
        tracks.len() - 1
    });
    let atrack = aenc.as_ref().and_then(|a| a.track()).map(|t| {
        tracks.push(t);
        tracks.len() - 1
    });
    // The encoder's sample aspect ratio goes to the stream (mov pasp, Matroska display size).
    let sar = video.as_ref().map_or(Rational::new(0, 1), |v| v.sar);
    let known = sar.num > 0 && sar.den > 0;
    let colour = video.as_ref().map_or(OutColour::UNKNOWN, |v| v.out_colour());
    // The encoder's field order is the first picture's (ffmpeg_enc.c).
    let fields = video.as_ref().and_then(|v| v.interlaced).flatten();
    let mut mux = match plan.preset {
        Preset::Mp4H264 | Preset::Mp4H265 => {
            // Written as fiel for HEVC.
            use crate::mux::mp4::FieldOrder;
            let order = fields.map_or(FieldOrder::Progressive, |top| if top { FieldOrder::Tb } else { FieldOrder::Bt });
            let tracks_opts = tracks
                .iter()
                .map(|t| Mp4TrackOptions {
                    sample_aspect_ratio: (t.is_video() && known).then_some(sar),
                    field_order: t.is_video().then_some(order),
                    // movenc.c writes colr when primaries, transfer and matrix are all known.
                    color: t.is_video().then_some(crate::mux::mp4::ColorInfo {
                        primaries: colour.primaries as u16,
                        transfer: colour.transfer as u16,
                        matrix: colour.matrix as u16,
                        full_range: colour.full_range == Some(true),
                    }),
                    ..Mp4TrackOptions::default()
                })
                .collect();
            Muxer::Mp4(Mp4Writer::create(output, &tracks, Mp4Options { faststart: true, tracks: tracks_opts, ..Mp4Options::default() })?)
        }
        Preset::WebmVp9 | Preset::WebmAv1 => {
            // matroskaenc's CodecDelay is the encoder's initial_padding at the encoder's rate
            // (not the OpusHead pre-skip, which counts 48 kHz samples: they differ when
            // libopus runs at 24, 16, 12 or 8 kHz)
            let opus_padding = match aenc.as_ref().map(|a| &a.enc) {
                Some(AudioEncoder::Opus(enc)) => Some(enc.initial_padding() as i64),
                _ => None,
            };
            use crate::mux::mkv::FieldOrder;
            let order = fields.map_or(FieldOrder::Progressive, |top| if top { FieldOrder::Tb } else { FieldOrder::Bt });
            let tracks_opts = tracks
                .iter()
                .map(|t| MkvTrackOptions {
                    initial_padding: if matches!(t.kind, TrackKind::Audio { .. }) { opus_padding } else { None },
                    // mkv_write_track_video / mkv_write_video_color from the encoder's values.
                    video: MkvVideoProps {
                        field_order: order,
                        sample_aspect_ratio: (sar.num != 0).then_some(sar),
                        color_matrix: Some(colour.matrix as u64),
                        color_primaries: Some(colour.primaries as u64),
                        color_transfer: Some(colour.transfer as u64),
                        color_range: colour.full_range.map(|f| if f { 2 } else { 1 }),
                        // av_chroma_location_enum_to_pos: horizontal 1 = left, 2 = half; vertical
                        // 1 = top, 2 = half.
                        chroma_siting: match colour.chroma_loc {
                            1 => Some((1, 2)),
                            2 => Some((2, 2)),
                            3 => Some((1, 1)),
                            4 => Some((2, 1)),
                            _ => None,
                        },
                        ..MkvVideoProps::default()
                    },
                    ..MkvTrackOptions::default()
                })
                .collect();
            Muxer::Mkv(MkvWriter::with_options(create(output)?, &tracks, MkvOptions { webm: true, tracks: tracks_opts, ..MkvOptions::default() })?)
        }
        Preset::Opus => {
            let track = aenc.as_ref().and_then(|a| a.track()).context("no sound")?;
            Muxer::Ogg(OggOpusWriter::new(create(output)?, &track.extradata)?, track.time_base)
        }
        Preset::Mp3 => {
            let a = audio.as_ref().context("no sound")?;
            let delay = match aenc.as_ref().map(|a| &a.enc) {
                Some(AudioEncoder::Mp3 { enc, .. }) => (enc.initial_padding().min(enc.frame_size() as u32)).saturating_sub(529),
                _ => 576,
            };
            Muxer::Mp3(Mp3Writer::new(create(output)?, a.out_rate, a.out_channels as u16, delay)?)
        }
        Preset::Wav => {
            let a = audio.as_ref().context("no sound")?;
            let mut opts = WavOptions::new(a.out_channels as u16);
            if a.out_mask != 0 {
                opts.channel_mask = a.out_mask;
            }
            Muxer::Wav(WavWriter::with_options(create(output)?, a.out_rate, a.out_channels as u16, opts)?)
        }
        _ => bail!("unexpected preset"),
    };

    let (mut vpk, mut apk) = (Vec::new(), Vec::new());
    let mut samples = 0u64;
    let mut audio_started = false;
    let (mut last_sound, strict) = (None, matches!(mux, Muxer::Mp4(_)));
    loop {
        cancelled(cancel)?;
        let vt = video.as_ref().filter(|v| !v.done()).map(|v| v.time);
        let at = audio.as_ref().filter(|a| !a.ended).map(|a| a.time());
        match (vt, at) {
            (None, None) => break,
            (Some(vt), Some(at)) if at < vt => {}
            (Some(_), _) => {
                let v = video.as_mut().context("no video")?;
                if v.queue.is_empty() {
                    v.pump()?;
                }
                while let Some(p) = v.queue.pop_front() {
                    venc.as_mut().context("no video encoder")?.encode(&p, &mut vpk)?;
                }
                for p in vpk.drain(..) {
                    mux.video(vtrack.unwrap_or(0), p)?;
                }
                progress(v.time);
                continue;
            }
            (None, Some(_)) => {}
        }
        let a = audio.as_mut().context("no sound")?;
        if let Some(s) = a.pump()? {
            let enc = aenc.as_mut().context("no sound encoder")?;
            if !audio_started && a.first_time.is_some() {
                audio_started = true;
                enc.offset = a.offset_samples();
            }
            samples += (s.len() / a.out_channels) as u64;
            if let Muxer::Wav(w) = &mut mux {
                w.write_samples_f32(&s)?;
            }
            enc.encode(&s, &a.jumps, &mut apk)?;
            for p in forward(&mut apk, &mut last_sound, strict) {
                mux.audio(atrack.unwrap_or(0), p)?;
            }
        }
        progress(a.time());
    }
    if let Some(v) = venc.as_mut() {
        v.finish(&mut vpk)?;
        for p in vpk.drain(..) {
            mux.video(vtrack.unwrap_or(0), p)?;
        }
    }
    if let Some(a) = aenc.as_mut() {
        a.finish(audio.as_ref().map_or(&[], |p| &p.jumps), &mut apk)?;
        for p in forward(&mut apk, &mut last_sound, strict) {
            mux.audio(atrack.unwrap_or(0), p)?;
        }
    }
    mux.finish(samples)
}

/// The pictures of the GIF / WebP / APNG presets: BGRA, scaled to `W` (not made even).
fn picture_pipe(input: &Path, plan: &Plan, t: &Timing) -> Result<VideoPipe> {
    // (FFmpeg doesn't read the sound then, nor let it say where a clock starts again.)
    let (mut src, info) = crate::demux::clock::following([true, false], || open_source(input, t))?.with_context(|| format!("{} has no pictures", input.display()))?;
    // Nor is one left out that is stored before the first with a time.
    if let Source::System(s) = &mut src {
        s.first_is_start = !t.trim_start;
    }
    // libwebp_anim takes RGB32, yuv420p and yuva420p: the negotiation keeps a YUV input YUV
    // (decoded video: yuv420p, no alpha) and an RGB one RGB32. palettegen / paletteuse take
    // RGB32 only.
    let format = match (plan.preset, &src) {
        (Preset::Webp, Source::System(_)) => PixelFormat::Yuv420p,
        _ => PixelFormat::Bgra,
    };
    // The apng encoder takes rgb24 / rgba (and more): decoded video has no alpha, so rgb24.
    let rgb24 = plan.preset == Preset::Apng && matches!(src, Source::System(_));
    Ok(VideoPipe::new(src, info, plan, t, Target { format, even: false, width: plan.width, rgb24 }))
}

/// Runs every picture of a fresh pipe through `each`.
fn each_picture(input: &Path, plan: &Plan, t: &Timing, cancel: &AtomicBool, each: &mut dyn FnMut(OutPicture, Rational) -> Result<()>) -> Result<u64> {
    let mut v = picture_pipe(input, plan, t)?;
    v.keep_left_out = plan.preset == Preset::Gif;
    let tb = v.tb_out();
    let mut n = 0;
    while !v.done() {
        cancelled(cancel)?;
        v.pump()?;
        while let Some(p) = v.queue.pop_front() {
            n += !p.left_out as u64;
            each(p, tb)?;
        }
    }
    Ok(n)
}

/// `split[a][b];[a]palettegen=stats_mode=diff[p];[b][p]paletteuse=dither=bayer:
/// bayer_scale=5:diff_mode=rectangle -loop 0`, the pictures read twice.
fn gif(input: &Path, output: &Path, plan: &Plan, t: &Timing, progress: &mut dyn FnMut(f64), cancel: &AtomicBool) -> Result<()> {
    use crate::gif::{DiffMode, Dither, GifWriter, PaletteGen, PaletteUse, StatsMode};
    let mut gen_ = PaletteGen::new(StatsMode::Diff);
    let mut size = None;
    let mut sar = Rational::new(0, 1);
    // `-t` trims the filter_complex's output, after paletteuse: palettegen saw every picture
    // from the start point to the end of the input.
    let all = Plan { duration_us: None, ..*plan };
    let _ = each_picture(input, &all, t, cancel, &mut |p, _| {
        if size.is_none() {
            sar = p.sar;
        }
        size.get_or_insert((p.pic.width, p.pic.height));
        gen_.add_frame(&p.pic);
        Ok(())
    })?;
    let (Some((w, h)), Some(pal)) = (size, gen_.palette()) else { bail!("no pictures in the chosen part of {}", input.display()) };
    drop(gen_);
    let mut user = PaletteUse::new(pal, Dither::Bayer, 5, DiffMode::Rectangle);
    let mut out = Some(GifWriter::new(create(output)?, w, h, 0)?);
    let done = each_picture(input, plan, t, cancel, &mut |p, tb| {
        let indexed = user.map(&p.pic);
        if p.left_out {
            return Ok(());
        }
        let g = out.as_mut().context("no GIF writer")?;
        g.write_frame(&indexed, user.palette(), p.pic.pts, p.duration, tb)?;
        progress((p.pic.pts + p.duration) as f64 * tb.as_f64());
        Ok(())
    })?;
    if done == 0 {
        bail!("no pictures in the chosen part of {}", input.display());
    }
    out.take().context("no GIF writer")?.finish()?.flush()?;
    // libavcodec/gif.c: the screen descriptor's aspect byte from the sample aspect ratio
    // (GifWriter writes 0, unknown).
    if sar.num > 0 && sar.den > 0 {
        let aspect = sar.num * 64 / sar.den - 15;
        if (1..=255).contains(&aspect) {
            patch_file(output, 12, &[aspect as u8])?;
        }
    }
    Ok(())
}

/// Overwrites `bytes` at `at` in the finished `path`.
fn patch_file(path: &Path, at: u64, bytes: &[u8]) -> Result<()> {
    use std::io::{Seek, SeekFrom};
    let mut f = std::fs::OpenOptions::new().write(true).open(path).with_context(|| format!("opening {}", path.display()))?;
    f.seek(SeekFrom::Start(at))?;
    f.write_all(bytes)?;
    Ok(())
}

/// pngenc.c writes pHYs with the sample aspect ratio, unit unknown (ApngWriter writes 0/1):
/// the chunk after IHDR rewritten with its CRC.
fn patch_phys(path: &Path, sar: Rational) -> Result<()> {
    use std::io::Read;
    let mut head = [0u8; 70];
    let n = File::open(path)?.read(&mut head)?;
    // signature 8 + IHDR 25, then pHYs: length 4, type 4, data 9, CRC 4.
    let at = 33;
    if n < at + 21 || &head[at + 4..at + 8] != b"pHYs" {
        bail!("no pHYs chunk after IHDR in {}", path.display());
    }
    let mut chunk = Vec::with_capacity(13);
    chunk.extend_from_slice(b"pHYs");
    chunk.extend_from_slice(&(sar.num as u32).to_be_bytes());
    chunk.extend_from_slice(&(sar.den as u32).to_be_bytes());
    chunk.push(0);
    let crc = crc32(&chunk);
    chunk.extend_from_slice(&crc.to_be_bytes());
    patch_file(path, at as u64 + 4, &chunk)
}

/// CRC-32 (ISO 3309, as PNG uses it).
fn crc32(data: &[u8]) -> u32 {
    let mut c = 0xffff_ffffu32;
    for &b in data {
        c ^= b as u32;
        for _ in 0..8 {
            c = if c & 1 == 1 { 0xedb8_8320 ^ (c >> 1) } else { c >> 1 };
        }
    }
    !c
}

/// `-c:v libwebp_anim -loop 0 -q:v (100-Q*1.4)` and `-plays 0 -f apng`.
fn animation(input: &Path, output: &Path, plan: &Plan, t: &Timing, progress: &mut dyn FnMut(f64), cancel: &AtomicBool) -> Result<()> {
    #[allow(clippy::large_enum_variant)] // one per conversion
    enum Anim {
        Webp(Option<captare_codecs::webp::AnimEncoder>),
        Apng(Option<crate::gif::ApngWriter<BufWriter<File>>>),
    }
    let mut anim = match plan.preset {
        Preset::Webp => Anim::Webp(None),
        _ => Anim::Apng(None),
    };
    let quality = (100.0 - plan.q as f32 * 1.4).clamp(10.0, 100.0) as u32;
    let mut sar = None;
    // As picture_pipe decides: video into APNG is rgb24, animated images keep their alpha.
    let rgb24 = plan.preset == Preset::Apng && open_image(input, 0).is_none();
    let n = each_picture(input, plan, t, cancel, &mut |p, tb| {
        sar.get_or_insert(p.sar);
        let f = &p.pic;
        match &mut anim {
            Anim::Webp(e) => {
                if e.is_none() {
                    *e = Some(captare_codecs::webp::AnimEncoder::new(f.width, f.height, captare_codecs::webp::ffmpeg_quality(quality as f64), false, 0)?);
                }
                // libwebp_anim: timestamp_ms = tb.num * pts * 1000 / tb.den, in integers.
                let ms = (tb.num * f.pts * 1000 / tb.den) as i32;
                let e = e.as_mut().context("no WebP encoder")?;
                if f.format == PixelFormat::Yuv420p {
                    e.add_frame_yuv(&f.planes[0], &f.planes[1], &f.planes[2], f.strides[0], f.strides[1], None, ms)?;
                } else {
                    e.add_frame(&f.planes[0], f.strides[0], ms)?;
                }
            }
            Anim::Apng(w) => {
                if w.is_none() {
                    let a = crate::gif::ApngWriter::new(create(output)?, f.width, f.height, 0)?;
                    *w = Some(if rgb24 { a.rgb24() } else { a });
                }
                w.as_mut().context("no APNG writer")?.write_frame(f, f.pts, p.duration, tb)?;
            }
        }
        progress((f.pts + p.duration) as f64 * tb.as_f64());
        Ok(())
    })?;
    if n == 0 {
        bail!("no pictures in the chosen part of {}", input.display());
    }
    match anim {
        Anim::Webp(Some(e)) => std::fs::write(output, e.finish(None)?).with_context(|| format!("writing {}", output.display()))?,
        Anim::Apng(Some(w)) => {
            w.finish()?.flush()?;
            if let Some(s) = sar.filter(|s| s.num != 0 && s.num <= u32::MAX as i64 && s.den <= u32::MAX as i64) {
                patch_phys(output, s)?;
            }
        }
        _ => bail!("nothing was encoded"),
    }
    Ok(())
}

#[cfg(test)]
#[path = "convert_tests.rs"]
pub(crate) mod tests;
