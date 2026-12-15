//! Sound decoded by Captare's own decoders from the containers its demuxers for recordings don't
//! read: see [`crate::demux::es`].

use std::path::Path;

use anyhow::Result;

use crate::audio::aac::dec::AacDecoder;
use crate::decode::AudioInfo;
use crate::demux::es::{Format, Frames};

enum Dec {
    Aac(Box<AacDecoder>),
}

pub struct StreamSound {
    frames: Frames,
    dec: Dec,
    pub info: AudioInfo,
    pub duration: Option<f64>,
    first: Option<(Vec<f32>, f64)>,
}

impl StreamSound {
    /// `Ok(None)` when the file's sound is left to the system.
    pub fn open(path: &Path) -> Result<Option<StreamSound>> {
        let Some(frames) = Frames::open(path)? else { return Ok(None) };
        let dec = match &frames.format {
            Format::Aac(asc) => Dec::Aac(Box::new(AacDecoder::new(asc)?)),
            _ => return Ok(None),
        };
        let duration = frames.duration;
        let mut s = StreamSound { frames, dec, info: AudioInfo { sample_rate: 0, channels: 0, channel_mask: 0, codec: "aac".into() }, duration, first: None };
        // What the decoder gives, not what the container says.
        s.first = s.next()?;
        if s.first.is_none() {
            return Ok(None);
        }
        let Dec::Aac(d) = &s.dec;
        (s.info.sample_rate, s.info.channels, s.info.channel_mask) = (d.sample_rate(), d.channels(), d.channel_mask());
        Ok(Some(s))
    }

    /// The next block of sound (interleaved) and its time, `None` at the end.
    #[allow(clippy::should_implement_trait)] // fallible: not an Iterator
    pub fn next(&mut self) -> Result<Option<(Vec<f32>, f64)>> {
        if let Some(s) = self.first.take() {
            return Ok(Some(s));
        }
        while let Some((frame, time)) = self.frames.next()? {
            let Dec::Aac(d) = &mut self.dec;
            match d.decode(&frame) {
                Ok(s) if !s.is_empty() => return Ok(Some((s, time))),
                Ok(_) => {}
                // FFmpeg reports a broken frame and goes on with the next one.
                Err(e) => log::debug!("{} at {time:.3}: {e:#}", self.info.codec),
            }
        }
        Ok(None)
    }

    /// To somewhat before `secs`.
    pub fn seek(&mut self, secs: f64) -> Result<()> {
        self.first = None;
        let Dec::Aac(d) = &mut self.dec;
        d.flush();
        self.frames.seek(secs)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::filter::reftool::ffmpeg;

    fn all(s: &mut StreamSound) -> (Vec<f32>, Option<f64>) {
        let (mut out, mut first) = (Vec::new(), None);
        while let Some((b, t)) = s.next().unwrap() {
            first.get_or_insert(t);
            out.extend(b);
        }
        (out, first)
    }

    const VIDEO: [&str; 10] = ["-v", "error", "-f", "lavfi", "-i", "testsrc2=size=160x96:rate=25:duration=6", "-f", "lavfi", "-i", "aevalsrc=0.4*sin(2*PI*(300*t+200*t*t))|0.3*sin(2*PI*500*t*t):s=48000:d=6"];

    /// AAC from every container read here, sample for sample what FFmpeg's decoder gives, and
    /// after a seek the same sound at the same time (without noise filling, which is random).
    #[test]
    fn aac_is_ffmpegs() {
        let Some(ff) = ffmpeg() else { return };
        for (name, args) in [
            ("a.ts", vec!["-c:v", "libx264"]),
            ("b.ts", vec!["-c:v", "libx264", "-ac", "1"]),
            ("c.m2ts", vec!["-c:v", "libx264", "-ac", "6", "-b:a", "320k"]),
            ("d.flv", vec!["-c:v", "libx264", "-ar", "44100"]),
            ("e.aac", vec!["-vn", "-ar", "32000"]),
        ] {
            let f = ff.path(name);
            ff.run(&[&VIDEO[..], &args[..], &["-c:a", "aac", "-aac_pns", "0", "-pix_fmt", "yuv420p", &f]].concat());
            let want: Vec<f32> = ff.run(&["-v", "error", "-cpuflags", "0", "-i", &f, "-vn", "-f", "f32le", "-"]).as_chunks::<4>().0.iter().map(|c| f32::from_le_bytes(*c)).collect();
            let mut s = StreamSound::open(Path::new(&f)).unwrap().unwrap();
            let (got, first) = all(&mut s);
            eprintln!("{name}: {:?}, {} samples from {first:?}", s.info, got.len());
            assert_eq!(got.len(), want.len(), "{name}");
            let diff = got.iter().zip(&want).filter(|(a, b)| a.to_bits() != b.to_bits()).count();
            assert_eq!(diff, 0, "{name}: samples that differ");
            let (rate, ch) = (s.info.sample_rate as f64, s.info.channels as usize);
            for at in [0.0, 1.37, 4.9, 2.2] {
                s.seek(at).unwrap();
                let (later, from) = all(&mut s);
                let from = from.unwrap();
                assert!(from <= at.max(first.unwrap()) && from > at - 0.5, "{name}: landed at {from} for {at}");
                // The decoder needs two frames to get going; its window's shape is not reset.
                let skip = ((from - first.unwrap()) * rate).round() as usize;
                let (a, b) = (&later[3 * 1024 * ch..], &got[(skip + 3 * 1024) * ch..]);
                // FLV's times are in milliseconds.
                let near = (0..=48).any(|n| [(n, 0), (0, n)].iter().any(|(x, y)| a[x * ch..].iter().zip(&b[y * ch..]).take(20_000).all(|(a, b)| (a - b).abs() < 1e-5)));
                assert!(near, "{name} from {at}: other sound");
            }
            // Past the end there is nothing.
            s.seek(60.0).unwrap();
            assert!(s.next().unwrap().is_none(), "{name}");
        }
    }

    /// Cut short and damaged files give what they have, or an error.
    #[test]
    fn damaged_files_are_harmless() {
        let Some(ff) = ffmpeg() else { return };
        let mut seed = 1u32;
        let mut rand = |n: usize| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) as usize % n.max(1)
        };
        for (name, codec) in [("a.ts", "aac"), ("b.flv", "aac"), ("c.aac", "aac"), ("d.ts", "ac3"), ("e.vob", "ac3"), ("f.avi", "ac3"), ("g.ac3", "ac3"), ("h.eac3", "eac3")] {
            let f = ff.path(name);
            let bare = !matches!(&name[2..], "ts" | "flv" | "vob" | "avi");
            let video: &[&str] = if bare { &["-vn"] } else { &["-c:v", if name.ends_with("vob") { "mpeg2video" } else { "libx264" }, "-b:v", "100k"] };
            ff.run(&[&VIDEO[..], video, &["-t", "2", "-c:a", codec, "-pix_fmt", "yuv420p", &f]].concat());
            let good = std::fs::read(&f).unwrap();
            let bad = ff.path(&format!("bad-{name}"));
            for round in 0..60 {
                let mut b = good.clone();
                if round % 3 == 0 {
                    b.truncate(rand(good.len()));
                }
                for _ in 0..1 + round / 2 {
                    let at = rand(b.len());
                    // Headers more often than chance would hit them.
                    let at = if round % 2 == 0 { at % 4096.min(b.len().max(1)) } else { at };
                    if let Some(x) = b.get_mut(at) {
                        *x = rand(256) as u8;
                    }
                }
                std::fs::write(&bad, &b).unwrap();
                if let Ok(Some(mut s)) = StreamSound::open(Path::new(&bad)) {
                    let mut n = 0u64;
                    while let Ok(Some((b, t))) = s.next() {
                        assert!(t.is_finite() && b.iter().all(|x| x.is_finite()), "{name} {round}");
                        n += b.len() as u64;
                    }
                    assert!(n < 48_000 * 8 * 60, "{name} {round}: {n} samples");
                    let _ = s.seek(1.1);
                    let _ = s.next();
                }
            }
        }
    }
}
