//! VP9 pictures decoded with the libvpx Captare links, for computers whose system has no VP9
//! decoder (Windows without the Microsoft Store's VP9 extension, Linux without GStreamer's
//! "good" plugins): Captare records and converts to VP9, so it can always open it. Packets
//! and times come from our own demuxers (FFmpeg's times, edit lists included).

use std::path::Path;

use anyhow::{Result, anyhow};
use captare_codecs::vpx::{Decoder, Frame};

use crate::decode::{Nv12Picture, VideoInfo};
use crate::demux::any::Demuxer;
use crate::types::{Codec, TrackKind};

pub struct Vp9Pictures {
    demux: Demuxer,
    track: usize,
    dec: Decoder,
    /// The format of the picture last given.
    pub info: VideoInfo,
    /// Read while opening.
    first: Option<Nv12Picture>,
    /// Whether any picture was decoded, and the last packet libvpx refused.
    decoded: bool,
    refused: Option<anyhow::Error>,
}

/// I420 as NV12, the rows of both planes `stride` long and the height made even (the last row
/// and column repeated), as the system's decoders give theirs.
fn nv12(f: &Frame) -> (Vec<u8>, u32, u32) {
    let (w, h) = (f.width as usize, f.height as usize);
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    let (stride, rows) = ((w + 3) & !3, ch * 2);
    let mut out = Vec::with_capacity(stride * rows * 3 / 2);
    for r in 0..rows {
        let r = r.min(h - 1);
        let row = &f.planes[0][r * f.strides[0]..][..w];
        out.extend_from_slice(row);
        out.resize(out.len() + stride - w, row[w - 1]);
    }
    for r in 0..ch {
        let (u, v) = (&f.planes[1][r * f.strides[1]..][..cw], &f.planes[2][r * f.strides[2]..][..cw]);
        for (u, v) in u.iter().zip(v) {
            out.extend_from_slice(&[*u, *v]);
        }
        out.resize(out.len() + stride - cw * 2, 128);
    }
    (out, stride as u32, rows as u32)
}

impl Vp9Pictures {
    /// `Ok(None)` when the first video track of `path` isn't VP9 in a container read here.
    pub fn open(path: &Path) -> Result<Option<Vp9Pictures>> {
        let Some(demux) = Demuxer::open(path)? else { return Ok(None) };
        let Some(track) = demux.tracks().iter().position(|t| t.is_video()) else { return Ok(None) };
        let t = &demux.tracks()[track];
        let TrackKind::Video { width, height, frame_rate } = t.kind else { return Ok(None) };
        if t.codec != Codec::Vp9 {
            return Ok(None);
        }
        let colour = crate::play::stream_facts(path).1.0;
        let info = VideoInfo {
            width,
            height,
            coded_width: width,
            coded_height: height,
            stride: width,
            offset_x: 0,
            offset_y: 0,
            fps: frame_rate.filter(|f| f.num > 0 && f.den > 0).map(|f| (f.num as u32, f.den as u32)),
            bt709: colour.is_some_and(|c| c.matrix == 1),
            full_range: colour.and_then(|c| c.full_range).unwrap_or(false),
            codec: t.codec.name().to_string(),
        };
        let mut p = Vp9Pictures { demux, track, dec: Decoder::new()?, info, first: None, decoded: false, refused: None };
        p.first = p.next()?;
        if p.first.is_none() {
            return Err(anyhow!("no picture came out"));
        }
        Ok(Some(p))
    }

    /// The next picture, `None` at the end; [`Vp9Pictures::info`] is then its format.
    #[allow(clippy::should_implement_trait)] // fallible: not an Iterator
    pub fn next(&mut self) -> Result<Option<Nv12Picture>> {
        if let Some(p) = self.first.take() {
            return Ok(Some(p));
        }
        while let Some((pkt, _)) = self.demux.next()? {
            if pkt.track != self.track {
                continue;
            }
            let frame = match self.dec.decode(&pkt.data, pkt.pts) {
                Ok(f) => f.into_iter().next_back(),
                // FFmpeg reports a broken packet and goes on with the next one.
                Err(e) => {
                    log::warn!("VP9: {e:#}");
                    self.refused = Some(e);
                    continue;
                }
            };
            let Some(f) = frame else { continue };
            self.decoded = true;
            let tb = self.demux.tracks()[self.track].time_base;
            let time = pkt.pts as f64 * tb.num as f64 / tb.den as f64;
            // Pictures before the start (an edit list cutting into a GOP) are not shown.
            if time < -1e-6 {
                continue;
            }
            let (data, stride, rows) = nv12(&f);
            let i = &mut self.info;
            (i.width, i.height, i.coded_width, i.coded_height, i.stride) = (f.width, f.height, f.width.next_multiple_of(2), rows, stride);
            return Ok(Some(Nv12Picture { data, time: time.max(0.0) }));
        }
        match self.refused.take() {
            Some(e) if !self.decoded => Err(e),
            _ => Ok(None),
        }
    }

    /// Seconds, when the file says.
    #[cfg(windows)]
    pub fn duration(&self) -> Option<f64> {
        self.demux.duration()
    }

    /// To the keyframe at or before `secs`.
    pub fn seek(&mut self, secs: f64) -> Result<()> {
        self.first = None;
        self.demux.seek(secs)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicBool;

    use super::*;
    use crate::decode::Reader;
    use crate::decode::lacking::without;
    use crate::filter::reftool::ffmpeg;

    /// A picture's visible part as yuv420p.
    fn planar(v: &VideoInfo, p: &Nv12Picture) -> Vec<u8> {
        let (w, h, stride) = (v.width as usize, v.height as usize, v.stride as usize);
        let mut out = Vec::new();
        for r in 0..h {
            out.extend_from_slice(&p.data[r * stride..][..w]);
        }
        for c in 0..2 {
            for r in 0..h.div_ceil(2) {
                let row = &p.data[(v.coded_height as usize + r) * stride..][..w.div_ceil(2) * 2];
                out.extend(row.iter().skip(c).step_by(2));
            }
        }
        out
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
                    got.extend(planar(r.video.as_ref().unwrap(), &p));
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
                // The player leaves the last row and column of odd sizes out.
                if *f != odd {
                    assert!(got == want, "{f} from {from}: the player's pictures differ");
                }
                assert_eq!(got.len(), want.len(), "{f} from {from}");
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
                assert!(p.data.len() == v.stride as usize * v.coded_height as usize * 3 / 2);
                sizes.push((v.width, v.height));
            }
        });
        assert!(sizes == [vec![(320, 180); 60], vec![(160, 90); 60]].concat(), "{sizes:?}");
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
            let mut v = Vp9Pictures::open(Path::new(&b))?.unwrap();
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
