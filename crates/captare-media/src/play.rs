//! Pictures and sound of a video for Captare's player and thumbnails, as Captare's ffmpeg
//! commands gave them:
//!
//! * pictures: `-ss FROM -i IN -an -sn -vf fps=F,scale=W:H:flags=bicubic -f rawvideo
//!   -pix_fmt bgra` (input seeking with accurate seek, then vf_fps, then swscale, then the
//!   constant-rate output sync);
//! * one picture: `-ss T -i IN -frames:v 1 -vf scale=W:-2:flags=bicubic` (thumbnails);
//! * sound: `-ss FROM -i IN -vn -sn -ac 2 -ar 48000 -f s16le` (swresample, then the
//!   float to s16 conversion of libswresample/audioconvert.c).
//!
//! Follows fftools/ffmpeg_demux.c (seeking, the input timestamp offset), fftools/
//! ffmpeg_filter.c (the trim that accurate seek inserts, autorotate), libavfilter/vf_fps.c,
//! libavfilter/vf_scale.c and libswresample/audioconvert.c.
//!
//! Rust port of FFmpeg (LGPL-2.1-or-later), see NOTICE.

use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Context, Result, bail};

use crate::audio::resample::Resampler;
use crate::decode::{Picture, Pixels, Reader, VideoInfo};
use crate::filter::fps::Fps;
use crate::filter::scale::{ChromaLoc, ColorMatrix, Filter, ScaleOptions, Scaler, scaled_size};
use crate::types::{PixelFormat, Rational, VideoFrame};

/// The system decoder's own time unit, used when our demuxers don't read the file.
const SYSTEM_TIME_BASE: Rational = if cfg!(windows) { Rational { num: 1, den: 10_000_000 } } else { Rational { num: 1, den: 1_000_000_000 } };

/// The visible part of a decoded picture (of the system's, an even size).
fn visible(v: &VideoInfo, p: Picture, pts: i64) -> Result<VideoFrame> {
    let data = match p.pixels {
        Pixels::Nv12(d) => d,
        Pixels::Planes(f) => return Ok(VideoFrame { pts, ..f }),
    };
    let (w, h) = (v.width as usize & !1, v.height as usize & !1);
    let (stride, ox, oy) = (v.stride as usize, v.offset_x as usize & !1, v.offset_y as usize & !1);
    let coded_h = v.coded_height as usize;
    let uv_at = stride.checked_mul(coded_h);
    let end = uv_at.and_then(|u| stride.checked_mul(oy / 2 + h / 2).and_then(|r| u.checked_add(r)));
    if w == 0 || h == 0 || ox.saturating_add(w) > stride || oy.saturating_add(h) > coded_h || end.is_none_or(|e| data.len() < e) {
        bail!("a picture smaller than its stream says");
    }
    let uv_at = uv_at.unwrap_or(0);
    let mut y = Vec::with_capacity(w * h);
    for r in 0..h {
        let s = (oy + r) * stride + ox;
        y.extend_from_slice(&data[s..s + w]);
    }
    let mut uv = Vec::with_capacity(w * h / 2);
    for r in 0..h / 2 {
        let s = uv_at + (oy / 2 + r) * stride + ox;
        uv.extend_from_slice(&data[s..s + w]);
    }
    Ok(VideoFrame { format: PixelFormat::Nv12, width: w as u32, height: h as u32, planes: vec![y, uv], strides: vec![w, w], pts })
}

/// `plane` (`w` x `h` units of `unit` bytes, packed) turned clockwise by `degrees` (90, 180
/// or 270), as vf_transpose (`clock` / `cclock`) and `hflip,vflip` move the samples.
pub(crate) fn turn_plane(plane: &[u8], w: usize, h: usize, unit: usize, degrees: u32) -> Vec<u8> {
    let mut out = vec![0u8; plane.len()];
    let at = |x: usize, y: usize| (y * w + x) * unit;
    match degrees {
        90 => {
            // Output h x w: out(x', y') = in(y', h - 1 - x').
            for y2 in 0..w {
                for x2 in 0..h {
                    let (s, d) = (at(y2, h - 1 - x2), (y2 * h + x2) * unit);
                    out[d..d + unit].copy_from_slice(&plane[s..s + unit]);
                }
            }
        }
        270 => {
            // out(x', y') = in(w - 1 - y', x').
            for y2 in 0..w {
                for x2 in 0..h {
                    let (s, d) = (at(w - 1 - y2, x2), (y2 * h + x2) * unit);
                    out[d..d + unit].copy_from_slice(&plane[s..s + unit]);
                }
            }
        }
        _ => {
            for y in 0..h {
                for x in 0..w {
                    let (s, d) = (at(w - 1 - x, h - 1 - y), at(x, y));
                    out[d..d + unit].copy_from_slice(&plane[s..s + unit]);
                }
            }
        }
    }
    out
}

/// How ffmpeg's autorotate turns a picture with this display rotation, clockwise in degrees:
/// cmdutils.c `get_rotation`, then the filter ffmpeg picks (multiples of 90).
fn autorotate_from(rotation: f64) -> u32 {
    if rotation == 0.0 || !rotation.is_finite() {
        return 0;
    }
    let mut theta = -rotation.round();
    theta -= 360.0 * (theta / 360.0 + 0.9 / 360.0).floor();
    if (theta - 90.0).abs() < 1.0 {
        90
    } else if (theta - 180.0).abs() < 1.0 {
        180
    } else if (theta - 270.0).abs() < 1.0 {
        270
    } else {
        0
    }
}

/// A frame turned as ffmpeg's autorotate turns it (`degrees` clockwise: 0, 90, 180 or 270),
/// before the fps and scale filters.
pub(crate) fn autorotate(f: VideoFrame, degrees: u32) -> VideoFrame {
    if degrees == 0 {
        return f;
    }
    let (w, h) = (f.width as usize, f.height as usize);
    let (sx, sy) = f.format.chroma();
    let (mut planes, mut strides) = (Vec::new(), Vec::new());
    for (i, p) in f.planes.iter().enumerate() {
        let unit = match f.format {
            PixelFormat::Bgra => 4,
            PixelFormat::Nv12 if i > 0 => 2,
            x if x.depth() > 8 => 2,
            _ => 1,
        };
        let (pw, ph) = if i == 0 { (w, h) } else { (w.div_ceil(1 << sx), h.div_ceil(1 << sy)) };
        planes.push(turn_plane(p, pw, ph, unit, degrees));
        strides.push(if degrees == 180 { pw } else { ph } * unit);
    }
    let (mut w2, mut h2, mut format) = (f.width, f.height, f.format);
    if degrees != 180 {
        (w2, h2) = (h2, w2);
        if let PixelFormat::Yuv { h, v, .. } = &mut format {
            std::mem::swap(h, v);
        }
    }
    VideoFrame { format, width: w2, height: h2, planes, strides, pts: f.pts }
}

/// What swscale takes from the decoded frame: its matrix, range and chroma siting. These
/// come from the bitstream and the container as FFmpeg's decoders set them
/// ([`crate::colour`]); the system decoder's own word only when our demuxers can't read the
/// file (H.264 and HEVC then default to left siting).
#[derive(Debug, Clone, Copy)]
pub(crate) struct StreamColour(pub(crate) Option<crate::colour::Colour>);

/// The video track's time base, which timestamps are rounded to (FFmpeg works in it), and
/// its colour, read once with our demuxers.
pub(crate) fn stream_facts(path: &Path) -> (Rational, StreamColour, u32) {
    match VideoFacts::read(path) {
        // Not known what it is: what the system says of its colours.
        Some(f) if f.track.codec_tag.is_empty() => (f.tb, StreamColour(None), f.turn),
        Some(f) => (f.tb, StreamColour(Some(crate::colour::stream_colour_with(&f.track, f.key.as_deref(), &f.colour, crate::colour::Av1Decoder::Libaom))), f.turn),
        None => (SYSTEM_TIME_BASE, StreamColour(None), 0),
    }
}

/// A file's video track as its container describes it, and its first keyframe.
pub(crate) struct VideoFacts {
    pub tb: Rational,
    pub turn: u32,
    pub track: crate::types::Track,
    pub key: Option<Vec<u8>>,
    pub colour: crate::colour::ContainerColour,
    pub tags: crate::colour::ColourTags,
    pub sar: Option<Rational>,
}

impl VideoFacts {
    pub fn read(path: &Path) -> Option<VideoFacts> {
        use crate::demux::any::Demuxer;
        let Some(mut d) = Demuxer::open(path).ok().flatten() else { return Self::of_the_systems(path) };
        let i = d.tracks().iter().position(|t| t.is_video())?;
        let track = d.tracks()[i].clone();
        // The display matrix (phones store upright videos lying down).
        let (matrix, sar) = match &d {
            Demuxer::Mp4(r) => (r.display_matrix(i), r.mux_options(i).sample_aspect_ratio),
            Demuxer::Mkv(r) => (r.display_matrix(i), r.track_info().get(i).and_then(|t| t.video.sample_aspect_ratio)),
        };
        let turn = matrix.map(|m| autorotate_from(crate::remux::display_rotation_get(&m))).unwrap_or(0);
        let (colour, tags) = (crate::colour::container_colour(&d, i), crate::colour::container_tags(&d, i));
        // The first keyframe of the track (in-band parameter sets), within the first few
        // hundred packets.
        let mut key = None;
        for _ in 0..512 {
            match d.next() {
                Ok(Some((p, _))) if p.track == i && p.keyframe => {
                    key = Some(p.data);
                    break;
                }
                Ok(Some(_)) => {}
                _ => break,
            }
        }
        Some(VideoFacts { tb: track.time_base, turn, track, key, colour, tags, sar })
    }

    /// Of a container only the system reads, whose reader does not say all of it.
    fn of_the_systems(path: &Path) -> Option<VideoFacts> {
        use crate::types::{Codec, Track, TrackKind};
        let s = crate::demux::es::video_start(path)?;
        let codec = match s.codec {
            "h264" => Codec::H264,
            "hevc" => Codec::Hevc,
            _ => Codec::Other,
        };
        let kind = TrackKind::Video { width: 0, height: 0, frame_rate: None };
        let track = Track { codec, kind, time_base: SYSTEM_TIME_BASE, extradata: s.extradata, duration: None, codec_tag: s.codec.into() };
        Some(VideoFacts { tb: SYSTEM_TIME_BASE, turn: 0, track, key: Some(s.first), colour: Default::default(), tags: crate::colour::ColourTags::UNSPECIFIED, sar: s.sar.map(|(n, d)| Rational::new(n, d)) })
    }
}

impl StreamColour {
    pub(crate) fn scale_options(self, v: &VideoInfo) -> ScaleOptions {
        match self.0 {
            Some(c) => ScaleOptions {
                src_chroma_loc: if c.chroma_loc == 0 { siting(&v.codec) } else { ChromaLoc::from_av(c.chroma_loc) },
                matrix: ColorMatrix::from_av(c.matrix),
                src_full_range: c.full_range.unwrap_or(v.codec == "mjpeg"),
                ..ScaleOptions::default()
            },
            None => ScaleOptions {
                src_chroma_loc: if matches!(v.codec.as_str(), "h264" | "hevc") { ChromaLoc::Left } else { siting(&v.codec) },
                matrix: if v.bt709 { ColorMatrix::Bt709 } else { ColorMatrix::Bt601 },
                src_full_range: v.full_range || v.codec == "mjpeg",
                ..ScaleOptions::default()
            },
        }
    }
}

/// Where the older formats' decoders in FFmpeg say the chroma samples are; their streams don't.
fn siting(codec: &str) -> ChromaLoc {
    match codec {
        "mpeg4" | "mpeg2video" | "vc1" | "wmv3" => ChromaLoc::Left,
        "mpeg1video" | "mjpeg" | "h263" | "theora" => ChromaLoc::Center,
        _ => ChromaLoc::Unspecified,
    }
}

pub(crate) fn to_pts(secs: f64, tb: Rational) -> i64 {
    (secs * tb.den as f64 / tb.num as f64).round() as i64
}

/// Second `at` of what is played, in the file's own times: it plays from where its first stream
/// starts, which a file cut between two pictures does a little after 0.
fn in_file(path: &Path, at: f64) -> f64 {
    at.max(0.0) + crate::convert::container_start(path) as f64 / 1e6
}

/// Whether `path` is an MPEG program or transport stream with pictures and no sound.
fn silent_stream(path: &Path) -> bool {
    matches!(crate::demux::es::Frames::open_video(path), Ok(Some(f)) if f.mpeg_stream()) && crate::demux::start::start(path).is_some_and(|s| s.audio.is_none())
}

/// Opens `path` for pictures and seeks as `-ss from` does: to the keyframe at or before
/// `from`; the pictures before `from` are then dropped by the caller.
fn open_video(path: &Path, from: f64) -> Result<(Reader, VideoInfo)> {
    let mut r = Reader::open(path, true, false)?;
    let v = r.video.clone().with_context(|| format!("{} has no pictures", path.display()))?;
    if from > 0.0 {
        r.seek(from)?;
    }
    Ok((r, v))
}

/// The pictures of `path` from second `from` on, `fps` a second, scaled to `size`, as BGRA,
/// each handed to `out` (which returns false to stop). Gives the number of pictures.
pub fn pictures(path: &Path, from: f64, size: (u32, u32), fps: f64, stop: &AtomicBool, out: &mut dyn FnMut(&[u8]) -> bool) -> Result<u64> {
    if !(fps > 0.0 && fps <= 1000.0) || size.0 == 0 || size.1 == 0 {
        bail!("bad picture rate or size");
    }
    let from = crate::demux::es::on_avi_tick(path, in_file(path, from));
    let (mut r, mut v) = open_video(path, from)?;
    let (tb, colour, turn) = stream_facts(path);
    let start = to_pts(from, tb);
    let mut stored = crate::demux::shown::Pictures::open(path);
    // `fps=F` as Captare writes it ({fps:.4}): FFmpeg reads it as a rational.
    let rate = Rational::new((fps * 10_000.0).round() as i64, 10_000);
    let mut filter: Fps<VideoFrame> = Fps::new(tb, rate);
    let mut scaler: Option<Scaler> = None;
    let (mut n, mut last, mut step) = (0u64, None::<i64>, 0i64);
    let mut before = None;
    // An MPEG stream without sound, played from its start: its times count from the first
    // picture, as FFmpeg's start time is its earliest. (The first stamp may be another's: one
    // copied out of an AVI has decoding times, and the key frame before them none.) Elsewhere
    // pictures before the start are hidden ones, as an edit list's.
    let mut shift = (from <= in_file(path, 0.0) && silent_stream(path)).then_some(None::<i64>);
    let mut emit = |frames: Vec<VideoFrame>, scaler: &mut Option<Scaler>, v: &VideoInfo| -> Result<bool> {
        for f in frames {
            // Rebuilt when the stream changes size on the way.
            if scaler.as_ref().is_none_or(|s| s.src_size() != (f.width, f.height) || s.src_format() != f.format) {
                *scaler = Some(Scaler::with_options(f.width, f.height, f.format, size.0, size.1, PixelFormat::Bgra, Filter::Bicubic, colour.scale_options(v))?);
            }
            let Some(s) = scaler.as_ref() else { continue };
            let pic = s.run(&f)?;
            // Raw output has no timestamps, so ffmpeg syncs it at a constant rate from 0
            // (`video_sync_process`, VSYNC_CFR): the gap before the first picture is filled
            // with copies of it. After vf_fps nothing else is ever missing or late.
            let copies = if n == 0 && f.pts > 0 { f.pts as u64 + 1 } else { 1 };
            for _ in 0..copies {
                n += 1;
                if stop.load(Ordering::Relaxed) || !out(&pic.planes[0]) {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    };
    while let Some(p) = r.next_picture()? {
        if stop.load(Ordering::Relaxed) {
            return Ok(n);
        }
        let pts = to_pts(p.time, tb);
        let (pts, lasts) = stored.as_mut().map_or((pts, None), |s| s.next(pts));
        let mut pts = pts - start;
        if let Some(s) = &mut shift {
            pts -= *s.get_or_insert(pts.min(0));
        }
        // Accurate seek: what comes before the asked time is decoded, then dropped.
        if pts < 0 {
            before = Some(p);
            continue;
        }
        if let Some(l) = last {
            step = pts - l;
        }
        step = lasts.unwrap_or(step);
        last = Some(pts);
        // The system decoder can change the format at any picture (the first, often:
        // its coded size).
        if let Some(now) = r.video.as_ref().filter(|now| **now != v) {
            v = now.clone();
        }
        let f = autorotate(visible(&v, p, pts)?, turn);
        if !emit(filter.push_frame(f), &mut scaler, &v)? {
            return Ok(n);
        }
    }
    // An AVI with nothing at or after the place asked for: FFmpeg shows its last picture, which
    // its decoder gives only when emptied, without a time (and then at 0). Other files show nothing.
    if last.is_none()
        && let Some(p) = before.filter(|_| crate::demux::es::avi_tick(path).is_some())
    {
        if let Some(now) = r.video.as_ref().filter(|now| **now != v) {
            v = now.clone();
        }
        let f = autorotate(visible(&v, p, 0)?, turn);
        if !emit(filter.push_frame(f), &mut scaler, &v)? {
            return Ok(n);
        }
        last = Some(0);
    }
    if let Some(l) = last {
        // Where the stream ends: the last picture plus its duration.
        let dur = if step > 0 { step } else { to_pts(1.0 / v.fps.map(|(a, b)| a as f64 / b.max(1) as f64).unwrap_or(25.0), tb).max(1) };
        emit(filter.finish_frames(l + dur), &mut scaler, &v)?;
    }
    Ok(n)
}

/// One picture at second `at` (the first at or after it, or the file's last one when that is
/// less than 0.2 seconds before: Windows loses the last two of some MPEG-2 streams; in an AVI
/// however long before, as [`pictures`] shows it), `width`
/// wide with an even height keeping the aspect ratio (`scale=W:-2`), as RGBA.
pub fn picture_at(path: &Path, at: f64, width: u32) -> Result<Option<(u32, u32, Vec<u8>)>> {
    let at = crate::demux::es::on_avi_tick(path, in_file(path, at));
    let (mut r, v) = open_video(path, at)?;
    let (tb, colour, turn) = stream_facts(path);
    let start = to_pts(at, tb);
    let mut next = r.next_picture()?;
    while let Some(p) = next {
        let pts = to_pts(p.time, tb) - start;
        if pts < 0 {
            next = r.next_picture()?;
            if next.is_none() && (p.time > at - 0.2 || crate::demux::es::avi_tick(path).is_some()) {
                next = Some(Picture { time: at, ..p });
            }
            continue;
        }
        let v = r.video.clone().unwrap_or(v);
        let f = autorotate(visible(&v, p, pts)?, turn);
        let (w, h) = scaled_size(f.width, f.height, width as i32, -2);
        let s = Scaler::with_options(f.width, f.height, f.format, w, h, PixelFormat::Bgra, Filter::Bicubic, colour.scale_options(&v))?;
        let mut px = s.run(&f)?.planes.swap_remove(0);
        crate::filter::scale::bgra_to_rgba(&mut px);
        return Ok(Some((w, h, px)));
    }
    Ok(None)
}

/// libswresample's float to s16: `av_clip_int16(lrintf(x * 32768))`.
fn to_s16(x: f32) -> i16 {
    let v = (x * 32768.0).round_ties_even();
    v.clamp(-32768.0, 32767.0) as i16
}

/// The sound of `path` from second `from` on, as 48 kHz stereo s16le, written to `out`.
/// Gives the number of samples per channel written.
pub fn sound(path: &Path, from: f64, stop: &AtomicBool, out: &mut dyn Write) -> Result<u64> {
    let from = in_file(path, from);
    let mut r = Reader::open(path, false, true)?;
    let mut a = r.audio.clone().with_context(|| format!("{} has no sound", path.display()))?;
    if from > 0.0 {
        r.seek(from)?;
    }
    // 16-bit output: swresample's mix (by the decoder's channel positions) is scaled so it
    // can't clip, as `ffmpeg -ac 2 -ar 48000 -f s16le` does
    let mix = |a: &crate::decode::AudioInfo| Resampler::mixing((a.sample_rate, a.channels.max(1) as usize, a.channel_mask), (48_000, 2, crate::audio::resample::ch::STEREO), a.mix, true);
    let mut rs = mix(&a)?;
    let mut written = 0u64;
    let mut bytes = Vec::new();
    let mut put = |s: Vec<f32>, out: &mut dyn Write| -> Result<()> {
        bytes.clear();
        for x in &s {
            bytes.extend_from_slice(&to_s16(*x).to_le_bytes());
        }
        written += (s.len() / 2) as u64;
        out.write_all(&bytes).context("writing the sound")
    };
    while let Some((mut s, time)) = r.next_sound()? {
        if stop.load(Ordering::Relaxed) {
            return Ok(written);
        }
        // FFmpeg makes its filters anew when the sound changes.
        if let Some(now) = r.audio.as_ref().filter(|now| **now != a) {
            a = now.clone();
            rs = mix(&a)?;
        }
        let ch = a.channels.max(1) as usize;
        // Accurate seek: the samples before the asked time are dropped, to the sample.
        if time < from {
            let drop = (((from - time) * a.sample_rate as f64).round() as usize).min(s.len() / ch);
            s.drain(..drop * ch);
        }
        if s.is_empty() {
            continue;
        }
        put(rs.process(&s), out)?;
    }
    put(rs.flush(), out)?;
    out.flush().ok();
    Ok(written)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn autorotate_angles() {
        for (rotation, degrees) in [(0.0, 0), (-90.0, 90), (90.0, 270), (180.0, 180), (-180.0, 180)] {
            assert_eq!(autorotate_from(rotation), degrees, "rotation {rotation}");
        }
    }

    #[test]
    fn float_to_s16_like_swresample() {
        assert_eq!(to_s16(0.0), 0);
        assert_eq!(to_s16(1.0), 32767);
        assert_eq!(to_s16(-1.0), -32768);
        assert_eq!(to_s16(-2.0), -32768);
        // lrintf rounds halves to even.
        assert_eq!(to_s16(0.5 / 32768.0), 0);
        assert_eq!(to_s16(1.5 / 32768.0), 2);
    }

    /// The player's stereo mix of multichannel sound as `ffmpeg -ac 2 -ar 48000 -f s16le`
    /// gives it (Opus with `-c:a libopus`): swresample's matrix by the decoder's channel
    /// positions (AAC 3.0 is not 2.1; Opus uses Vorbis layouts; AC-3 also says how loud its
    /// centre and surround channels are to be), scaled so 16-bit samples
    /// can't clip. Within one step: the
    /// reference mixes in integers. FFmpeg's multichannel conformance samples too, when
    /// CAPTARE_FATE_AAC names them.
    #[test]
    fn multichannel_sound_mixed_like_ffmpeg() {
        let Some(ff) = crate::filter::reftool::ffmpeg() else { return };
        let mut files = Vec::new();
        for (codec, ext, layouts) in [("aac", "m4a", &["3.0", "4.0", "5.0", "5.1", "7.1", "quad", "2.1"][..]), ("libopus", "webm", &["3.0", "quad", "5.0", "5.1", "6.1", "7.1"][..]), ("ac3", "mkv", &["2.1", "3.0", "4.0", "quad(side)", "5.0(side)", "5.1(side)"]), ("eac3", "mp4", &["3.0", "4.1", "5.1(side)"]), ("ac3", "ts", &["5.1(side)"]), ("eac3", "ts", &["5.1(side)"]), ("ac3", "avi", &["4.1"]), ("eac3", "eac3", &["5.0(side)"])] {
            for l in layouts {
                let f = ff.path(&format!("mix_{codec}_{l}.{ext}"));
                let filter = format!("aformat=channel_layouts={l}");
                ff.run(&["-v", "error", "-f", "lavfi", "-i", "sine=frequency=500:sample_rate=48000:duration=2", "-f", "lavfi", "-i", "anoisesrc=r=48000:d=2:a=0.3", "-filter_complex", &format!("[0][1]amix=inputs=2,{filter}"), "-c:a", codec, "-b:a", "256k", &f]);
                files.push(f);
            }
        }
        if let Some(dir) = std::env::var_os("CAPTARE_FATE_AAC") {
            for name in ["al06_44", "al07_96", "al15_44", "am05_44", "al_sbr_cm_48_5.1"] {
                let p = Path::new(&dir).join(format!("{name}.mp4"));
                if p.exists() {
                    files.push(p.to_string_lossy().into_owned());
                }
            }
        }
        for f in &files {
            // Captare decodes Opus as libopusdec.c does: FFmpeg's own Opus decoder gives
            // different 5.1 (its centre channel, 11 dB apart from libopus)
            let opus: &[&str] = if f.ends_with(".webm") { &["-c:a", "libopus"] } else { &[] };
            let input = format!("file:{f}");
            let mut args = vec!["-v", "error"];
            args.extend(opus);
            args.extend(["-i", &input, "-vn", "-ac", "2", "-ar", "48000", "-f", "s16le", "pipe:1"]);
            let want = ff.run(&args);
            let mut got = Vec::new();
            sound(Path::new(f), 0.0, &AtomicBool::new(false), &mut got).unwrap();
            let s16 = |b: &[u8]| -> Vec<i16> { b.as_chunks::<2>().0.iter().map(|c| i16::from_le_bytes(*c)).collect() };
            let (g, w) = (s16(&got), s16(&want));
            let worst = g.iter().zip(&w).map(|(a, b)| (*a as i32 - *b as i32).abs()).max().unwrap_or(0);
            eprintln!("{f}: {} vs {} frames, worst {worst}", g.len() / 2, w.len() / 2);
            assert_eq!(g.len(), w.len(), "{f}: sample count");
            assert!(worst <= 1, "{f}: off by {worst}");
        }
    }

    /// The player's sound path (`Reader`: Captare's AAC decoder, the demuxer's trimming) on
    /// HE-AAC and HE-AAC v2: FFmpeg's conformance samples (CAPTARE_FATE_AAC) and copies of
    /// them whose AudioSpecificConfig says plain AAC at the core rate (SBR and parametric
    /// stereo are then found in the stream alone). Every sample bit for bit as `ffmpeg
    /// -cpuflags 0` gives it, at the rate and channel count it reports; a seek too.
    #[test]
    fn reader_decodes_he_aac_like_ffmpeg() {
        let Some(ff) = crate::filter::reftool::ffmpeg() else { return };
        let Some(dir) = std::env::var_os("CAPTARE_FATE_AAC") else {
            eprintln!("CAPTARE_FATE_AAC not set: skipped");
            return;
        };
        let mut files = Vec::new();
        for name in ["al_sbr_ps_04_new", "al_sbr_ps_06_new", "al_sbr_cm_48_2", "al_sbr_cm_48_5.1", "al_sbr_sr_48_2_fsaac48", "al05_44"] {
            let src = Path::new(&dir).join(format!("{name}.mp4"));
            if !src.exists() {
                eprintln!("{name}: not in CAPTARE_FATE_AAC, skipped");
                continue;
            }
            let src = src.to_string_lossy().into_owned();
            // through ADTS and back: the new MP4's config is plain AAC at the core rate
            let adts = ff.path(&format!("{name}.aac"));
            ff.run(&["-v", "error", "-i", &format!("file:{src}"), "-vn", "-c:a", "copy", "-f", "adts", &adts]);
            let implicit = ff.path(&format!("{name}_implicit.mp4"));
            ff.run(&["-v", "error", "-i", &format!("file:{adts}"), "-c:a", "copy", &implicit]);
            files.push(src);
            files.push(implicit);
        }
        let exe = std::env::var_os("CAPTARE_REF_FFMPEG").unwrap_or_else(|| "ffmpeg".into());
        for f in &files {
            let out = std::process::Command::new(&exe).args(["-hide_banner", "-nostdin", "-cpuflags", "0", "-i", &format!("file:{f}"), "-vn", "-f", "f32le", "pipe:1"]).output().expect("run ffmpeg");
            assert!(out.status.success(), "{f}: ffmpeg failed");
            let want: Vec<f32> = out.stdout.as_chunks::<4>().0.iter().map(|c| f32::from_le_bytes(*c)).collect();
            // ffmpeg's own report of the output: "Stream #0:0 ... 32000 Hz, stereo, fltp"
            let log = String::from_utf8_lossy(&out.stderr);
            let line = log.lines().find(|l| l.contains("Audio: pcm_f32le")).unwrap_or_default().to_string();
            let mut r = Reader::open(Path::new(f), false, true).unwrap();
            let a = r.audio.clone().unwrap();
            assert!(line.contains(&format!(" {} Hz", a.sample_rate)), "{f}: rate {} vs ffmpeg's {line}", a.sample_rate);
            let mut got = Vec::new();
            while let Some((s, _)) = r.next_sound().unwrap() {
                got.extend(s);
            }
            assert_eq!(got.len(), want.len(), "{f}: sample count ({} channels)", a.channels);
            let diff = got.iter().zip(&want).filter(|(x, y)| x.to_bits() != y.to_bits()).count();
            eprintln!("{f}: {} Hz {} ch, {} samples, {diff} differ", a.sample_rate, a.channels, got.len() / a.channels.max(1) as usize);
            assert_eq!(diff, 0, "{f}: not bit-exact with ffmpeg -cpuflags 0");
            // a seek: from there on as a fresh decode, both start without the packets before
            let mut r = Reader::open(Path::new(f), false, true).unwrap();
            r.seek(1.37).unwrap();
            let mut n = 0;
            while let Some((s, t)) = r.next_sound().unwrap() {
                assert!(t <= 1.37 + 0.1 || n > 0, "{f}: first sound after the seek at {t}");
                n += s.len();
            }
            assert!(n > 0, "{f}: no sound after the seek");
        }
    }

    fn grab(path: &Path, from: f64, size: (u32, u32), fps: f64) -> Vec<u8> {
        let mut all = Vec::new();
        pictures(path, from, size, fps, &AtomicBool::new(false), &mut |b| {
            all.extend_from_slice(b);
            true
        })
        .unwrap();
        all
    }

    /// Pictures and sound against what Captare's ffmpeg commands gave.
    #[test]
    fn matches_ffmpegs_player_output() {
        let Some(ff) = crate::filter::reftool::ffmpeg() else { return };
        let clips = [
            ("a.mp4", vec!["-f", "lavfi", "-i", "testsrc2=size=320x240:rate=25:duration=3", "-f", "lavfi", "-i", "sine=frequency=440:sample_rate=44100:duration=3", "-c:v", "libx264", "-bf", "3", "-g", "12", "-pix_fmt", "yuv420p", "-c:a", "aac", "-b:a", "160k"]),
            ("b.mkv", vec!["-f", "lavfi", "-i", "testsrc2=size=322x182:rate=30000/1001:duration=3", "-f", "lavfi", "-i", "sine=frequency=300:sample_rate=48000:duration=3", "-c:v", "libx264", "-g", "15", "-pix_fmt", "yuv420p", "-colorspace", "bt709", "-color_primaries", "bt709", "-color_trc", "bt709", "-c:a", "libopus", "-b:a", "128k", "-ac", "2"]),
            ("c.webm", vec!["-f", "lavfi", "-i", "testsrc2=size=160x96:rate=24:duration=2", "-c:v", "libvpx-vp9", "-g", "10", "-pix_fmt", "yuv420p", "-b:v", "0", "-crf", "35"]),
        ];
        for (name, args) in clips {
            let f = ff.path(name);
            let mut a = args.clone();
            if args.contains(&"libx264") {
                a.extend(crate::decode::for_openh264());
            }
            a.push(&f);
            ff.run(&a);
            let path = Path::new(&f);
            for (from, size, fps) in [(0.0, (160, 120), 25.0), (1.13, (333, 187), 10.0), (0.5, (320, 180), 30.0), (2.2, (64, 48), 12.5)] {
                let want = ff.run(&["-v", "error", "-ss", &format!("{from:.3}"), "-i", &format!("file:{f}"), "-an", "-sn", "-vf", &format!("fps={fps:.4},scale={}:{}:flags=bicubic", size.0, size.1), "-f", "rawvideo", "-pix_fmt", "bgra", "pipe:1"]);
                let got = grab(path, from, size, fps);
                let frame = (size.0 * size.1 * 4) as usize;
                assert_eq!(got.len() / frame, want.len() / frame, "{name} from {from} at {fps} fps: picture count");
                let diff = got.iter().zip(&want).filter(|(a, b)| a != b).count();
                assert_eq!(diff, 0, "{name} from {from} {size:?} {fps}: {diff} bytes differ");
            }
            let w = 100u32;
            let png = ff.run(&["-v", "error", "-ss", "1.000", "-i", &format!("file:{f}"), "-frames:v", "1", "-vf", &format!("scale={w}:-2:flags=bicubic"), "-f", "rawvideo", "-pix_fmt", "rgba", "pipe:1"]);
            let (gw, gh, px) = picture_at(path, 1.0, w).unwrap().unwrap();
            assert_eq!(gw, w);
            assert_eq!(px.len(), png.len(), "{name}: thumbnail size {gw}x{gh}");
            assert!(px == png, "{name}: thumbnail pixels differ");
            if name != "c.webm" {
                for from in [0.0, 1.37] {
                    // From the start: ffmpeg's `-ss 0` on Matroska with Opus skips the first
                    // packet (its timestamp is below zero) and loses 20 ms, so the reference is
                    // the plain decode. Seeking in Matroska, ffmpeg starts up to 1 ms off
                    // (millisecond timestamps); ours starts at the exact sample.
                    let mut cmd = vec!["-v", "error"];
                    let ss = format!("{from:.3}");
                    if from > 0.0 {
                        cmd.extend(["-ss", &ss]);
                    }
                    let input = format!("file:{f}");
                    cmd.extend(["-i", &input, "-vn", "-sn", "-ac", "2", "-ar", "48000", "-f", "s16le", "pipe:1"]);
                    let want = ff.run(&cmd);
                    let mut got = Vec::new();
                    sound(path, from, &AtomicBool::new(false), &mut got).unwrap();
                    let (g, w): (Vec<i16>, Vec<i16>) = (got.chunks(2).map(|c| i16::from_le_bytes([c[0], c[1]])).collect(), want.chunks(2).map(|c| i16::from_le_bytes([c[0], c[1]])).collect());
                    let slack = if name.ends_with(".mkv") && from > 0.0 { 48 } else { 0 };
                    // ffmpeg's start, in frames after ours (negative: before).
                    let lead = (w.len() as i64 - g.len() as i64) / 2;
                    assert!(lead.unsigned_abs() <= slack, "{name} from {from}: {} vs {} samples", g.len(), w.len());
                    let (g, w) = if lead >= 0 { (&g[..], &w[lead as usize * 2..]) } else { (&g[(-lead) as usize * 2..], &w[..]) };
                    // After a seek both decoders start without the packets before: let them settle.
                    let settle = if from > 0.0 { 9600 } else { 0 };
                    let worst = g.iter().zip(w).skip(settle).map(|(a, b)| (*a as i32 - *b as i32).abs()).max().unwrap_or(0);
                    eprintln!("{name} sound from {from}: {} vs {} samples (ffmpeg {lead} frames off), worst {worst}", g.len(), w.len());
                    assert_eq!(g.len(), w.len(), "{name} from {from}: sample count");
                    assert!(worst <= 1, "{name} from {from}: off by {worst}");
                }
            }
        }
    }

    /// The player, thumbnails and probe on files whose edit list hides something, made by FFmpeg
    /// and by Captare, against the FFmpeg commands Captare ran: nothing hidden is shown or heard.
    #[test]
    fn cut_files_play_as_ffmpeg_plays_them() {
        use crate::convert::tests::{cuts, edit_sources, wanted_of_open_gops};
        let Some(ff) = crate::filter::reftool::ffmpeg() else { return };
        let mut bad = Vec::new();
        for source in edit_sources(&ff) {
            for f in cuts(&ff, &source) {
                let path = Path::new(&f);
                let name = path.file_name().unwrap().to_string_lossy().into_owned();
                for from in [0.0, 0.46, 1.1] {
                    // FFmpeg loses pictures of HEVC that counts on from one clip or part to the
                    // next, and right after a seek (`cut_files_show_what_ffmpeg_shows` has them).
                    let whole = wanted_of_open_gops(&name).is_none() && !(name.starts_with("hevcg12") && from > 0.0);
                    let ss = format!("{from:.3}");
                    let seek = if from > 0.0 { vec!["-v", "error", "-ss", &ss, "-i", &f] } else { vec!["-v", "error", "-i", &f] };
                    let theirs = |more: &[&str]| ff.run(&[&seek, more].concat());
                    // (Without `-fps_mode` FFmpeg shows a file that has no sound up to a picture
                    // too early after a seek: it leaves out the wait for the first one.)
                    let want = theirs(&["-an", "-sn", "-vf", "fps=25.0000,scale=80:48:flags=bicubic", "-fps_mode", "cfr", "-f", "rawvideo", "-pix_fmt", "bgra", "pipe:1"]);
                    let (got, frame) = (grab(path, from, (80, 48), 25.0), 80 * 48 * 4);
                    if whole && got != want {
                        let first = got.chunks(frame).zip(want.chunks(frame)).position(|(a, b)| a != b);
                        bad.push(format!("{name} from {from}: {} pictures, FFmpeg's {}, first other {first:?}", got.len() / frame, want.len() / frame));
                    }
                    let want = theirs(&["-frames:v", "1", "-vf", "scale=80:-2:flags=bicubic", "-f", "rawvideo", "-pix_fmt", "rgba", "pipe:1"]);
                    if whole && picture_at(path, from, 80).unwrap().map_or(Vec::new(), |p| p.2) != want {
                        bad.push(format!("{name}: thumbnail at {from}"));
                    }
                    if name.starts_with("silent") {
                        continue;
                    }
                    let want = theirs(&["-vn", "-sn", "-ac", "2", "-ar", "48000", "-f", "s16le", "pipe:1"]);
                    let mut got = Vec::new();
                    sound(path, from, &AtomicBool::new(false), &mut got).unwrap();
                    let s16 = |b: &[u8]| b.as_chunks::<2>().0.iter().map(|c| i16::from_le_bytes(*c) as i32).collect::<Vec<_>>();
                    let (g, w) = (s16(&got), s16(&want));
                    // (After a seek the decoders start without the packets before.)
                    let worst = g.iter().zip(&w).skip(if from > 0.0 { 9600 } else { 0 }).map(|(a, b)| (a - b).abs()).max().unwrap_or(0);
                    if g.len() != w.len() || worst > 1 {
                        bad.push(format!("{name} from {from}: {} samples, FFmpeg's {}, off by {worst}", g.len() / 2, w.len() / 2));
                    }
                }
                let copy = ff.run_log(&["-i", &f, "-t", "0", "-f", "null", "-"]);
                let line = copy.lines().find_map(|l| l.trim().strip_prefix("Duration: ")).unwrap().to_string();
                let secs = line.split(',').next().unwrap().split(':').fold(0.0, |s, p| s * 60.0 + p.parse::<f64>().unwrap());
                let info = crate::remux::probe(path).unwrap();
                if (info.duration_secs - secs).abs() > 1e-6 || info.has_audio == name.starts_with("silent") {
                    bad.push(format!("{name}: lasts {}, FFmpeg's {secs}", info.duration_secs));
                }
            }
        }
        assert!(bad.is_empty(), "{} differ:\n{}", bad.len(), bad.join("\n"));
    }
}
