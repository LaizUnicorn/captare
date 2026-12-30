//! Pictures decoded by Captare itself, for what the computer's own decoders lack or don't show
//! as FFmpeg does: VP8 and VP9 (libvpx), AV1 (dav1d), HEVC (libde265), MPEG-1 and MPEG-2
//! ([`crate::mpeg12`]), and MPEG-4 Part 2 ([`crate::mpeg4`]). Captare records or converts to three of these, so it can always open
//! them. Packets and times come from our own demuxers (FFmpeg's times, edit lists included).

use std::collections::{BTreeMap, VecDeque};
use std::path::Path;

use anyhow::{Result, anyhow, bail};
use captare_codecs::{dav1d, de265, vpx};

use crate::decode::{Picture, Pixels, VideoInfo};
use crate::demux::any::Demuxer;
use crate::demux::es::{Format, Frames};
use crate::demux::mpeg_video::{Guess, MpegVideo, Stamp};
use crate::{mpeg4, mpeg12};
use crate::types::{Codec, PixelFormat, Rational, Track, TrackKind, VideoFrame, annexb_nals, length_nals};

pub(crate) enum Dec {
    Vpx(vpx::Decoder),
    /// And the sequence header of the file's own header, given before the first packet.
    Av1(dav1d::Decoder, Vec<u8>),
    /// And the parameter sets of the file's header, and how many bytes each unit's length
    /// takes (none: start codes).
    Hevc(de265::Decoder, Vec<Vec<u8>>, Option<usize>),
    /// MPEG-1 and MPEG-2.
    Mpeg(Box<mpeg12::Decoder>),
    /// MPEG-4 Part 2.
    Mpeg4(Box<mpeg4::Decoder>),
}

impl Dec {
    /// `codec` is FFmpeg's name, `tag` the file's own.
    pub(crate) fn new(codec: &str, tag: &str, header: &[u8]) -> Result<Option<Dec>> {
        Ok(Some(match codec {
            "vp8" => Dec::Vpx(vpx::Decoder::new(vpx::Codec::Vp8)?),
            "vp9" => Dec::Vpx(vpx::Decoder::new(vpx::Codec::Vp9)?),
            // av1C: four bytes, then the headers.
            "av1" => Dec::Av1(dav1d::Decoder::new()?, header.get(4..).unwrap_or_default().to_vec()),
            "mpeg1video" | "mpeg2video" => Dec::Mpeg(Box::new(mpeg12::Decoder::new(codec == "mpeg2video", header))),
            "mpeg4" => Dec::Mpeg4(Box::new(mpeg4::Decoder::new(tag.as_bytes().try_into().unwrap_or_default(), header))),
            "hevc" => {
                let boxed = crate::colour::is_hvcc(header);
                let (sets, len) = crate::colour::hevc_extradata_nals(header);
                Dec::Hevc(de265::Decoder::new()?, sets.into_iter().map(<[u8]>::to_vec).collect(), boxed.then_some(len))
            }
            _ => return Ok(None),
        }))
    }

    /// The beginning of the file, of a part of its edit list, or the place a seek landed on.
    pub(crate) fn start(&mut self) {
        let given = match self {
            Dec::Vpx(_) => Ok(()),
            Dec::Av1(d, header) => {
                d.reset();
                d.decode(header, 0, &mut Vec::new())
            }
            Dec::Hevc(d, sets, _) => {
                d.reset().and_then(|_| d.headers(sets.iter().map(Vec::as_slice)))
            }
            // (It takes the header by itself.)
            Dec::Mpeg(d) => {
                d.flush();
                Ok(())
            }
            Dec::Mpeg4(d) => {
                d.flush();
                Ok(())
            }
        };
        if let Err(e) = given {
            // The stream mostly has them too.
            log::debug!("the file's own headers: {e:#}");
        }
    }

    pub(crate) fn decode(&mut self, data: &[u8], id: i64, out: &mut Vec<captare_codecs::Picture>) -> Result<()> {
        match self {
            // FFmpeg takes one picture a packet, the last.
            Dec::Vpx(d) => out.extend(d.decode(data, id)?.into_iter().next_back()),
            Dec::Av1(d, _) => d.decode(data, id, out)?,
            Dec::Hevc(d, _, len) => {
                let nals = match len {
                    Some(n) => length_nals(data, *n),
                    None => annexb_nals(data),
                };
                // The base layer, of streams with several.
                d.decode(nals.into_iter().filter(|n| n.len() > 2 && (n[0] & 1) << 5 | n[1] >> 3 == 0), id, out)?;
            }
            Dec::Mpeg(d) => out.extend(d.decode(data, id)),
            Dec::Mpeg4(d) => out.extend(d.decode(data, id)),
        }
        Ok(())
    }

    pub(crate) fn finish(&mut self, out: &mut Vec<captare_codecs::Picture>) -> Result<()> {
        match self {
            Dec::Vpx(_) => Ok(()),
            Dec::Av1(d, _) => d.finish(out),
            Dec::Hevc(d, ..) => d.finish(out),
            Dec::Mpeg(d) => {
                out.extend(d.finish());
                Ok(())
            }
            Dec::Mpeg4(d) => {
                out.extend(d.finish());
                Ok(())
            }
        }
    }
}

#[allow(clippy::large_enum_variant)] // one per open file
enum Source {
    /// And where the clips after the first begin, see [`crate::demux::clips`].
    File { demux: Demuxer, track: usize, tb: Rational, begins: Vec<i64>, guess: Guess },
    /// The first pictures of an MPEG transport or program stream.
    Stream(Box<Frames>),
    /// MPEG-1, MPEG-2 or MPEG-4 Part 2 in one of these or in an AVI.
    Mpeg(Box<MpegVideo>),
}

struct Given {
    data: Vec<u8>,
    time: f64,
    /// Which part of the edit list it is in, and whether FFmpeg decodes it without showing it.
    part: u32,
    hidden: bool,
    /// What [`MpegVideo::shown`] gets the time from.
    stamp: Stamp,
}

impl Source {
    fn next(&mut self) -> Result<Option<Given>> {
        match self {
            Source::File { demux, track, tb, begins, .. } => {
                while let Some((p, _)) = demux.next()? {
                    if p.track == *track {
                        let (part, hidden) = demux.last_packet();
                        // A clip joined on counts as another part.
                        let part = part + begins.partition_point(|b| *b <= p.dts) as u32;
                        return Ok(Some(Given { time: p.pts as f64 * tb.num as f64 / tb.den as f64, data: p.data, part, hidden, stamp: Stamp { pts: Some(p.pts), dts: Some(p.dts), duration: p.duration } }));
                    }
                }
                Ok(None)
            }
            Source::Stream(f) => Ok(f.next()?.map(|(data, time)| Given { data, time, part: 0, hidden: false, stamp: Stamp::default() })),
            Source::Mpeg(v) => Ok(v.next()?.map(|(data, stamp)| Given { data, time: 0.0, part: 0, hidden: false, stamp })),
        }
    }
}

pub struct SoftPictures {
    source: Source,
    dec: Dec,
    /// The format of the picture last given.
    pub info: VideoInfo,
    /// Pictures ready to be shown.
    ready: VecDeque<Picture>,
    /// The packets whose pictures haven't come out: their times and whether they are hidden.
    waiting: BTreeMap<i64, (f64, bool, Stamp)>,
    packets: i64,
    /// The last packet's times.
    stamp: Option<Stamp>,
    part: Option<u32>,
    /// The first packet of the next part.
    held: Option<Given>,
    started: bool,
    ended: bool,
    /// Whether any picture was decoded, and the last error of the decoder.
    decoded: bool,
    refused: Option<anyhow::Error>,
}

/// A decoder's picture as the scaler takes them.
fn frame(p: captare_codecs::Picture) -> Result<VideoFrame> {
    let (w, h) = (p.width, p.height);
    if p.rgb {
        if p.depth != 8 {
            bail!("RGB pictures of {} bits are not supported", p.depth);
        }
        // G, B, R.
        let mut px = Vec::with_capacity(w as usize * h as usize * 4);
        for ((g, b), r) in p.planes[0].iter().zip(&p.planes[1]).zip(&p.planes[2]) {
            px.extend_from_slice(&[*b, *g, *r, 255]);
        }
        return Ok(VideoFrame::bgra(w, h, px, 0));
    }
    let format = if p.planes.len() == 1 { PixelFormat::Gray { depth: p.depth } } else { PixelFormat::yuv(p.hsub, p.vsub, p.depth) };
    let strides = (0..p.planes.len()).map(|i| format.plane_bytes(w, h, i).0).collect();
    Ok(VideoFrame { format, width: w, height: h, planes: p.planes, strides, pts: 0 })
}

/// Whether a track's pictures are always decoded here: those in a format the computer's decoders
/// only give converted to 8-bit 4:2:0, or not at all.
///
/// So is MPEG-1 and MPEG-2: Windows' decoder loses pictures at the end and after seeks, or is
/// missing, and none gives FFmpeg's pictures. And HEVC, whole files too: in one that begins at a key
/// frame whose pictures count on (an "open GOP", as x265 makes them; any cut without encoding again
/// can), Windows' decoder leaves out pictures at every later one. Whether a file has such key frames
/// shows only when all of it is read, and ours is the faster one besides.
pub fn deeper(t: &Track, first: impl FnOnce() -> Option<Vec<u8>>) -> bool {
    let x = &t.extradata;
    match t.codec {
        Codec::Other => matches!(crate::remux::codec_name(t), "mpeg1video" | "mpeg2video" | "mpeg4"),
        Codec::Hevc => true,
        // av1C: more than 8 bits, 12 bits, gray, chroma halved across and down.
        Codec::Av1 if x.len() >= 4 && x[0] == 0x81 => x[2] & 0x7C != 0x0C,
        // The profile, in the first bits of each picture.
        Codec::Vp9 => first().and_then(|p| p.first().copied()).is_some_and(|b| b >> 6 == 2 && b & 0x30 != 0),
        _ => false,
    }
}

/// [`deeper`] for a file.
pub fn deeper_file(path: &Path) -> bool {
    let Ok(d) = Demuxer::open(path) else { return false };
    let Some(mut d) = d else {
        // (Windows' reader of transport streams may keep the last picture.)
        let hevc = || cfg!(windows) && Frames::open_video(path).is_ok_and(|f| f.is_some_and(|f| matches!(f.format, Format::Video("hevc"))));
        return MpegVideo::open(path).is_ok_and(|v| v.is_some()) || hevc();
    };
    let Some(i) = d.tracks().iter().position(|t| t.is_video()) else { return false };
    let t = d.tracks()[i].clone();
    deeper(&t, || {
        while let Ok(Some((p, _))) = d.next() {
            if p.track == i {
                return Some(p.data);
            }
        }
        None
    })
}

impl SoftPictures {
    /// `Ok(None)` when the first video track of `path` is in another format, or the container
    /// isn't one read here.
    pub fn open(path: &Path) -> Result<Option<SoftPictures>> {
        let (source, dec, (width, height), fps, codec) = match Demuxer::open(path)? {
            Some(demux) => {
                let Some(track) = demux.tracks().iter().position(|t| t.is_video()) else { return Ok(None) };
                let mut demux = demux;
                let begins = crate::demux::clips::begins(&mut demux, track);
                let t = &demux.tracks()[track];
                let TrackKind::Video { width, height, frame_rate } = t.kind else { return Ok(None) };
                let codec = crate::remux::codec_name(t);
                let Some(dec) = Dec::new(codec, &t.codec_tag, &t.extradata)? else { return Ok(None) };
                let tb = t.time_base;
                let fps = frame_rate.filter(|f| f.num > 0 && f.den > 0).map(|f| (f.num as u32, f.den as u32));
                (Source::File { demux, track, tb, begins, guess: Guess::default() }, dec, (width, height), fps, codec)
            }
            None => match Frames::open_video(path)? {
                Some(f) if matches!(f.format, Format::Video("hevc")) => {
                    let Some(dec) = Dec::new("hevc", "", &[])? else { return Ok(None) };
                    (Source::Stream(Box::new(f)), dec, (0, 0), Frames::stamped_rate(path), "hevc")
                }
                _ => {
                    let Some(v) = MpegVideo::open(path)? else { return Ok(None) };
                    let codec = v.codec;
                    let Some(dec) = Dec::new(codec, &v.tag, &v.header)? else { return Ok(None) };
                    let fps = v.fps();
                    (Source::Mpeg(Box::new(v)), dec, (0, 0), fps, codec)
                }
            },
        };
        let colour = crate::play::stream_facts(path).1.0;
        let info = VideoInfo {
            width,
            height,
            coded_width: width,
            coded_height: height,
            stride: width,
            offset_x: 0,
            offset_y: 0,
            fps,
            bt709: colour.is_some_and(|c| c.matrix == 1),
            full_range: colour.and_then(|c| c.full_range).unwrap_or(false),
            codec: codec.to_string(),
        };
        let mut p = SoftPictures { source, dec, info, ready: VecDeque::new(), waiting: BTreeMap::new(), packets: 0, stamp: None, part: None, held: None, started: false, ended: false, decoded: false, refused: None };
        match p.next()? {
            Some(first) => p.ready.push_front(first),
            None => return Err(anyhow!("no picture came out")),
        }
        // (A cut recording says it at its first key frame.)
        if let (None, Source::Mpeg(v)) = (p.info.fps, &p.source) {
            p.info.fps = v.fps();
        }
        if p.info.fps.is_none()
            && let (Some(a), Some(b)) = (p.ready.front().map(|p| p.time), p.peek_time()?)
            && b > a
        {
            // MPEG streams: the distance of the first two.
            let r = crate::convert::snap_rate(Rational::new((90_000.0 / (b - a)).round() as i64, 90_000));
            p.info.fps = Some((r.num as u32, r.den as u32));
        }
        Ok(Some(p))
    }

    /// The time of the second picture.
    fn peek_time(&mut self) -> Result<Option<f64>> {
        while self.ready.len() < 2 && !self.ended {
            self.step()?;
        }
        Ok(self.ready.get(1).map(|p| p.time))
    }

    /// The next picture, `None` at the end; [`SoftPictures::info`] is then its format.
    #[allow(clippy::should_implement_trait)] // fallible: not an Iterator
    pub fn next(&mut self) -> Result<Option<Picture>> {
        loop {
            if let Some(p) = self.ready.pop_front() {
                if let Pixels::Planes(f) = &p.pixels {
                    let i = &mut self.info;
                    (i.width, i.height, i.coded_width, i.coded_height, i.stride) = (f.width, f.height, f.width, f.height, f.width);
                }
                return Ok(Some(p));
            }
            if self.ended {
                return match self.refused.take() {
                    Some(e) if !self.decoded => Err(e),
                    _ => Ok(None),
                };
            }
            self.step()?;
        }
    }

    /// Takes in one packet, or the end.
    fn step(&mut self) -> Result<()> {
        if !std::mem::replace(&mut self.started, true) {
            self.dec.start();
        }
        let given = match self.held.take() {
            Some(g) => Some(g),
            None => self.source.next()?,
        };
        let mut out = Vec::new();
        let before = self.stamp;
        let result = match given {
            None => {
                self.ended = true;
                self.dec.finish(&mut out)
            }
            // Decoders begin anew with each part of an edit list.
            Some(g) if self.part.is_some_and(|p| p != g.part) => {
                self.part = Some(g.part);
                self.held = Some(g);
                self.started = false;
                self.dec.finish(&mut out)
            }
            Some(g) => {
                self.part = Some(g.part);
                self.packets += 1;
                self.stamp = Some(g.stamp);
                self.waiting.insert(self.packets, (g.time, g.hidden, g.stamp));
                // Those whose pictures never come (broken, or not meant to be shown).
                while self.waiting.len() > 256 {
                    self.waiting.pop_first();
                }
                self.dec.decode(&g.data, self.packets, &mut out)
            }
        };
        // FFmpeg reports a broken packet and goes on with the next one.
        if let Err(e) = result {
            log::warn!("{}: {e:#}", self.info.codec);
            self.refused = Some(e);
        }
        for p in out {
            self.decoded = true;
            let Some((mut time, hidden, stamp)) = self.waiting.remove(&p.id) else { continue };
            let by = self.stamp.filter(|_| !self.ended);
            match &mut self.source {
                Source::Mpeg(v) => time = v.shown(stamp, by, before),
                // (An AVI's pictures, copied to such a file, may be timed in the order they are stored in.)
                Source::File { tb, guess, .. } if !hidden && matches!(self.dec, Dec::Mpeg(_) | Dec::Mpeg4(_)) => time = guess.shown(stamp, by) as f64 * tb.num as f64 / tb.den as f64,
                _ => {}
            }
            // Pictures before the start (an edit list cutting into a GOP) are not shown. (In an MPEG
            // stream they are those stored before the first stamp.)
            let early = matches!(self.source, Source::Mpeg(_));
            if hidden || !early && time < -1e-6 {
                continue;
            }
            self.ready.push_back(Picture { interlaced: p.interlaced, pixels: Pixels::Planes(frame(p)?), time: if early { time } else { time.max(0.0) } });
        }
        if !self.started {
            self.waiting.clear();
        }
        Ok(())
    }

    /// Seconds, when the file says. (On Linux the discoverer tells.)
    #[cfg(windows)]
    pub fn duration(&self) -> Option<f64> {
        match &self.source {
            Source::File { demux, .. } => demux.duration(),
            Source::Stream(f) => f.duration.map(|d| d + self.info.frame()),
            Source::Mpeg(v) => v.duration().map(|d| d + self.info.frame()),
        }
    }

    /// To the keyframe at or before `secs`.
    pub fn seek(&mut self, secs: f64) -> Result<()> {
        self.ready.clear();
        self.waiting.clear();
        self.held = None;
        self.part = None;
        self.stamp = None;
        (self.started, self.ended) = (false, false);
        match &mut self.source {
            Source::File { demux, track, guess, .. } => {
                *guess = Guess::default();
                demux.seek_shown(secs, *track)
            }
            Source::Stream(f) => f.seek(secs),
            Source::Mpeg(v) => v.seek(secs),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicBool;

    use super::*;
    use crate::decode::Reader;
    use crate::decode::lacking::without;
    use crate::filter::reftool::ffmpeg;

    /// Everything decoded here.
    const ALL: &str = "vp8,vp9,av1,hevc,mpeg1video,mpeg2video,mpeg4";

    /// A picture's samples, planes one after the other.
    fn planar(p: &Picture) -> Vec<u8> {
        match &p.pixels {
            Pixels::Planes(f) => f.planes.concat(),
            Pixels::Nv12(_) => panic!("the system's decoder"),
        }
    }

    /// Where the system has no VP9 decoder the same pictures come out at the same times as
    /// FFmpeg gives: even and odd sizes, WebM and MP4, after an edit that cuts into a GOP, and
    /// when the size changes on the way.
    #[test]
    fn pictures_are_ffmpegs_without_the_systems_decoder() {
        let Some(ff) = ffmpeg() else { return };
        let clip = |name: &str, size: &str| {
            let f = ff.path(name);
            ff.run(&["-v", "error", "-f", "lavfi", "-i", &format!("testsrc2=size={size}:rate=30:duration=2"), "-f", "lavfi", "-i", "sine=duration=2:sample_rate=48000", "-c:v", "libvpx-vp9", "-b:v", "0", "-crf", "30", "-g", "25", "-pix_fmt", "yuv420p", "-c:a", "libopus", &f]);
            f
        };
        let (even, odd) = (clip("even.webm", "320x180"), clip("odd.webm", "321x181"));
        let cut = ff.path("cut.mp4");
        ff.run(&["-v", "error", "-ss", "0.5", "-i", &even, "-c", "copy", &cut]);
        for f in [&even, &odd, &cut] {
            let path = Path::new(f);
            let mut d = Demuxer::open_known(path).unwrap();
            let (track, tb) = d.tracks().iter().enumerate().find(|(_, t)| t.is_video()).map(|(i, t)| (i, t.time_base)).unwrap();
            let mut times = Vec::new();
            while let Some((p, _)) = d.next().unwrap() {
                if p.track == track && p.pts >= 0 {
                    times.push(p.pts as f64 * tb.num as f64 / tb.den as f64);
                }
            }
            let want = ff.run(&["-v", "error", "-c:v", "libvpx-vp9", "-i", f, "-map", "0:v", "-fps_mode", "passthrough", "-f", "rawvideo", "-pix_fmt", "yuv420p", "-"]);
            let (mut got, mut at) = (Vec::new(), Vec::new());
            without("vp9", || {
                let mut r = Reader::open(path, true, true).unwrap();
                assert!(r.audio.is_some() && r.video.as_ref().is_some_and(|v| v.codec == "vp9"), "{f}");
                while let Some(p) = r.next_picture().unwrap() {
                    got.extend(planar(&p));
                    at.push(p.time);
                }
                // To the keyframe before, then every picture from there.
                r.seek(1.2).unwrap();
                let first = r.next_picture().unwrap().unwrap().time;
                let mut n = 1;
                while r.next_picture().unwrap().is_some() {
                    n += 1;
                }
                assert!(first <= 1.2 && first > 0.2, "{f}: landed at {first}");
                assert_eq!(n, times.iter().filter(|t| **t >= first - 1e-6).count(), "{f}: pictures from {first}");
                let mut samples = 0;
                while let Some((s, _)) = r.next_sound().unwrap() {
                    samples += s.len();
                }
                assert!(samples > 0, "{f}: no sound after seeking");
            });
            assert!(at.len() == times.len() && at.iter().zip(&times).all(|(a, b)| (a - b).abs() < 1e-6), "{f}: pictures at {at:?}, not {times:?}");
            assert!(got == want, "{f}: the pictures differ");
            eprintln!("{f}: {} pictures", at.len());
            for (from, size, fps) in [(0.0, (160, 120), 25.0), (1.13, (333, 187), 10.0)] {
                let want = ff.run(&["-v", "error", "-ss", &format!("{from:.3}"), "-i", f, "-an", "-sn", "-vf", &format!("fps={fps:.4},scale={}:{}:flags=bicubic", size.0, size.1), "-f", "rawvideo", "-pix_fmt", "bgra", "pipe:1"]);
                let mut got = Vec::new();
                let mut take = |b: &[u8]| {
                    got.extend_from_slice(b);
                    true
                };
                without("vp9", || crate::play::pictures(path, from, size, fps, &AtomicBool::new(false), &mut take)).unwrap();
                assert!(got == want, "{f} from {from}: the player's pictures differ");
            }
            assert!(without("vp9", || crate::play::picture_at(path, 1.0, 100)).unwrap().is_some(), "{f}: thumbnail");
        }
        let list = ff.path("list.txt");
        std::fs::write(&list, format!("file '{even}'\nfile '{}'\n", clip("small.webm", "160x90"))).unwrap();
        let two = ff.path("two.webm");
        ff.run(&["-v", "error", "-f", "concat", "-safe", "0", "-i", &list, "-map", "0:v", "-c", "copy", &two]);
        let mut sizes = Vec::new();
        without("vp9", || {
            let mut r = Reader::open(Path::new(&two), true, false).unwrap();
            while let Some(p) = r.next_picture().unwrap() {
                let v = r.video.as_ref().unwrap();
                assert!(planar(&p).len() == (v.width * v.height * 3 / 2) as usize);
                sizes.push((v.width, v.height));
            }
        });
        assert!(sizes == [vec![(320, 180); 60], vec![(160, 90); 60]].concat(), "{sizes:?}");
    }

    /// Every codec, depth and chroma layout: the same pictures at the same times as FFmpeg,
    /// from the start and after seeks, with none of the system's decoders; and what the player
    /// shows of them.
    #[test]
    fn every_codec_gives_ffmpegs_pictures() {
        let Some(ff) = ffmpeg() else { return };
        let x265 = ["-c:v", "libx265", "-x265-params", "log-level=error:keyint=25"];
        let aom = ["-c:v", "libaom-av1", "-cpu-used", "8", "-row-mt", "1", "-crf", "35", "-g", "25"];
        let grain = ["-c:v", "libaom-av1", "-cpu-used", "6", "-crf", "40", "-g", "25", "-denoise-noise-level", "30"];
        let vp9 = ["-c:v", "libvpx-vp9", "-deadline", "realtime", "-cpu-used", "8", "-b:v", "0", "-crf", "35", "-g", "25"];
        let vp8 = ["-c:v", "libvpx", "-deadline", "realtime", "-cpu-used", "8", "-b:v", "600k", "-g", "25"];
        let cases: Vec<(&str, &str, &str, Vec<&str>)> = vec![
            ("8.webm", "320x180", "yuv420p", vp8.to_vec()),
            ("8odd.mkv", "321x181", "yuv420p", [&vp8[..], &["-auto-alt-ref", "1", "-lag-in-frames", "10"]].concat()),
            ("9.webm", "320x180", "yuv420p", vp9.to_vec()),
            ("9-444.webm", "321x181", "yuv444p", vp9.to_vec()),
            ("9-444.mp4", "320x180", "yuv444p", vp9.to_vec()),
            ("9-422.mkv", "321x181", "yuv422p", vp9.to_vec()),
            ("9-440.mkv", "321x181", "yuv440p", vp9.to_vec()),
            ("9-rgb.mkv", "320x180", "gbrp", vp9.to_vec()),
            ("a.mp4", "320x180", "yuv420p", aom.to_vec()),
            ("a-odd.webm", "321x181", "yuv420p", aom.to_vec()),
            ("a-10.mp4", "321x181", "yuv420p10le", aom.to_vec()),
            ("a-444.mkv", "321x181", "yuv444p", aom.to_vec()),
            ("a-444-10.mkv", "320x180", "yuv444p10le", aom.to_vec()),
            ("a-422-10.mkv", "320x180", "yuv422p10le", aom.to_vec()),
            ("a-12.mkv", "320x180", "yuv420p12le", aom.to_vec()),
            ("a-gray.mp4", "320x180", "gray", aom.to_vec()),
            ("a-gray10.mkv", "320x180", "gray10le", aom.to_vec()),
            ("a-rgb.mkv", "320x180", "gbrp", aom.to_vec()),
            ("a-grain.mp4", "320x180", "yuv420p", grain.to_vec()),
            ("a-grain10.mkv", "322x182", "yuv420p10le", grain.to_vec()),
            ("h.mp4", "320x180", "yuv420p", x265.to_vec()),
            ("h-hvc1.mp4", "322x182", "yuv420p", [&x265[..], &["-tag:v", "hvc1"]].concat()),
            ("h-odd.mkv", "321x181", "yuv420p", x265.to_vec()),
            ("h-10.mp4", "322x182", "yuv420p10le", x265.to_vec()),
            ("h-10.mkv", "320x180", "yuv420p10le", x265.to_vec()),
            ("h-12.mkv", "320x180", "yuv420p12le", x265.to_vec()),
            ("h-422.mkv", "320x180", "yuv422p", x265.to_vec()),
            ("h-422-10.mkv", "320x180", "yuv422p10le", x265.to_vec()),
            ("h-444.mkv", "321x181", "yuv444p", x265.to_vec()),
            ("h-444-10.mp4", "320x180", "yuv444p10le", x265.to_vec()),
            ("h-gray.mkv", "320x180", "gray", x265.to_vec()),
            ("h-rgb.mkv", "320x180", "gbrp", x265.to_vec()),
            ("h-lossless.mkv", "320x180", "yuv420p", ["-c:v", "libx265", "-x265-params", "log-level=error:lossless=1"].to_vec()),
            ("h-tools.mkv", "640x360", "yuv420p", ["-c:v", "libx265", "-preset", "veryslow", "-x265-params", "log-level=error:keyint=30:tskip=1:wpp=1:slices=2:amp=1:rect=1:weightb=1:cu-lossless=1:limit-tu=0:bframes=8:b-pyramid=1:scaling-list=default:constrained-intra=1"].to_vec()),
            ("h-open.mkv", "640x360", "yuv420p", ["-c:v", "libx265", "-x265-params", "log-level=error:keyint=20:min-keyint=20:open-gop=1:bframes=4:ctu=16"].to_vec()),
            ("h-intra.mkv", "320x180", "yuv420p10le", ["-c:v", "libx265", "-x265-params", "log-level=error:keyint=1"].to_vec()),
            ("h-small.mkv", "64x66", "yuv420p", x265.to_vec()),
            ("h-slices.mkv", "640x360", "yuv420p10le", ["-c:v", "libx265", "-x265-params", "log-level=error:slices=5:keyint=40:deblock=6,-6"].to_vec()),
            ("h-weights.mkv", "640x360", "yuv420p", ["-vf", "fade=in:0:40", "-c:v", "libx265", "-x265-params", "log-level=error:weightp=1:weightb=1:ref=5:bframes=8:crf=18"].to_vec()),
            ("h-fine.mkv", "321x181", "yuv444p12le", ["-c:v", "libx265", "-x265-params", "log-level=error:crf=4:tskip=1:rdoq-level=0:qg-size=8:aq-mode=3"].to_vec()),
            ("h.ts", "320x180", "yuv420p", x265.to_vec()),
            ("h-10.ts", "322x182", "yuv420p10le", x265.to_vec()),
        ];
        let only = std::env::var("CAPTARE_TEST_ONLY").unwrap_or_default();
        let mut bad = Vec::new();
        for (name, size, pix, args) in cases.into_iter().filter(|c| only.is_empty() || only.split(',').any(|o| o == c.0)) {
            let f = ff.path(name);
            ff.run(&[&["-v", "error", "-f", "lavfi", "-i", &format!("testsrc2=size={size}:rate=30:duration=2,noise=alls=6:allf=t"), "-f", "lavfi", "-i", "sine=duration=2:sample_rate=48000", "-pix_fmt", pix][..], &args, &["-c:a", if name.ends_with(".ts") { "aac" } else { "libopus" }, &f]].concat());
            let text = same_as_ffmpeg(&ff, &f, pix);
            eprintln!("{name} {size} {pix}: {}", if text.is_empty() { "same" } else { &text });
            if !text.is_empty() {
                bad.push(format!("{name}: {text}"));
            }
        }
        assert!(bad.is_empty(), "{bad:#?}");
    }

    /// MPEG-1 and MPEG-2 in every container that is read here: FFmpeg's pictures at FFmpeg's
    /// times, also those the container gives no time. With and without B-pictures, interlaced, in
    /// 4:2:2, with fields that are repeated (as films on DVDs have them), open groups of pictures,
    /// and with sound beside them.
    #[test]
    fn mpeg_is_ffmpegs_in_every_container() {
        let Some(ff) = ffmpeg() else { return };
        let only = std::env::var("CAPTARE_TEST_ONLY").unwrap_or_default();
        let mut bad = Vec::new();
        let kinds: [(&str, &str, &str, &str, &[&str]); 12] = [
            ("1", "mpeg1video", "320x180", "yuv420p", &["-bf", "2"]),
            ("1-no-b", "mpeg1video", "322x182", "yuv420p", &[]),
            ("4", "mpeg4", "320x180", "yuv420p", &["-bf", "2"]),
            // (Not `-mpeg_quant`, which FFmpeg's faster ways round differently.)
            ("4-no-b", "mpeg4", "322x182", "yuv420p", &[]),
            ("4-tools", "mpeg4", "320x240", "yuv420p", &["-bf", "1", "-flags", "+qpel+mv4+aic"]),
            ("2", "mpeg2video", "320x180", "yuv420p", &["-bf", "2"]),
            ("2-no-b", "mpeg2video", "321x181", "yuv420p", &[]),
            ("2-low", "mpeg2video", "320x180", "yuv420p", &["-flags", "+low_delay"]),
            ("2-inter", "mpeg2video", "720x480", "yuv420p", &["-bf", "2", "-flags", "+ildct+ilme", "-alternate_scan", "1", "-vf", "setfield=tff"]),
            ("2-422", "mpeg2video", "320x180", "yuv422p", &["-bf", "1", "-intra_vlc", "1", "-non_linear_quant", "1", "-qmax", "28"]),
            ("2-closed", "mpeg2video", "320x180", "yuv420p", &["-bf", "3", "-flags", "+cgop", "-sc_threshold", "1000000000"]),
            ("2-film", "mpeg2video", "320x240", "yuv420p", &["-bf", "2", "-flags", "+ildct"]),
        ];
        for (kind, codec, size, pix, args) in kinds {
            let raw = ff.path("a.m2v");
            let source = format!("testsrc2=size={size}:rate=30000/1001:duration=3,noise=alls=6:allf=t");
            // (The file depends on the thread count, by default on how many cores there are. At 5
            // "4-tools" has samples FFmpeg's faster decoding rounds differently.)
            ff.run(&[&["-v", "error", "-f", "lavfi", "-i", &source, "-pix_fmt", pix, "-c:v", codec, "-threads", "5", "-g", "15", "-qscale:v", "4"][..], args, &["-f", if codec == "mpeg4" { "m4v" } else { codec }, &raw]].concat());
            if kind == "2-film" {
                // Every other picture shows its first field again: 2:3 pulldown.
                let mut b = std::fs::read(&raw).unwrap();
                let mut n = 0;
                for i in 0..b.len() - 9 {
                    if b[i..i + 4] == [0, 0, 1, 0xB5] && b[i + 4] >> 4 == 8 {
                        (b[i + 7], b[i + 8]) = (b[i + 7] & !2 | (n & 1) << 1, b[i + 8] | 0x80);
                        n += 1;
                    }
                }
                std::fs::write(&raw, b).unwrap();
            }
            for (ext, more) in [
                ("ts", &["-c:a", "ac3"][..]),
                ("m2ts", &["-c:a", "mp2"]),
                ("mpg", &["-c:a", "mp2"]),
                ("vob", &["-c:a", "ac3"]),
                ("silent.mpg", &["-an"]),
                ("silent.ts", &["-an"]),
                ("mkv", &["-c:a", "ac3"]),
                ("mp4", &["-c:a", "aac"]),
                ("mov", &["-c:a", "pcm_s16le"]),
                ("avi", &["-c:a", "mp2"]),
            ] {
                let name = format!("{kind}.{ext}");
                if !only.is_empty() && !only.split(',').any(|o| o == name) {
                    continue;
                }
                let f = ff.path(&name);
                // (Files in between get times; a bare stream has none.)
                ff.run(&[&["-v", "error", "-fflags", "+genpts", "-r", "30000/1001", "-i", &raw, "-f", "lavfi", "-i", "sine=duration=3:sample_rate=48000", "-c:v", "copy"][..], more, &[&f]].concat());
                let text = if ext == "avi" { avi_is_in_time(&ff, &f, pix) } else { same_as_ffmpeg(&ff, &f, pix) };
                eprintln!("{name}: {}", if text.is_empty() { "same" } else { &text });
                if !text.is_empty() {
                    bad.push(format!("{name}: {text}"));
                }
            }
        }
        assert!(bad.is_empty(), "{bad:#?}");
    }

    /// The same for an AVI, whose pictures FFmpeg shows one too late when they were stored in
    /// another order: here they are where they were.
    fn avi_is_in_time(ff: &crate::filter::reftool::RefFfmpeg, f: &str, pix: &str) -> String {
        let want = ff.run(&["-v", "error", "-cpuflags", "0", "-i", f, "-map", "0:v", "-fps_mode", "passthrough", "-f", "rawvideo", "-pix_fmt", pix, "-"]);
        let mut bad = String::new();
        without(ALL, || {
            let mut r = Reader::open(Path::new(f), true, true).unwrap();
            assert!(r.audio.is_some());
            let mut all = Vec::new();
            while let Some(p) = r.next_picture().unwrap() {
                all.push((p.time, planar(&p)));
            }
            // The places they are stored at, as many frames from the beginning.
            let crc = ff.run(&["-v", "error", "-i", f, "-map", "0:v", "-c", "copy", "-f", "framecrc", "-"]);
            let mut places: Vec<f64> = String::from_utf8_lossy(&crc).lines().filter_map(|l| l.strip_prefix("0,")).map(|l| l.split(',').next().unwrap().trim().parse::<f64>().unwrap() * 1001.0 / 30000.0).collect();
            places.sort_by(f64::total_cmp);
            if all.len() != places.len() || all.iter().zip(&places).any(|(p, t)| (p.0 - t).abs() > 1e-6) {
                bad += &format!("pictures at {:?}; ", all.iter().map(|a| a.0).collect::<Vec<_>>());
            }
            if all.iter().map(|a| &a.1[..]).collect::<Vec<_>>().concat() != want {
                bad += &format!("{} pictures differ; ", all.len());
            }
            for to in [1.2, 0.3, 2.9, 0.0] {
                r.seek(to).unwrap();
                let (mut n, mut first) = (0, None);
                while let Some(p) = r.next_picture().unwrap() {
                    first.get_or_insert(p.time);
                    n += 1;
                    if p.time >= to && all.iter().all(|a| (a.0 - p.time).abs() > 1e-6 || a.1 != planar(&p)) {
                        bad += &format!("after seeking to {to}: {} differs; ", p.time);
                    }
                }
                let first = first.unwrap_or(99.0);
                if first > to || n != all.iter().filter(|a| a.0 >= first - 1e-6).count() {
                    bad += &format!("seeking to {to}: {n} pictures from {first}; ");
                }
            }
        });
        bad
    }

    /// Captare's own files: recordings in HEVC, by x265 and by each HEVC encoder this computer's
    /// graphics have, and conversions into every video format it makes.
    #[test]
    fn captares_own_files_are_decoded_as_ffmpeg_does() {
        use crate::convert::{Options, Preset, convert};
        use crate::encode::{Container, Encoder, Kind, Settings};
        use crate::record::{Format, Output};
        let Some(ff) = ffmpeg() else { return };
        let mut files: Vec<(String, String)> = Vec::new();
        for (w, h) in [(322u32, 182u32), (1366, 768)] {
            let size = format!("{w}x{h}");
            let bgra = ff.run(&["-v", "error", "-f", "lavfi", "-i", &format!("testsrc2=size={size}:rate=30:duration=2"), "-f", "rawvideo", "-pix_fmt", "bgra", "-"]);
            for (name, format) in [("x265.mp4", Format::Mp4 { faststart: true }), ("x265.mkv", Format::Matroska)] {
                let f = ff.path(&format!("{w}-{name}"));
                let s = Settings { kind: Kind::X265, width: w, height: h, fps: 30, quality: 23, preset: "veryfast".into(), realtime: true, cpu_used: 8, gop: Some(60), container: Container::of(format) };
                let mut o = Output::new(Path::new(&f), format, w, h, 30, Some(Encoder::new(&s).unwrap())).unwrap();
                for (i, p) in bgra.chunks_exact((w * h * 4) as usize).enumerate() {
                    o.write(p, i as i64).unwrap();
                }
                o.finish().unwrap();
                files.push((format!("{size} {name}"), f));
            }
            #[cfg(windows)]
            {
                use crate::win::mft::{HwEncoder, HwSettings, vendors};
                let nv12 = ff.run(&["-v", "error", "-f", "lavfi", "-i", &format!("testsrc2=size={size}:rate=30:duration=2"), "-f", "rawvideo", "-pix_fmt", "nv12", "-"]);
                for vendor in vendors(true) {
                    let Ok(mut e) = HwEncoder::new(&HwSettings { vendor, hevc: true, width: w, height: h, fps: 30, quality: 23, gop: 60 }) else { continue };
                    let mut stream = Vec::new();
                    for (i, p) in nv12.chunks_exact((w * h * 3 / 2) as usize).enumerate() {
                        e.encode(p, i as i64 * 333_333, 333_333, false).unwrap();
                        stream.extend(std::iter::from_fn(|| e.take()).flat_map(|p| p.data));
                    }
                    e.finish().unwrap();
                    stream.extend(std::iter::from_fn(|| e.take()).flat_map(|p| p.data));
                    let raw = ff.file(&format!("{w}-{vendor:?}.hevc"), &stream);
                    let f = ff.path(&format!("{w}-{vendor:?}.mkv"));
                    ff.run(&["-v", "error", "-r", "30", "-i", &raw, "-c", "copy", &f]);
                    files.push((format!("{size} {} (HEVC)", e.name), f));
                }
            }
            let from = files.iter().find(|f| f.0 == format!("{size} x265.mp4")).unwrap().1.clone();
            for (preset, ext) in [(Preset::Mp4H265, "mp4"), (Preset::WebmAv1, "webm"), (Preset::WebmVp9, "webm")] {
                let f = ff.path(&format!("{w}-{preset:?}.{ext}"));
                without(ALL, || convert(Path::new(&from), Path::new(&f), &Options::new(preset), &mut |_| {}, &AtomicBool::new(false))).unwrap();
                files.push((format!("{size} converted to {preset:?}"), f));
            }
        }
        let mut bad = Vec::new();
        for (name, f) in &files {
            let text = same_as_ffmpeg(&ff, f, "yuv420p");
            eprintln!("{name}: {}", if text.is_empty() { "same" } else { &text });
            if !text.is_empty() {
                bad.push(format!("{name}: {text}"));
            }
        }
        assert!(bad.is_empty(), "{bad:#?}");
    }

    /// Damaged video of every kind: bytes and bits changed, zeroed, cut out, put in, packets
    /// left out, swapped and taken from another file of the codec, the header too. Pictures
    /// or errors, in a bounded time; nothing read or written where it should not be (the
    /// crash would end the test; run with AddressSanitizer, it sees more:
    /// see docs/development.md). `CAPTARE_TEST_ROUNDS` runs more, `CAPTARE_TEST_SEED` starts
    /// elsewhere, and the round being run is written to `CAPTARE_TEST_KEEP`.
    #[test]
    fn damaged_video_is_harmless() {
        let Some(ff) = ffmpeg() else { return };
        let number = |name: &str, or: u64| std::env::var(name).ok().and_then(|v| v.parse().ok()).unwrap_or(or);
        let x265 = ["-c:v", "libx265", "-x265-params", "log-level=error:keyint=6:bframes=2"];
        let tools = ["-c:v", "libx265", "-preset", "slower", "-x265-params", "log-level=error:keyint=8:tskip=1:wpp=1:slices=2:amp=1:rect=1:weightb=1:cu-lossless=1:bframes=4:scaling-list=default:constrained-intra=1"];
        let pcm = ["-c:v", "libx265", "-x265-params", "log-level=error:lossless=1:keyint=4"];
        let aom = ["-c:v", "libaom-av1", "-cpu-used", "6", "-crf", "35", "-g", "8"];
        let grain = ["-c:v", "libaom-av1", "-cpu-used", "6", "-crf", "40", "-g", "8", "-denoise-noise-level", "30"];
        let tiles = ["-c:v", "libaom-av1", "-cpu-used", "8", "-tiles", "2x2", "-g", "8"];
        let vp9 = ["-c:v", "libvpx-vp9", "-deadline", "good", "-cpu-used", "4", "-b:v", "0", "-crf", "35", "-g", "8"];
        let vp8 = ["-c:v", "libvpx", "-deadline", "good", "-cpu-used", "4", "-b:v", "400k", "-g", "8", "-auto-alt-ref", "1", "-lag-in-frames", "5"];
        let mpeg2 = ["-c:v", "mpeg2video", "-b:v", "600k", "-g", "8", "-bf", "2"];
        let fields = ["-c:v", "mpeg2video", "-b:v", "900k", "-g", "8", "-bf", "2", "-flags", "+ilme+ildct", "-alternate_scan", "1", "-non_linear_quant", "1", "-qmax", "28", "-intra_vlc", "1"];
        let mpeg1 = ["-c:v", "mpeg1video", "-b:v", "500k", "-g", "8", "-bf", "2"];
        let mpeg4 = ["-c:v", "mpeg4", "-b:v", "500k", "-g", "8", "-bf", "2", "-flags", "+qpel+mv4+aic", "-data_partitioning", "1", "-ps", "300"];
        let fields4 = ["-c:v", "mpeg4", "-b:v", "500k", "-g", "8", "-bf", "2", "-flags", "+ilme+ildct", "-mpeg_quant", "1"];
        let files: [(&str, &str, &[&str]); 28] = [
            ("160x96", "yuv420p", &x265), ("130x66", "yuv420p10le", &x265), ("96x96", "yuv422p10le", &x265), ("100x70", "yuv444p", &x265), ("160x96", "yuv444p12le", &x265), ("64x64", "gray", &x265),
            ("200x120", "yuv420p", &tools), ("160x96", "yuv420p10le", &tools), ("96x64", "yuv444p", &tools), ("96x64", "yuv420p", &pcm),
            ("160x96", "yuv420p", &aom), ("131x67", "yuv420p10le", &aom), ("96x96", "yuv444p", &aom), ("64x64", "gray", &aom), ("160x96", "yuv420p", &grain), ("160x96", "yuv420p10le", &grain), ("256x256", "yuv420p", &tiles),
            ("160x96", "yuv420p", &vp9), ("131x67", "yuv444p", &vp9), ("96x64", "yuv422p", &vp9),
            ("160x96", "yuv420p", &vp8), ("131x67", "yuv420p", &vp8),
            ("160x96", "yuv420p", &mpeg2), ("130x67", "yuv422p", &fields), ("160x96", "yuv420p", &fields), ("131x67", "yuv420p", &mpeg1),
            ("131x67", "yuv420p", &mpeg4), ("160x96", "yuv420p", &fields4),
        ];
        type Clip = (&'static str, Vec<u8>, Vec<Vec<u8>>);
        let clips: Vec<Clip> = files
            .iter()
            .enumerate()
            .map(|(i, (size, pix, args))| {
                let f = ff.path(&format!("{i}.mkv"));
                ff.run(&[&["-v", "error", "-f", "lavfi", "-i", &format!("testsrc2=size={size}:rate=30:duration=0.5,noise=alls=12:allf=t"), "-pix_fmt", pix][..], args, &[&f]].concat());
                let mut d = Demuxer::open_known(Path::new(&f)).unwrap();
                let t = d.tracks()[0].clone();
                let mut packets = Vec::new();
                while let Some((p, _)) = d.next().unwrap() {
                    packets.push(p.data);
                }
                (crate::remux::codec_name(&t), t.extradata, packets)
            })
            .collect();
        let keep = std::env::var("CAPTARE_TEST_KEEP").ok();
        let only = std::env::var("CAPTARE_TEST_ONLY").ok();
        let from = number("CAPTARE_TEST_SEED", 0);
        let (mut pictures, mut errors) = (0u64, 0u64);
        for round in from..from + 600 * number("CAPTARE_TEST_ROUNDS", 1) {
            let mut x = round.wrapping_add(1).wrapping_mul(0x9E37_79B9_7F4A_7C15);
            let mut rand = |n: usize| -> usize {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                (x >> 16) as usize % n.max(1)
            };
            let which = rand(clips.len());
            let (codec, mut header, mut packets) = clips[which].clone();
            if only.as_ref().is_some_and(|o| *o != codec) {
                continue;
            }
            if let Some(k) = &keep {
                std::fs::write(k, format!("{round} {} {:?}", codec, files[which])).unwrap();
            }
            for _ in 0..1 + rand(6) {
                let other = &clips[rand(clips.len())];
                let i = rand(packets.len());
                if rand(12) == 0 {
                    let k = rand(header.len());
                    header.get_mut(k).into_iter().for_each(|b| *b = rand(256) as u8);
                    continue;
                }
                match rand(14) {
                    0 if packets.len() > 1 => drop(packets.remove(i)),
                    1 => {
                        let j = rand(packets.len());
                        packets.swap(i, j);
                    }
                    2 | 3 if other.0 == codec => packets.insert(i, other.2[rand(other.2.len())].clone()),
                    4 if other.0 == codec => {
                        let k = rand(other.2.len());
                        packets.truncate(i);
                        packets.extend_from_slice(&other.2[k..]);
                        if rand(2) == 0 {
                            header = other.1.clone();
                        }
                    }
                    _ => {
                        let Some(p) = packets.get_mut(i).filter(|p| !p.is_empty()) else { continue };
                        // Headers more often than chance would have it.
                        let reach = if rand(2) == 0 { p.len().min(48) } else { p.len() };
                        match rand(8) {
                            0 => p.truncate(rand(reach)),
                            1 => {
                                let (a, n) = (rand(reach), rand(40));
                                let end = (a + n).min(p.len());
                                p.drain(a..end);
                            }
                            2 => {
                                let (a, n, v) = (rand(reach), rand(40), [0, 0xFF, 0x55][rand(3)]);
                                p.splice(a..a, std::iter::repeat_n(v, n));
                            }
                            3 => {
                                let (a, n, v) = (rand(reach), rand(60), [0, 0xFF][rand(2)]);
                                p.iter_mut().skip(a).take(n).for_each(|b| *b = v);
                            }
                            4 => {
                                for _ in 0..1 + rand(20) {
                                    let k = rand(reach);
                                    p[k] = rand(256) as u8;
                                }
                            }
                            _ => {
                                for _ in 0..1 + rand(4) {
                                    let k = rand(reach);
                                    p[k] ^= 1 << rand(8);
                                }
                            }
                        }
                    }
                }
            }
            let began = std::time::Instant::now();
            let mut d = Dec::new(codec, "", &header).unwrap().unwrap();
            d.start();
            let mut out = Vec::new();
            let again = rand(packets.len() * 3);
            for (i, p) in packets.iter().enumerate() {
                // A seek on the way.
                if i == again {
                    d.start();
                }
                errors += d.decode(p, i as i64, &mut out).is_err() as u64;
            }
            // Now and then closed with pictures still on their way.
            if rand(8) > 0 {
                errors += d.finish(&mut out).is_err() as u64;
            }
            drop(d);
            for p in out {
                let (w, h) = (p.width, p.height);
                if let Ok(f) = frame(p) {
                    for (i, plane) in f.planes.iter().enumerate() {
                        let (bytes, rows) = f.format.plane_bytes(w, h, i);
                        assert_eq!(plane.len(), bytes * rows, "round {round}: plane {i} of {w}x{h} {:?}", f.format);
                    }
                    pictures += 1;
                }
            }
            assert!(began.elapsed().as_secs() < 60, "round {round} took {:?}", began.elapsed());
        }
        eprintln!("{pictures} pictures, {errors} errors");
        assert!(only.is_some() || (pictures > 1000 && errors > 100), "{pictures} pictures, {errors} errors");
    }

    /// The same for the files in `CAPTARE_TEST_FILES` (`path|pixel format;...`).
    #[test]
    #[ignore = "needs files"]
    fn given_files_are_ffmpegs() {
        let Some(ff) = ffmpeg() else { return };
        for f in std::env::var("CAPTARE_TEST_FILES").unwrap_or_default().split(';').filter(|f| !f.is_empty()) {
            let (f, pix) = f.split_once('|').unwrap_or((f, "yuv420p"));
            let text = same_as_ffmpeg(&ff, f, pix);
            eprintln!("{f} {pix}: {}", if text.is_empty() { "same" } else { &text });
        }
    }

    /// How fast the files in `CAPTARE_TEST_FILES` are decoded.
    #[test]
    #[ignore = "speed"]
    fn speed() {
        for f in std::env::var("CAPTARE_TEST_FILES").unwrap_or_default().split(';').filter(|f| !f.is_empty()) {
            let mut v = SoftPictures::open(Path::new(f)).unwrap().unwrap();
            let t = std::time::Instant::now();
            let mut n = 0;
            while v.next().unwrap().is_some() {
                n += 1;
            }
            eprintln!("{f}: {} pictures, {:.0} a second", n, n as f64 / t.elapsed().as_secs_f64());
        }
    }

    /// What differs from FFmpeg's pictures, their times and what the player shows.
    fn same_as_ffmpeg(ff: &crate::filter::reftool::RefFfmpeg, f: &str, pix: &str) -> String {
        let path = Path::new(f);
        let mut bad = String::new();
        let pix = if pix == "gbrp" { "bgra" } else { pix };
        let want = ff.run(&["-v", "error", "-cpuflags", "0", "-i", f, "-map", "0:v", "-fps_mode", "passthrough", "-f", "rawvideo", "-pix_fmt", pix, "-"]);
        let crc = ff.run(&["-v", "error", "-i", f, "-map", "0:v", "-map", "0:a?", "-c:a", "copy", "-fps_mode", "passthrough", "-enc_time_base:v", "1:90000", "-f", "framecrc", "-"]);
        let times: Vec<f64> = String::from_utf8_lossy(&crc).lines().filter_map(|l| l.strip_prefix("0,")).map(|l| l.split(',').nth(1).unwrap().trim().parse::<f64>().unwrap() / 90000.0).collect();
        let size = want.len() / times.len();
        without(ALL, || {
            let mut r = match Reader::open(path, true, false) {
                Ok(r) => r,
                Err(e) => {
                    bad += &format!("{e:#}");
                    return;
                }
            };
            let mut all = Vec::new();
            while let Some(p) = r.next_picture().unwrap() {
                all.push((p.time, planar(&p)));
            }
            if all.len() != times.len() || all.iter().zip(&times).any(|(a, b)| (a.0 - b).abs() > 1.1e-3) {
                bad += &format!("{} pictures at {:?}, not {} at {times:?}; ", all.len(), all.iter().map(|a| a.0).collect::<Vec<_>>(), times.len());
            }
            let wrong: Vec<usize> = all.iter().zip(want.chunks_exact(size)).enumerate().filter(|(_, (a, b))| a.1 != *b).map(|(i, _)| i).collect();
            if !wrong.is_empty() {
                let i = wrong[0];
                let (a, b) = (&all[i].1, &want[i * size..][..size]);
                bad += &format!("{} pictures differ, first {i}: {} bytes not {}, {} samples, at most {}; ", wrong.len(), a.len(), b.len(), a.iter().zip(b).filter(|(a, b)| a != b).count(), a.iter().zip(b).map(|(a, b)| a.abs_diff(*b)).max().unwrap());
            }
            for to in [1.2, 0.3, 1.9, 0.0] {
                r.seek(to).unwrap();
                let (mut at, mut last) = (None, -1.0);
                let mut n = 0;
                while let Some(p) = r.next_picture().unwrap() {
                    let far = |i: &usize| (all[*i].0 - p.time).abs();
                    let i = (0..all.len()).filter(|i| far(i) < 1e-3).min_by(|a, b| far(a).total_cmp(&far(b))).unwrap_or(usize::MAX);
                    // Pictures before the asked time are dropped: those may lack what they refer to.
                    if p.time >= to - 1e-3 && all.get(i).is_none_or(|a| a.1 != planar(&p)) {
                        bad += &format!("after seeking to {to}: {} differs; ", p.time);
                    }
                    if p.time <= last {
                        bad += &format!("after seeking to {to}: {} after {last}; ", p.time);
                    }
                    last = p.time;
                    at.get_or_insert(p.time);
                    n += (p.time >= to - 1e-3) as usize;
                }
                if at.is_none_or(|a| a > to.max(times[0]) + 1e-3) || n != times.iter().filter(|t| **t >= to - 1e-3).count() {
                    bad += &format!("seeking to {to}: landed at {at:?}, {n} pictures; ");
                }
            }
            for (from, size, fps) in [(0.0, (160, 120), 25.0), (1.13, (333, 187), 10.0)] {
                let filter = format!("fps={fps:.4},scale={}:{}:flags=bicubic", size.0, size.1);
                // In MPEG streams FFmpeg's seeking lands on a later keyframe and misses pictures,
                // even from 0: decoded from the beginning instead.
                // (`bitexact`: without it FFmpeg's faster MPEG-4 decoding rounds a few samples of
                // quarter-sample motion off by one from its own plain one.)
                let streamed = [".ts", ".m2ts", ".mpg", ".vob"].iter().any(|e| f.ends_with(e));
                let (seek, filter) = if streamed { (vec![], format!("trim=start={from},setpts=PTS-{from}/TB,{filter}")) } else { (vec!["-ss".to_string(), format!("{from:.3}")], filter) };
                let seek: Vec<&str> = seek.iter().map(String::as_str).collect();
                let want = ff.run(&[&["-v", "error", "-cpuflags", "-avx512-avx512icl", "-flags", "+bitexact"], &seek[..], &["-i", f, "-sn", "-map", "0:v", "-vf", &filter, "-f", "rawvideo", "-pix_fmt", "bgra", "pipe:1", "-map", "0:a?", "-f", "null", "-"]].concat());
                let mut got = Vec::new();
                let mut take = |b: &[u8]| {
                    got.extend_from_slice(b);
                    true
                };
                crate::play::pictures(path, from, size, fps, &AtomicBool::new(false), &mut take).unwrap();
                // (How long the last picture is shown is taken from the one before here. When they
                // differ, FFmpeg shows it once more.)
                let again = f.contains("film") && want.starts_with(&got) && want.len() == got.len() + size.0 as usize * size.1 as usize * 4;
                if got != want && !again {
                    let frame = size.0 as usize * size.1 as usize * 4;
                    bad += &format!("player from {from}: {} pictures not {}, at most {}; ", got.len() / frame, want.len() / frame, got.iter().zip(&want).map(|(a, b)| a.abs_diff(*b)).max().unwrap_or(0));
                }
            }
            if crate::play::picture_at(path, 1.0, 100).unwrap().is_none() {
                bad += "no thumbnail; ";
            }
        });
        bad
    }

    /// A broken packet costs its pictures, not the file; a file of nothing else is an error.
    #[test]
    fn broken_packets_are_passed_over() {
        let Some(ff) = ffmpeg() else { return };
        let f = ff.path("a.webm");
        ff.run(&["-v", "error", "-f", "lavfi", "-i", "testsrc2=size=160x96:rate=30:duration=2", "-c:v", "libvpx-vp9", "-deadline", "realtime", "-cpu-used", "8", "-g", "15", "-pix_fmt", "yuv420p", &f]);
        let count = |broken: std::ops::Range<usize>| -> Result<usize> {
            // The packets' first bytes, made invalid (VP9 frames start with the bits 10).
            let mut d = Demuxer::open_known(Path::new(&f)).unwrap();
            let mut file = std::fs::read(&f).unwrap();
            let mut i = 0;
            while let Some((p, _)) = d.next().unwrap() {
                if broken.contains(&i) {
                    let at = file.windows(p.data.len()).position(|w| w == p.data).unwrap();
                    file[at..at + p.data.len()].fill(0);
                }
                i += 1;
            }
            let b = ff.path("b.webm");
            std::fs::write(&b, file).unwrap();
            let mut v = SoftPictures::open(Path::new(&b))?.unwrap();
            let mut n = 0;
            while v.next()?.is_some() {
                n += 1;
            }
            Ok(n)
        };
        assert_eq!(count(0..0).unwrap(), 60);
        let n = count(20..21).unwrap();
        assert!((45..60).contains(&n), "{n} pictures");
        assert!(count(0..60).is_err());
    }
}
