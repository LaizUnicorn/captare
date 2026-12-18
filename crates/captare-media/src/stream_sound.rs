//! Sound decoded by Captare's own decoders from the containers its demuxers for recordings don't
//! read: see [`crate::demux::es`].

use std::path::Path;

use anyhow::Result;

use crate::audio::aac::dec::AacDecoder;
use crate::decode::{AudioInfo, OwnSound};
use crate::demux::es::{Format, Frames};

#[allow(clippy::large_enum_variant)] // one per open file
enum Dec {
    Own(OwnSound),
    /// Vorbis, and on Windows MP3 by its decoder and Opus by libopus. Windows' readers start Opus
    /// early; those of transport and program streams take all MPEG audio for MP2, and MP3 then
    /// gives no sound and no error.
    Counted(Counted),
}

enum Packets {
    Own(OwnSound),
    #[cfg(windows)]
    Mf(crate::win::audio::MfAudioDecoder),
    #[cfg(feature = "worker")]
    Opus(captare_codecs::opus::Decoder),
}

impl Packets {
    fn decode(&mut self, data: &[u8]) -> Result<Vec<f32>> {
        match self {
            Packets::Own(d) => d.decode(data),
            #[cfg(windows)]
            Packets::Mf(d) => d.decode(data),
            #[cfg(feature = "worker")]
            Packets::Opus(d) => d.decode(data),
        }
    }

    fn flush(&mut self) -> Result<Vec<f32>> {
        match self {
            Packets::Own(_) => Ok(Vec::new()),
            #[cfg(windows)]
            Packets::Mf(d) => d.flush(),
            #[cfg(feature = "worker")]
            Packets::Opus(_) => Ok(Vec::new()),
        }
    }

    fn reset(&mut self) -> Result<()> {
        match self {
            Packets::Own(d) => {
                d.flush();
                Ok(())
            }
            #[cfg(windows)]
            Packets::Mf(d) => d.reset(),
            // The start is taken off by [`Counted::trim`].
            #[cfg(feature = "worker")]
            Packets::Opus(d) => {
                d.reset();
                d.set_skip(0);
                Ok(())
            }
        }
    }
}

/// A decoder whose sound is trimmed and timed by counting its samples.
struct Counted {
    dec: Packets,
    /// Where the decoder's output belongs, which is some frames late.
    trim: crate::decode::AudioTrim,
    /// Of files joined into one: which this is, and the second it starts at.
    link: (usize, f64),
    /// For Vorbis.
    sizes: Option<crate::audio::vorbis::Sizes>,
    /// Where the last packet ends.
    until: Option<f64>,
    ended: bool,
}

/// The sample rate and channels of the first MP3 or MP2 frame in `b`.
pub(crate) fn mp3_header(b: &[u8]) -> Option<(u32, u16)> {
    b.windows(4).find_map(|h| {
        if h[0] != 0xFF || !matches!(h[1] & 0xE6, 0xE2 | 0xE4) || matches!(h[2] >> 4, 0 | 15) {
            return None;
        }
        let rate = *[44100u32, 48000, 32000].get((h[2] >> 2 & 3) as usize)?;
        // MPEG-1, MPEG-2 and 2.5.
        let rate = match h[1] >> 3 & 3 {
            3 => rate,
            2 => rate / 2,
            0 => rate / 4,
            _ => return None,
        };
        Some((rate, if h[3] >> 6 == 3 { 1 } else { 2 }))
    })
}

impl Counted {
    fn new(mut dec: Packets, info: &AudioInfo, sizes: Option<crate::audio::vorbis::Sizes>, link: (usize, f64), lead: Option<u64>) -> Result<Counted> {
        dec.reset()?;
        let trim = crate::decode::AudioTrim::new(info.sample_rate, info.channels, lead, sizes.is_some() as u32, false);
        Ok(Counted { dec, trim, link, sizes, until: None, ended: false })
    }
}

/// For Vorbis and Opus: how it is decoded, what it is, and for Vorbis how long its packets are.
#[allow(clippy::type_complexity)]
fn by_headers(format: &Format) -> Result<Option<(Packets, AudioInfo, Option<crate::audio::vorbis::Sizes>)>> {
    Ok(match format {
        Format::Vorbis(h) => {
            let dec = OwnSound::vorbis(h)?;
            let mut info = AudioInfo { sample_rate: 0, channels: 0, channel_mask: 0, codec: "vorbis".into(), mix: None };
            dec.update(&mut info);
            Some((Packets::Own(dec), info, crate::audio::vorbis::headers(h).and_then(crate::audio::vorbis::Sizes::new)))
        }
        #[cfg(feature = "worker")]
        Format::Opus(h) => {
            let channels = h.get(9).copied().unwrap_or(2) as u16;
            let info = AudioInfo { sample_rate: 48000, channels, channel_mask: crate::audio::resample::ch::vorbis_layout(channels as usize), codec: "opus".into(), mix: None };
            Some((Packets::Opus(captare_codecs::opus::Decoder::new(h)?), info, None))
        }
        _ => None,
    })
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
        #[cfg_attr(not(windows), allow(unused_mut))]
        let Some(mut frames) = Frames::open(path)? else { return Ok(None) };
        let duration = frames.duration;
        let counted = match frames.format.clone() {
            f @ (Format::Vorbis(_) | Format::Opus(_)) => by_headers(&f)?,
            #[cfg(windows)]
            Format::Mpeg(layer @ (2 | 3)) => {
                use crate::types::Codec;
                // (MP2 has no name of its own.)
                let (codec, name) = if layer == 2 { (Codec::Other, "mp2") } else { (Codec::Mp3, "mp3") };
                let Some((first, _)) = frames.next()? else { return Ok(None) };
                frames.seek(0.0)?;
                let Some((sample_rate, channels)) = mp3_header(&first) else { return Ok(None) };
                let dec = crate::win::audio::MfAudioDecoder::new(codec, sample_rate, channels, &[])?;
                Some((Packets::Mf(dec), AudioInfo { sample_rate, channels, channel_mask: 0, codec: name.into(), mix: None }, None))
            }
            _ => None,
        };
        if let Some((dec, info, sizes)) = counted {
            let counted = Counted::new(dec, &info, sizes, (0, 0.0), frames.lead())?;
            return Ok(Some(StreamSound { frames, dec: Dec::Counted(counted), info, duration, first: None }));
        }
        let (dec, codec) = match &frames.format {
            Format::Aac(asc) => (OwnSound::Aac(Box::new(AacDecoder::new(asc)?)), "aac".to_string()),
            Format::Ac3 => (OwnSound::Ac3(Box::default()), crate::demux::es::sound_codec(path).filter(|c| c == "eac3").unwrap_or_else(|| "ac3".into())),
            Format::Flac(info) => (OwnSound::Flac(crate::audio::flac::Decoder::new(info)?), "flac".to_string()),
            Format::Pcm(name, rate, channels) => match crate::audio::pcm::Pcm::new(name, *rate, *channels) {
                Some(p) => (OwnSound::Pcm(p), name.to_string()),
                None => return Ok(None),
            },
            _ => return Ok(None),
        };
        let mut s = StreamSound { frames, dec: Dec::Own(dec), info: AudioInfo { sample_rate: 0, channels: 0, channel_mask: 0, codec, mix: None }, duration, first: None };
        // What the decoder gives, not what the container says.
        s.first = s.next()?;
        Ok(s.first.is_some().then_some(s))
    }

    /// The next block of sound (interleaved) and its time, `None` at the end. `info` is what
    /// it is.
    #[allow(clippy::should_implement_trait)] // fallible: not an Iterator
    pub fn next(&mut self) -> Result<Option<(Vec<f32>, f64)>> {
        if let Some(s) = self.first.take() {
            return Ok(Some(s));
        }
        let dec = match &mut self.dec {
            Dec::Own(d) => d,
            Dec::Counted(m) => {
                while !m.ended {
                    let s = match self.frames.next()? {
                        Some((data, time)) => {
                            if let Some((n, from, format)) = self.frames.link().filter(|l| l.0 != m.link.0) {
                                // The next of several files, which may be of another kind.
                                match by_headers(&format) {
                                    Ok(Some((dec, info, sizes))) => {
                                        *m = Counted::new(dec, &info, sizes, (n, from), None)?;
                                        self.info = info;
                                    }
                                    e => {
                                        log::warn!("the sound ends at {from:.3}: {:?}", e.err());
                                        m.ended = true;
                                        break;
                                    }
                                }
                            }
                            let rate = self.info.sample_rate;
                            // A gap in the stream: the sound goes on at its new time.
                            if !self.frames.counted() && m.until.is_some_and(|u| (u - time).abs() > 0.3) {
                                m.trim.restart(false);
                            }
                            let (samples, over) = match &mut m.sizes {
                                Some(s) => {
                                    let n = s.packet(&data) as u64;
                                    (n, self.frames.beyond(time, n, rate))
                                }
                                None if self.info.codec == "opus" => {
                                    let n = crate::mux::ogg::opus_packet_samples(&data).unwrap_or(0) as u64;
                                    (n, self.frames.beyond(time, n, rate))
                                }
                                None => self.frames.samples(&data, time),
                            };
                            m.until = Some(time + samples as f64 / rate as f64);
                            m.trim.on_packet(time - m.link.1, samples, over);
                            m.dec.decode(&data).unwrap_or_else(|e| {
                                log::debug!("{} at {time:.3}: {e:#}", self.info.codec);
                                vec![0.0; samples as usize * self.info.channels as usize]
                            })
                        }
                        None => {
                            m.ended = true;
                            m.dec.flush()?
                        }
                    };
                    if !s.is_empty() {
                        match m.trim.apply(s) {
                            Some((s, t)) => return Ok(Some((s, t + m.link.1))),
                            // (Another file may follow.)
                            None if m.trim.done() && self.frames.link().is_none() => m.ended = true,
                            None => {}
                        }
                    }
                }
                return Ok(None);
            }
        };
        while let Some((frame, time)) = self.frames.next()? {
            match dec.decode(&frame) {
                Ok(s) if !s.is_empty() => {
                    dec.update(&mut self.info);
                    return Ok(Some((s, time)));
                }
                Ok(_) => {}
                // FFmpeg reports a broken frame and goes on with the next one.
                Err(e) => log::debug!("{} at {time:.3}: {e:#}", self.info.codec),
            }
        }
        Ok(None)
    }

    /// The length of the file, which its reader says is `file`.
    pub fn duration_of(&self, file: Option<f64>) -> Option<f64> {
        if self.frames.alone() { self.duration } else { file.or(self.duration) }
    }

    /// To somewhat before `secs`.
    pub fn seek(&mut self, secs: f64) -> Result<()> {
        self.first = None;
        match &mut self.dec {
            Dec::Own(d) => d.flush(),
            Dec::Counted(m) => {
                m.dec.reset()?;
                m.trim.restart(secs <= 0.0);
                if let Some(s) = &mut m.sizes {
                    s.reset();
                }
                (m.until, m.ended) = (None, false);
            }
        }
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

    /// AAC and AC-3 from every container read here, sample for sample what FFmpeg's decoders
    /// give, and after a seek the same sound at the same time (AAC without noise filling, which
    /// is random, as is the noise AC-3 has in place of what it leaves out).
    #[test]
    fn sound_is_ffmpegs() {
        let Some(ff) = ffmpeg() else { return };
        for (name, args) in [
            ("a.ts", vec!["-c:v", "libx264"]),
            ("b.ts", vec!["-c:v", "libx264", "-ac", "1"]),
            ("c.m2ts", vec!["-c:v", "libx264", "-ac", "6", "-b:a", "320k"]),
            ("d.flv", vec!["-c:v", "libx264", "-ar", "44100"]),
            ("e.aac", vec!["-vn", "-ar", "32000"]),
            ("f.ts", vec!["-c:v", "libx264", "-c:a", "ac3", "-ac", "6"]),
            ("g.vob", vec!["-c:v", "mpeg2video", "-c:a", "ac3"]),
            ("h.avi", vec!["-c:v", "mpeg4", "-c:a", "ac3", "-ac", "6"]),
            ("i.ac3", vec!["-vn", "-c:a", "ac3"]),
            ("j.eac3", vec!["-vn", "-c:a", "eac3", "-ac", "6"]),
            ("k.ts", vec!["-c:v", "libx264", "-c:a", "eac3"]),
        ] {
            let f = ff.path(name);
            ff.run(&[&VIDEO[..], &["-c:a", "aac", "-aac_pns", "0"], &args[..], &["-pix_fmt", "yuv420p", &f]].concat());
            let want: Vec<f32> = ff.run(&["-v", "error", "-cpuflags", "0", "-i", &f, "-vn", "-f", "f32le", "-"]).as_chunks::<4>().0.iter().map(|c| f32::from_le_bytes(*c) + 0.0).collect();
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
                let noisy = s.info.codec != "aac";
                let same = |a: &[f32], b: &[f32]| {
                    if !noisy {
                        return a.iter().zip(b).take(20_000).all(|(a, b)| (a - b).abs() < 1e-5);
                    }
                    let (e, all) = a.iter().zip(b).take(20_000).fold((0.0, 0.0), |(e, all), (a, b)| (e + (a - b).powi(2), all + b * b));
                    e <= all * 1e-3
                };
                let near = (0..=48).any(|n| [(n, 0), (0, n)].iter().any(|(x, y)| same(&a[x * ch..], &b[y * ch..])));
                assert!(near, "{name} from {at}: other sound");
            }
            // Past the end there is nothing.
            s.seek(60.0).unwrap();
            assert!(s.next().unwrap().is_none(), "{name}");
        }
    }

    /// MP3 in transport and program streams, which Windows' own readers give no sound for.
    #[cfg(windows)]
    #[test]
    fn mp3_in_streams_is_heard() {
        let Some(ff) = ffmpeg() else { return };
        for (name, args) in [("a.ts", &["-c:v", "libx264"][..]), ("b.ts", &["-c:v", "libx264", "-ac", "1", "-ar", "44100"]), ("c.m2ts", &["-vn", "-ar", "24000"]), ("d.mpg", &["-c:v", "mpeg2video", "-f", "vob"])] {
            let f = ff.path(name);
            ff.run(&[&VIDEO[..], &["-c:a", "libmp3lame", "-b:a", "160k"], args, &["-pix_fmt", "yuv420p", &f]].concat());
            let want: Vec<f32> = ff.run(&["-v", "error", "-i", &f, "-vn", "-f", "f32le", "-"]).as_chunks::<4>().0.iter().map(|c| f32::from_le_bytes(*c)).collect();
            let mut s = StreamSound::open(Path::new(&f)).unwrap().unwrap();
            let (got, first) = all(&mut s);
            let ch = s.info.channels as usize;
            let n = got.len().min(want.len());
            let (e, power) = got[..n].iter().zip(&want[..n]).fold((0.0f64, 0.0f64), |(e, p), (a, b)| (e + (a - b).powi(2) as f64, p + b.powi(2) as f64));
            let snr = 10.0 * (power / e).log10();
            eprintln!("{name}: {:?}, {} samples from {first:?}, FFmpeg {}, {snr:.1} dB", s.info, got.len() / ch, want.len() / ch);
            assert!(got.len().abs_diff(want.len()) <= 1152 * ch && snr > 80.0, "{name}: {} and {} samples, {snr:.1} dB", got.len(), want.len());
            for at in [0.0, 1.37, 4.9] {
                s.seek(at).unwrap();
                let (later, from) = all(&mut s);
                let from = from.unwrap();
                assert!(from <= at.max(first.unwrap()) + 0.001 && from > at - 0.5, "{name}: landed at {from} for {at}");
                let skip = ((from - first.unwrap()) * s.info.sample_rate as f64).round() as usize;
                let (a, b) = (&later[4 * 1152 * ch..], &got[(skip + 4 * 1152) * ch..]);
                let same = |x: usize, y: usize| a[x * ch..].iter().zip(&b[y * ch..]).take(20_000).all(|(a, b)| (a - b).abs() < 1e-3);
                assert!((0..=2).any(|n| same(n, 0) || same(0, n)), "{name} from {at}: other sound");
            }
        }
    }

    /// Recordings that begin and end in the middle of a frame.
    #[test]
    fn cut_recordings_are_ffmpegs() {
        let Some(ff) = crate::filter::reftool::ffmpeg() else { return };
        let mut bad = Vec::new();
        for (name, codec) in [("a.aac", "aac"), ("a.ac3", "ac3"), ("a.eac3", "eac3"), ("a.mp3", "libmp3lame")] {
            let (whole, cut) = (ff.path(name), ff.path(&format!("cut_{name}")));
            ff.run(&["-v", "error", "-f", "lavfi", "-i", "aevalsrc='0.4*sin(900*t*(1+t))|0.3*sin(2000*t)':s=48000:d=3", "-c:a", codec, "-b:a", "128k", &whole]);
            let b = std::fs::read(&whole).unwrap();
            std::fs::write(&cut, &b[b.len() / 3 + 37..b.len() - 99]).unwrap();
            let want = ff.run(&["-v", "quiet", "-cpuflags", "0", "-i", &cut, "-f", "f32le", "-"]);
            let want: Vec<f32> = want.as_chunks::<4>().0.iter().map(|c| f32::from_le_bytes(*c)).collect();
            let mut got = Vec::new();
            let mut says = None;
            match crate::decode::Reader::open(Path::new(&cut), false, true) {
                Ok(mut r) => {
                    says = r.duration;
                    while let Some((s, _)) = r.next_sound().unwrap() {
                        got.extend(s);
                    }
                }
                Err(e) => bad.push(format!("{name}: {e:#}")),
            }
            // The first frames of MP3 need bytes from before the cut: what decoders put in
            // their place differs.
            let skip = if name == "a.mp3" { 3 * 1152 * 2 } else { 0 };
            let worst = got.iter().zip(&want).skip(skip).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max);
            let text = format!("{name}: {} samples for {}, worst {worst:e}, {says:?} s", got.len(), want.len());
            eprintln!("{text}");
            if got.len() != want.len() || worst > 1e-4 || says.is_none_or(|s| (s - want.len() as f64 / 96000.0).abs() > 0.1) {
                bad.push(text);
            }
        }
        assert!(bad.is_empty(), "{}", bad.join("\n"));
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
        for (name, codec) in [("a.ts", "aac"), ("b.flv", "aac"), ("c.aac", "aac"), ("d.ts", "ac3"), ("e.vob", "ac3"), ("f.avi", "ac3"), ("g.ac3", "ac3"), ("h.eac3", "eac3"), ("i.ts", "libmp3lame"), ("j.mp3", "libmp3lame"), ("k.flac", "flac"), ("l.ogg", "libvorbis"), ("m.opus", "libopus"), ("n.avi", "libmp3lame")] {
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
