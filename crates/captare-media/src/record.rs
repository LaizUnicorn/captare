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

use anyhow::{Context, Result, bail};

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

/// Writes one recording.
pub struct Output {
    path: PathBuf,
    format: Format,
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
        if width == 0 || height == 0 || fps == 0 {
            bail!("nothing to record ({width}x{height} at {fps} fps)");
        }
        let mut o = Output { path: path.to_path_buf(), format, width, height, fps, encoder: None, scaler: None, writer: None, lossless: None, frames: 0 };
        if format == Format::Lossless {
            o.lossless = Some(LosslessWriter::create(path, width, height, Rational::new(fps as i64, 1))?);
        } else {
            let e = encoder.context("no encoder")?;
            let dst = if e.wants_nv12() { PixelFormat::Nv12 } else { PixelFormat::Yuv420p };
            o.scaler = Some(Scaler::new(width, height, PixelFormat::Bgra, width, height, dst, Filter::Bicubic)?);
            o.encoder = Some(e);
            // Fail now (a bad folder, a full disk) rather than at the first packet.
            File::create(path).with_context(|| format!("creating {}", path.display()))?;
        }
        Ok(o)
    }

    pub fn frames(&self) -> u64 {
        self.frames
    }

    /// One picture: tightly packed BGRA rows, `pts` in 1/fps.
    pub fn write(&mut self, bgra: &[u8], pts: i64) -> Result<()> {
        self.frames += 1;
        if let Some(l) = &mut self.lossless {
            return l.write(bgra, pts);
        }
        let (Some(s), Some(e)) = (&self.scaler, &mut self.encoder) else { bail!("the output is closed") };
        let pic = s.run(&VideoFrame::bgra(self.width, self.height, bgra.to_vec(), pts))?;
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

    /// Flush the encoder and finish the file. A recording without a single picture is an
    /// error (and leaves no file).
    pub fn finish(mut self) -> Result<u64> {
        if let Some(l) = self.lossless.take() {
            l.finish()?;
            return Ok(self.frames);
        }
        if let Some(mut e) = self.encoder.take() {
            let rest = e.finish()?;
            self.encoder = Some(e);
            self.mux(rest)?;
        }
        match self.writer.take() {
            Some(Writer::Mp4(w)) => drop(w.finish()?),
            Some(Writer::Mkv(w)) => drop(w.finish()?),
            None => {
                let _ = std::fs::remove_file(&self.path);
                bail!("nothing was recorded");
            }
        }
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
