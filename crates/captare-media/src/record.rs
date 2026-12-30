//! A recording's output: BGRA pictures in, a finished MP4 / Matroska / WebM file (or the
//! lossless intermediate of an animated recording) out, as Captare's ffmpeg command wrote it
//! (`-c:v ... -pix_fmt yuv420p -f mp4|matroska|webm`, `-movflags +faststart` for the final
//! MP4). Pictures are converted with swscale's BGRA to YUV conversion (BT.601, limited
//! range, the conversion ffmpeg inserted for `-pix_fmt`).
//!
//! Follows fftools/ffmpeg_enc.c and fftools/ffmpeg_mux.c for what reaches the muxer.
//!
//! Rust port of FFmpeg (LGPL-2.1-or-later), see NOTICE.

use std::fs::File;
use std::io::BufWriter;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::Instant;

use anyhow::{Context, Result, bail};

use crate::cfr::{Pictures, cfr};
use crate::encode::{Container, Encoder};
use crate::filter::scale::{Filter, Scaler};
use crate::lossless::LosslessWriter;
use crate::mux::mkv::MkvWriter;
use crate::mux::mp4::{Mp4Options, Mp4Writer};
use crate::types::{Packet, PixelFormat, Rational, Track, TrackKind, VideoFrame};

/// The file format.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Mp4 { faststart: bool },
    Matroska,
    WebM,
    /// [`crate::lossless`], for GIF / APNG / WebP made at the end.
    Lossless,
}

#[allow(clippy::large_enum_variant)] // one per recording
enum Writer {
    Mp4(Mp4Writer<File>),
    Mkv(MkvWriter<BufWriter<File>>),
}

/// How a recording is enlarged: `factor` times the screen's pixels, `sharp` keeping hard
/// pixel edges (nearest neighbour) or blending them (Lanczos).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Upscale {
    pub factor: f64,
    pub sharp: bool,
}

impl Upscale {
    /// The screen's own pixels.
    pub const NONE: Upscale = Upscale { factor: 1.0, sharp: true };
    /// Longest side an enlarged picture gets: the factor is lowered to stay within it.
    pub const MAX_SIDE: u32 = 8192;

    /// `--scale F` (1 to 4) and `--scale-filter sharp|smooth`.
    pub fn parse(get: &dyn Fn(&str) -> Option<String>) -> Result<Upscale> {
        let factor = match get("scale") {
            Some(v) => v.trim().parse::<f64>().ok().filter(|f| (1.0..=4.0).contains(f)).with_context(|| format!("--scale {v}: from 1 to 4"))?,
            None => 1.0,
        };
        let sharp = match get("scale-filter").as_deref() {
            None | Some("sharp") => true,
            Some("smooth") => false,
            Some(other) => bail!("--scale-filter {other}: sharp or smooth"),
        };
        Ok(Upscale { factor, sharp })
    }

    /// Whether pictures stay at their own size.
    pub fn is_none(self) -> bool {
        self.factor <= 1.0
    }

    /// The size a `w`x`h` picture is enlarged to, its longest side at most [`Self::MAX_SIDE`]
    /// (never smaller than the picture).
    pub fn size(self, w: u32, h: u32) -> (u32, u32) {
        let f = self.factor.min(Self::MAX_SIDE as f64 / w.max(h).max(1) as f64);
        if f <= 1.0 {
            return (w, h);
        }
        let side = |v: u32| ((v as f64 * f).round() as u32).max(v);
        (side(w), side(h))
    }

    /// [`Self::size`] with even sides, as 4:2:0 video needs.
    pub fn video_size(self, w: u32, h: u32) -> (u32, u32) {
        if self.size(w, h) == (w, h) {
            return (w, h);
        }
        let (ow, oh) = self.size(w, h);
        ((ow & !1).max(w), (oh & !1).max(h))
    }

    /// The scaling kernel.
    pub fn filter(self) -> Filter {
        if self.sharp { Filter::Point } else { Filter::Lanczos }
    }
}

/// Writes one recording.
pub struct Output {
    path: PathBuf,
    format: Format,
    /// The pictures written.
    src: (u32, u32),
    /// The pictures encoded (the same, or enlarged).
    width: u32,
    height: u32,
    fps: u32,
    encoder: Option<Encoder>,
    scaler: Option<Scaler>,
    writer: Option<Writer>,
    lossless: Option<LosslessWriter<BufWriter<File>>>,
    frames: u64,
}

impl Output {
    /// `encoder` is None only for [`Format::Lossless`].
    pub fn new(path: &Path, format: Format, width: u32, height: u32, fps: u32, encoder: Option<Encoder>) -> Result<Output> {
        Output::scaled(path, format, width, height, Upscale::NONE, fps, encoder)
    }

    /// Pictures of `width`x`height` encoded at [`Upscale::video_size`] (the size `encoder`
    /// was made for). A lossless recording keeps the pictures' own size: animations are
    /// enlarged when they are made from it (see [`crate::animate`]).
    pub fn scaled(path: &Path, format: Format, width: u32, height: u32, up: Upscale, fps: u32, encoder: Option<Encoder>) -> Result<Output> {
        if width == 0 || height == 0 || fps == 0 {
            bail!("nothing to record ({width}x{height} at {fps} fps)");
        }
        let (ow, oh) = if format == Format::Lossless { (width, height) } else { up.video_size(width, height) };
        let mut o = Output { path: path.to_path_buf(), format, src: (width, height), width: ow, height: oh, fps, encoder: None, scaler: None, writer: None, lossless: None, frames: 0 };
        if format == Format::Lossless {
            o.lossless = Some(LosslessWriter::create(path, width, height, Rational::new(fps as i64, 1))?);
        } else {
            let e = encoder.context("no encoder")?;
            let dst = if e.wants_nv12() { PixelFormat::Nv12 } else { PixelFormat::Yuv420p };
            let filter = if (ow, oh) == (width, height) { Filter::Bicubic } else { up.filter() };
            o.scaler = Some(Scaler::new(width, height, PixelFormat::Bgra, ow, oh, dst, filter)?);
            o.encoder = Some(e);
            // Fail now (a bad folder, a full disk) rather than at the first packet.
            File::create(path).with_context(|| format!("creating {}", path.display()))?;
        }
        Ok(o)
    }

    /// One picture: tightly packed BGRA rows, `pts` in 1/fps.
    pub fn write(&mut self, bgra: &[u8], pts: i64) -> Result<()> {
        self.frames += 1;
        if let Some(l) = &mut self.lossless {
            return l.write(bgra, pts);
        }
        let (Some(s), Some(e)) = (&self.scaler, &mut self.encoder) else { bail!("the output is closed") };
        let pic = s.run(&VideoFrame::bgra(self.src.0, self.src.1, bgra.to_vec(), pts))?;
        let planes: Vec<&[u8]> = pic.planes.iter().map(|p| p.as_slice()).collect();
        let packets = e.encode(&planes, &pic.strides, pts)?;
        self.mux(packets)
    }

    fn mux(&mut self, packets: Vec<Packet>) -> Result<()> {
        if packets.is_empty() {
            return Ok(());
        }
        if self.writer.is_none() {
            self.open_writer()?;
        }
        for p in packets {
            match self.writer.as_mut() {
                Some(Writer::Mp4(w)) => w.write_packet(p)?,
                Some(Writer::Mkv(w)) => w.write_packet(&p)?,
                None => {}
            }
        }
        Ok(())
    }

    /// The muxer starts once the encoder's configuration is known.
    fn open_writer(&mut self) -> Result<()> {
        let e = self.encoder.as_ref().context("no encoder")?;
        let track = Track {
            codec: e.codec(),
            kind: TrackKind::Video { width: self.width, height: self.height, frame_rate: Some(Rational::new(self.fps as i64, 1)) },
            time_base: e.time_base(),
            extradata: e.extradata().context("no decoder configuration")?.to_vec(),
            duration: None,
            codec_tag: String::new(),
        };
        self.writer = Some(match self.format {
            Format::Mp4 { faststart } => Writer::Mp4(Mp4Writer::create(&self.path, &[track], Mp4Options { faststart, ..Mp4Options::default() })?),
            Format::Matroska => Writer::Mkv(MkvWriter::create(&self.path, &[track], false)?),
            Format::WebM => Writer::Mkv(MkvWriter::create(&self.path, &[track], true)?),
            Format::Lossless => bail!("no muxer for the lossless format"),
        });
        Ok(())
    }

    /// Record `src` at the output's frame rate until `stop` (see [`cfr`]) and finish the file,
    /// whatever ends it: a recording is never thrown away once a picture is in it. An `Err`
    /// means none got in, and no file is left. Otherwise: the pictures written, and what
    /// ended the recording early or kept the file from being finished. The file stays then,
    /// for Captare to see whether it plays.
    pub fn record(mut self, mut src: impl Pictures, stop: &AtomicBool, on_start: &mut dyn FnMut(Instant)) -> Result<(u64, Option<anyhow::Error>)> {
        let path = self.path.clone();
        let fps = self.fps;
        let r = cfr(&mut src, fps, stop, on_start, &mut |px, pts| self.write(px, pts));
        // The capture ends before the file is finished, which can take a while.
        drop(src);
        let (n, failed) = match r {
            Ok((0, Some(e))) | Err(e) => {
                drop(self);
                let _ = std::fs::remove_file(&path);
                return Err(e);
            }
            Ok(r) => r,
        };
        let failed = match (self.finish(), failed) {
            (Ok(_), None) => None,
            (Ok(_), Some(e)) => Some(e.context(format!("the recording ended after {n} pictures (the file is finished)"))),
            (Err(e), first) => {
                // Nothing got as far as the file.
                if std::fs::metadata(&path).is_ok_and(|m| m.len() == 0) {
                    let _ = std::fs::remove_file(&path);
                }
                Some(first.unwrap_or(e).context(format!("the recording could not be finished after {n} pictures")))
            }
        };
        Ok((n, failed))
    }

    /// Flush the encoder and finish the file. A recording without a single picture is an
    /// error (and leaves no file).
    pub fn finish(mut self) -> Result<u64> {
        if let Some(l) = self.lossless.take() {
            l.finish()?;
            return Ok(self.frames);
        }
        // The file is finished also when the encoder can't give its last pictures (a hardware
        // one that failed): without its index an MP4 doesn't play.
        let flushed = match self.encoder.take() {
            Some(mut e) => e.finish().and_then(|rest| {
                self.encoder = Some(e);
                self.mux(rest)
            }),
            None => Ok(()),
        };
        match self.writer.take() {
            Some(Writer::Mp4(w)) => drop(w.finish()?),
            Some(Writer::Mkv(w)) => drop(w.finish()?),
            None => {
                flushed?;
                let _ = std::fs::remove_file(&self.path);
                bail!("nothing was recorded");
            }
        }
        flushed?;
        Ok(self.frames)
    }
}

impl Container {
    pub fn of(format: Format) -> Container {
        match format {
            Format::Mp4 { .. } => Container::Mp4,
            _ => Container::Matroska,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cfr::Latest;
    use crate::encode::{Kind, Settings};

    /// Pictures that change: moving bars and noise, like a screen with a video on it.
    fn picture(w: u32, h: u32, i: u32) -> Vec<u8> {
        let mut v = Vec::with_capacity((w * h * 4) as usize);
        let mut seed = i.wrapping_mul(2654435761);
        for y in 0..h {
            for x in 0..w {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                let bar = ((x + i * 3) / 16 % 8) as u8;
                v.extend_from_slice(&[bar * 30, (y * 255 / h) as u8, (seed & 63) as u8 + 100, 255]);
            }
        }
        v
    }

    fn packets(path: &str) -> Vec<(i64, i64, bool, Vec<u8>)> {
        let mut d = crate::demux::any::Demuxer::open(Path::new(path)).unwrap().unwrap();
        let mut v = Vec::new();
        while let Some((p, _)) = d.next().unwrap() {
            v.push((p.pts, p.dts, p.keyframe, p.data));
        }
        v
    }

    /// Every frame rate a recording can have (up to 240): each encoder takes it and the file
    /// says it.
    #[test]
    fn every_frame_rate_is_encoded() {
        let dir = std::env::temp_dir().join(format!("captare-fps-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (w, h) = (256u32, 144u32);
        for fps in [15u32, 24, 30, 60, 120, 144, 165, 240] {
            for (kind, format, name) in [(Kind::X264, Format::Mp4 { faststart: true }, "a.mp4"), (Kind::X265, Format::Mp4 { faststart: false }, "b.mp4"), (Kind::Vp9, Format::WebM, "c.webm")] {
                let s = Settings {
                    kind,
                    width: w,
                    height: h,
                    fps,
                    quality: if kind == Kind::Vp9 { 30 } else { 23 },
                    preset: "veryfast".into(),
                    realtime: true,
                    cpu_used: 8,
                    gop: if kind == Kind::Vp9 { None } else { Some(fps * 2) },
                    container: Container::of(format),
                };
                let path = dir.join(format!("{fps}-{name}"));
                let mut o = Output::new(&path, format, w, h, fps, Some(Encoder::new(&s).unwrap_or_else(|e| panic!("{kind:?} at {fps} fps: {e:#}")))).unwrap();
                for i in 0..12 {
                    o.write(&picture(w, h, i), i as i64).unwrap();
                }
                assert_eq!(o.finish().unwrap(), 12, "{kind:?} at {fps} fps");
                assert_eq!(packets(path.to_str().unwrap()).len(), 12, "{kind:?} at {fps} fps");
            }
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Three new pictures, then what `then` says: a picture too small to be written, or the
    /// source failing.
    struct Failing {
        pictures: usize,
        len: usize,
        then: &'static str,
    }

    impl Pictures for Failing {
        fn first(&mut self, buf: &mut Vec<u8>) -> Result<()> {
            match self.then {
                "no screen" => bail!("no screen"),
                then => *buf = vec![0; if then == "bad at once" { 1 } else { self.len }],
            }
            Ok(())
        }

        fn latest(&mut self, buf: &mut Vec<u8>) -> Result<Latest> {
            self.pictures += 1;
            if self.pictures > 2 {
                match self.then {
                    "bad picture" => buf.truncate(1),
                    _ => bail!("the screen is gone"),
                }
            }
            Ok(Latest::New)
        }
    }

    #[test]
    fn a_recording_is_kept_once_a_picture_is_in_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rec");
        let stop = AtomicBool::new(false);
        let record = |then| Output::new(&path, Format::Lossless, 8, 8, 30, None).unwrap().record(Failing { pictures: 0, len: 8 * 8 * 4, then }, &stop, &mut |_| {});
        for then in ["bad picture", "source error"] {
            let (n, failed) = record(then).unwrap();
            assert!(n >= 3, "{then}: {n}");
            assert!(format!("{:#}", failed.unwrap()).contains("the file is finished"), "{then}");
            let mut r = crate::lossless::LosslessReader::open(&path).unwrap();
            let mut read = 0;
            while r.next().unwrap().is_some() {
                read += 1;
            }
            assert_eq!(read, n, "{then}");
        }
        for then in ["no screen", "bad at once"] {
            assert!(record(then).is_err(), "{then}");
            assert!(!path.exists(), "{then}");
        }
    }

    #[test]
    fn upscale_sizes_and_options() {
        let up = |f: f64| Upscale { factor: f, sharp: true };
        assert_eq!(Upscale::NONE.video_size(640, 480), (640, 480));
        assert_eq!(up(2.0).video_size(640, 480), (1280, 960));
        assert_eq!(up(1.5).video_size(202, 102), (302, 152));
        assert_eq!(up(1.5).size(201, 101), (302, 152));
        // The longest side stays within MAX_SIDE; never smaller than the picture.
        assert_eq!(up(4.0).video_size(3840, 2160), (8192, 4608));
        assert_eq!(up(4.0).video_size(9000, 100), (9000, 100));
        let get = |pairs: &'static [(&'static str, &'static str)]| move |n: &str| pairs.iter().find(|p| p.0 == n).map(|p| p.1.to_string());
        assert_eq!(Upscale::parse(&get(&[])).unwrap(), Upscale::NONE);
        assert_eq!(Upscale::parse(&get(&[("scale", "3"), ("scale-filter", "smooth")])).unwrap(), Upscale { factor: 3.0, sharp: false });
        assert!(Upscale::parse(&get(&[("scale", "5")])).is_err());
        assert!(Upscale::parse(&get(&[("scale", "0.5")])).is_err());
        assert!(Upscale::parse(&get(&[("scale-filter", "blurry")])).is_err());
    }

    /// A recording enlarged twice: the file says the enlarged size and has every picture.
    #[test]
    fn an_enlarged_recording_is_encoded_at_its_size() {
        let dir = std::env::temp_dir().join(format!("captare-up-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (w, h) = (100u32, 60u32);
        let up = Upscale { factor: 2.0, sharp: true };
        let (ow, oh) = up.video_size(w, h);
        let format = Format::Mp4 { faststart: true };
        let s = Settings { kind: Kind::X264, width: ow, height: oh, fps: 30, quality: 23, preset: "veryfast".into(), realtime: true, cpu_used: 8, gop: Some(60), container: Container::of(format) };
        let path = dir.join("up.mp4");
        let mut o = Output::scaled(&path, format, w, h, up, 30, Some(Encoder::new(&s).unwrap())).unwrap();
        for i in 0..6 {
            o.write(&picture(w, h, i), i as i64).unwrap();
        }
        assert_eq!((o.width, o.height), (200, 120));
        assert_eq!(o.finish().unwrap(), 6);
        let d = crate::demux::any::Demuxer::open(&path).unwrap().unwrap();
        let sizes: Vec<_> = d.tracks().iter().filter_map(|t| match t.kind { TrackKind::Video { width, height, .. } => Some((width, height)), _ => None }).collect();
        assert_eq!(sizes, [(200, 120)]);
        assert_eq!(packets(path.to_str().unwrap()).len(), 6);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Our encoder + muxer against ffmpeg encoding the same pictures with Captare's
    /// recording arguments.
    #[test]
    fn records_like_ffmpeg() {
        let Some(ff) = crate::filter::reftool::ffmpeg() else { return };
        let fps = 30u32;
        let cases: Vec<(&str, Kind, Format, Vec<&str>)> = vec![
            ("x264.mp4", Kind::X264, Format::Mp4 { faststart: true }, vec!["-c:v", "libx264", "-crf", "23", "-preset", "veryfast", "-g", "60", "-pix_fmt", "yuv420p", "-movflags", "+faststart", "-f", "mp4"]),
            ("x264.mkv", Kind::X264, Format::Matroska, vec!["-c:v", "libx264", "-crf", "23", "-preset", "veryfast", "-g", "60", "-pix_fmt", "yuv420p", "-f", "matroska"]),
            ("vp9.webm", Kind::Vp9, Format::WebM, vec!["-c:v", "libvpx-vp9", "-b:v", "0", "-crf", "30", "-deadline", "realtime", "-cpu-used", "8", "-row-mt", "1", "-pix_fmt", "yuv420p", "-f", "webm"]),
            ("x265.mp4", Kind::X265, Format::Mp4 { faststart: false }, vec!["-c:v", "libx265", "-crf", "23", "-preset", "veryfast", "-x265-params", "log-level=error", "-g", "60", "-pix_fmt", "yuv420p", "-tag:v", "hvc1", "-f", "mp4"]),
        ];
        // The second size is 16 macroblocks wide: x264 with all the processor has, AVX-512 too.
        let runs = cases.iter().map(|c| (174u32, 98u32, 75, c)).chain(cases.iter().filter(|c| c.1 == Kind::X264).map(|c| (256, 144, 75, c)));
        // x265 at a size a screen recording has.
        let runs = runs.chain(cases.iter().filter(|c| c.1 == Kind::X265).map(|c| (1366, 768, 30, c)));
        // Short recordings: fewer pictures than an encoder takes at once.
        let runs = runs.chain(cases.iter().flat_map(|c| [1, 2, 7, 11, 24].map(|n| (174, 98, n, c))));
        for (w, h, n, (name, kind, format, args)) in runs {
            let (kind, format) = (*kind, *format);
            let mut raw = Vec::new();
            for i in 0..n {
                raw.extend_from_slice(&picture(w, h, i));
            }
            let rawp = ff.file("in.bgra", &raw);
            let want = ff.path(&format!("ff-{name}"));
            let size = format!("{w}x{h}");
            let mut a = vec!["-v", "error", "-f", "rawvideo", "-pix_fmt", "bgra", "-s", &size, "-r", "30", "-i", &rawp];
            a.extend(args.iter().copied());
            let asm = crate::x264_banner::asm(w).filter(|_| kind == Kind::X264).map(|a| format!("asm={a}"));
            if let Some(asm) = &asm {
                a.extend(["-x264-params", asm]);
            }
            a.push(&want);
            ff.run(&a);
            let s = Settings {
                kind,
                width: w,
                height: h,
                fps,
                quality: if kind == Kind::Vp9 { 30 } else { 23 },
                preset: "veryfast".into(),
                realtime: true,
                cpu_used: 8,
                gop: if kind == Kind::Vp9 { None } else { Some(60) },
                container: Container::of(format),
            };
            let got = ff.path(&format!("ours-{name}"));
            let mut o = Output::new(Path::new(&got), format, w, h, fps, Some(Encoder::new(&s).unwrap())).unwrap();
            for i in 0..n {
                o.write(&raw[(i * w * h * 4) as usize..((i + 1) * w * h * 4) as usize], i as i64).unwrap();
            }
            assert_eq!(o.finish().unwrap(), n as u64);
            let (a, b) = (packets(&got), packets(&want));
            assert_eq!(a.len(), b.len(), "{name}: packet count");
            for (i, (x, y)) in a.iter().zip(&b).enumerate() {
                // (For so few pictures, FFmpeg's decoding times are what x265 had in its memory.)
                let decoded = if kind == Kind::X265 && n <= 2 { x.0 } else { y.1 };
                assert_eq!((x.0, x.1, x.2), (y.0, decoded, y.2), "{name}: packet {i} timing");
                // x264's version text is the reference build's own: compared without its
                // revision (see x264_banner), everything else byte for byte.
                let (dx, dy) = if kind == Kind::X264 { (crate::x264_banner::avcc(&x.3), crate::x264_banner::avcc(&y.3)) } else { (x.3.clone(), y.3.clone()) };
                assert!(dx == dy, "{name}: packet {i} data differs ({} vs {} bytes)", x.3.len(), y.3.len());
            }
            eprintln!("{w}x{h} {name}: {} of {n} packets identical; files {} / {} bytes", a.len(), std::fs::metadata(&got).unwrap().len(), std::fs::metadata(&want).unwrap().len());
            if w == 256 {
                crate::x264_banner::note_avx512(&format!("recording 256 pixels wide, {name}"));
            }
        }
    }
}
