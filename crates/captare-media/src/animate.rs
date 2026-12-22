//! An animated recording's final file from its lossless intermediate, as Captare's ffmpeg
//! command made it:
//!
//! * GIF: `-vf fps=F,split[a][b];[a]palettegen=stats_mode=diff[p];[b][p]paletteuse=
//!   dither=bayer:bayer_scale=5:diff_mode=rectangle -loop 0 -f gif`;
//! * APNG: `-vf fps=F -plays 0 -f apng`;
//! * WebP: `-vf fps=F -c:v libwebp_anim -lossless 0 -q:v 75 -loop 0 -f webp`.
//!
//! The intermediate was an MPEG-TS of x264 at qp 0 in 4:2:0, which lost colour detail; the
//! lossless intermediate keeps the screen's own pixels, so colours are as recorded.
//!
//! Follows libavfilter/vf_fps.c and libavcodec/libwebpenc_animencoder.c (frame times).
//!
//! Rust port of FFmpeg (LGPL-2.1-or-later), see NOTICE.

use std::io::BufWriter;
use std::path::Path;

use anyhow::{Context, Result};

use crate::filter::fps::Fps;
use crate::filter::scale::Scaler;
use crate::lossless::LosslessReader;
use crate::record::Upscale;
use crate::types::{PixelFormat, Rational, VideoFrame};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Animation {
    Gif,
    Apng,
    /// Needs libwebp (the `worker` feature).
    Webp,
}

/// The intermediate's pictures at `fps` (vf_fps), pts in 1/fps, read as they are needed.
struct AtFps {
    r: LosslessReader<std::io::BufReader<std::fs::File>>,
    f: Fps<VideoFrame>,
    ready: std::collections::VecDeque<VideoFrame>,
    last: Option<i64>,
    ended: bool,
}

impl AtFps {
    fn open(input: &Path, fps: u32) -> Result<AtFps> {
        let r = LosslessReader::open(input)?;
        let f = Fps::new(r.rate.inv(), Rational::new(fps as i64, 1));
        Ok(AtFps { r, f, ready: Default::default(), last: None, ended: false })
    }
}

impl Iterator for AtFps {
    type Item = Result<VideoFrame>;

    fn next(&mut self) -> Option<Result<VideoFrame>> {
        loop {
            if let Some(f) = self.ready.pop_front() {
                return Some(Ok(f));
            }
            if self.ended {
                return None;
            }
            match self.r.next_frame() {
                Ok(Some(frame)) => {
                    self.last = Some(frame.pts);
                    self.ready.extend(self.f.push_frame(frame));
                }
                Ok(None) => {
                    self.ended = true;
                    let Some(last) = self.last else { return Some(Err(anyhow::anyhow!("the recording has no pictures"))) };
                    // The stream ends one picture after the last (its duration at the
                    // recording's rate).
                    self.ready.extend(self.f.finish_frames(last + 1));
                }
                Err(e) => {
                    self.ended = true;
                    return Some(Err(e));
                }
            }
        }
    }
}

/// The intermediate's pictures at `fps`, enlarged by `scaler` when there is one.
fn pictures(input: &Path, fps: u32, scaler: &Option<Scaler>) -> Result<impl Iterator<Item = Result<VideoFrame>> + use<>> {
    let s = scaler.clone();
    Ok(AtFps::open(input, fps)?.map(move |f| match (&s, f) {
        (Some(s), Ok(f)) => s.run(&f),
        (_, f) => f,
    }))
}

/// Make `output` from the lossless recording `input`, `fps` pictures a second (GIF 1-50:
/// its delays are hundredths of a second; WebP and APNG 1-240), enlarged as `up` says.
pub fn animate(input: &Path, output: &Path, kind: Animation, fps: u32, up: Upscale) -> Result<()> {
    let fps = fps.clamp(1, if matches!(kind, Animation::Gif) { 50 } else { 240 });
    let r = LosslessReader::open(input)?;
    let (sw, sh) = (r.width, r.height);
    drop(r);
    let (w, h) = up.size(sw, sh);
    let scaler = if (w, h) == (sw, sh) { None } else { Some(Scaler::new(sw, sh, PixelFormat::Bgra, w, h, PixelFormat::Bgra, up.filter())?) };
    let tb = Rational::new(1, fps as i64);
    let file = || -> Result<BufWriter<std::fs::File>> { Ok(BufWriter::new(std::fs::File::create(output).with_context(|| format!("creating {}", output.display()))?)) };
    let result = match kind {
        Animation::Gif => {
            // Two passes over the same pictures (palettegen, then paletteuse), each read
            // from the file again rather than kept in memory.
            crate::gif::encode_gif(file()?, w, h, tb, 1, || pictures(input, fps, &scaler)).map(drop)
        }
        Animation::Apng => {
            crate::gif::encode_apng(file()?, w, h, tb, 1, pictures(input, fps, &scaler)?).map(drop)
        }
        Animation::Webp => webp(input, output, fps, w, h, &scaler),
    };
    if result.is_err() {
        let _ = std::fs::remove_file(output);
    }
    result
}

#[cfg(feature = "worker")]
fn webp(input: &Path, output: &Path, fps: u32, w: u32, h: u32, scaler: &Option<Scaler>) -> Result<()> {
    let mut enc = captare_codecs::webp::AnimEncoder::new(w, h, captare_codecs::webp::ffmpeg_quality(75.0), false, 0)?;
    for f in pictures(input, fps, scaler)? {
        let f = f?;
        // libwebp_anim: timestamp_ms = pts * 1000 * tb, in integers.
        let ms = (f.pts * 1000 / fps as i64) as i32;
        enc.add_frame(&f.planes[0], f.strides[0], ms)?;
    }
    let data = enc.finish(None)?;
    std::fs::write(output, data).with_context(|| format!("writing {}", output.display()))
}

#[cfg(not(feature = "worker"))]
fn webp(_: &Path, _: &Path, _: u32, _: u32, _: u32, _: &Option<Scaler>) -> Result<()> {
    anyhow::bail!("animated WebP is made by the captare-media program")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn picture(w: u32, h: u32, i: u32) -> Vec<u8> {
        let mut v = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            for x in 0..w {
                let moving = ((x + i * 4) / 12 % 5) as u8;
                v.extend_from_slice(&[moving * 50, (y * 255 / h) as u8, ((x * 7 + y * 3 + i) % 256) as u8, 255]);
            }
        }
        v
    }

    /// GIF and APNG against ffmpeg making them from the same pictures at 30 fps.
    #[test]
    fn animations_like_ffmpeg() {
        let Some(ff) = crate::filter::reftool::ffmpeg() else { return };
        let (w, h, n) = (97u32, 61u32, 47u32);
        let lossless = ff.path("rec.cap");
        let mut lw = crate::lossless::LosslessWriter::create(Path::new(&lossless), w, h, Rational::new(30, 1)).unwrap();
        let mut raw = Vec::new();
        for i in 0..n {
            let p = picture(w, h, i);
            lw.write(&p, i as i64).unwrap();
            raw.extend_from_slice(&p);
        }
        lw.finish().unwrap();
        let rawp = ff.file("rec.bgra", &raw);
        let size = format!("{w}x{h}");
        for fps in [10u32, 15, 30, 7] {
            let want = ff.path(&format!("ff{fps}.gif"));
            ff.run(&["-v", "error", "-f", "rawvideo", "-pix_fmt", "bgra", "-s", &size, "-r", "30", "-i", &rawp, "-vf", &format!("fps={fps},split[a][b];[a]palettegen=stats_mode=diff[p];[b][p]paletteuse=dither=bayer:bayer_scale=5:diff_mode=rectangle"), "-loop", "0", "-f", "gif", &want]);
            let got = ff.path(&format!("ours{fps}.gif"));
            animate(Path::new(&lossless), Path::new(&got), Animation::Gif, fps, Upscale::NONE).unwrap();
            assert!(std::fs::read(&got).unwrap() == std::fs::read(&want).unwrap(), "GIF at {fps} fps differs");
            // APNG: the compressed bytes differ (zlib vs flate2): compare the pictures.
            let want = ff.path(&format!("ff{fps}.apng"));
            ff.run(&["-v", "error", "-f", "rawvideo", "-pix_fmt", "bgra", "-s", &size, "-r", "30", "-i", &rawp, "-vf", &format!("fps={fps}"), "-plays", "0", "-f", "apng", &want]);
            let got = ff.path(&format!("ours{fps}.apng"));
            animate(Path::new(&lossless), Path::new(&got), Animation::Apng, fps, Upscale::NONE).unwrap();
            let decode = |p: &str| ff.run(&["-v", "error", "-i", p, "-f", "framemd5", "-"]);
            let strip = |b: Vec<u8>| String::from_utf8_lossy(&b).lines().filter(|l| !l.starts_with('#')).map(String::from).collect::<Vec<_>>();
            assert_eq!(strip(decode(&got)), strip(decode(&want)), "APNG at {fps} fps");
        }
    }

    /// An enlarged animation has the enlarged size, and Sharp copies each screen pixel into a
    /// block of the same colour.
    #[test]
    fn an_enlarged_animation_has_the_enlarged_size() {
        let dir = std::env::temp_dir().join(format!("captare-anim-up-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (w, h) = (10u32, 6u32);
        let lossless = dir.join("rec.cap");
        let mut lw = crate::lossless::LosslessWriter::create(&lossless, w, h, Rational::new(10, 1)).unwrap();
        for i in 0..3 {
            lw.write(&picture(w, h, i), i as i64).unwrap();
        }
        lw.finish().unwrap();
        let gif = dir.join("up.gif");
        animate(&lossless, &gif, Animation::Gif, 10, Upscale { factor: 2.0, sharp: true }).unwrap();
        let b = std::fs::read(&gif).unwrap();
        // The logical screen size follows the "GIF89a" signature.
        assert_eq!((u16::from_le_bytes([b[6], b[7]]), u16::from_le_bytes([b[8], b[9]])), (20, 12));
        let png = dir.join("up.apng");
        animate(&lossless, &png, Animation::Apng, 10, Upscale { factor: 2.0, sharp: true }).unwrap();
        let b = std::fs::read(&png).unwrap();
        // IHDR: width and height right after the chunk type.
        assert_eq!((u32::from_be_bytes([b[16], b[17], b[18], b[19]]), u32::from_be_bytes([b[20], b[21], b[22], b[23]])), (20, 12));
        let s = Scaler::new(w, h, PixelFormat::Bgra, 20, 12, PixelFormat::Bgra, Upscale { factor: 2.0, sharp: true }.filter()).unwrap();
        let src = picture(w, h, 1);
        let big = s.run(&VideoFrame::bgra(w, h, src.clone(), 0)).unwrap();
        for y in 0..12usize {
            for x in 0..20usize {
                let o = y * big.strides[0] + x * 4;
                let i = ((y / 2) * w as usize + x / 2) * 4;
                assert_eq!(&big.planes[0][o..o + 4], &src[i..i + 4], "pixel {x},{y}");
            }
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
