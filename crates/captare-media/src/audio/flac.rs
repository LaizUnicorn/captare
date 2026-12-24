//! FLAC decoding, sample for sample as FFmpeg's (it is lossless): Windows' decoder takes whole
//! files only, and both systems' readers lose the place at a seek.

use anyhow::{Result, anyhow, bail};

/// What STREAMINFO says.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Info {
    /// The block size of a stream whose blocks are all as long.
    pub block: Option<u32>,
    pub rate: u32,
    pub channels: u16,
    pub bits: u32,
    /// All samples (per channel), when known.
    pub samples: Option<u64>,
}

impl Info {
    /// From the 34 bytes of STREAMINFO, with or without the stream's marker and the block's head
    /// in front (Matroska, and MP4 has a version there).
    pub fn new(b: &[u8]) -> Option<Info> {
        let b = b.strip_prefix(b"fLaC").and_then(|b| b.get(4..)).unwrap_or(b);
        let (least, most) = (u16::from_be_bytes([*b.first()?, *b.get(1)?]), u16::from_be_bytes([*b.get(2)?, *b.get(3)?]));
        let n = u64::from_be_bytes(b.get(10..18)?.try_into().ok()?);
        let info = Info {
            block: (least == most && most > 0).then_some(most as u32),
            rate: (n >> 44) as u32,
            channels: (n >> 41 & 7) as u16 + 1,
            bits: (n >> 36 & 31) as u32 + 1,
            samples: Some(n & 0xF_FFFF_FFFF).filter(|n| *n > 0),
        };
        (info.rate > 0 && info.bits >= 4).then_some(info)
    }
}

/// A frame's header.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Header {
    /// Its own length in bytes.
    pub len: usize,
    /// Its first sample's number.
    pub at: u64,
    pub samples: u32,
    pub rate: u32,
    pub channels: u16,
    /// How the channels are stored (over 7: one with the difference).
    layout: u8,
    pub bits: u32,
}

fn crc8(b: &[u8]) -> u8 {
    b.iter().fold(0, |c, x| (0..8).fold(c ^ x, |c, _| if c & 0x80 != 0 { c << 1 ^ 7 } else { c << 1 }))
}

/// The header at the front of `b`, `None` when none is there.
pub fn header(b: &[u8], info: &Info) -> Option<Header> {
    if b.len() < 6 || b[0] != 0xFF || b[1] & 0xFE != 0xF8 || b[3] & 1 != 0 {
        return None;
    }
    // The number, written as UTF-8 would write it.
    let ones = b[4].leading_ones() as usize;
    if ones == 1 || ones > 7 {
        return None;
    }
    let mut number = b[4] as u64 & (0x7F >> ones);
    for x in b.get(5..5 + ones.saturating_sub(1))? {
        if x >> 6 != 2 {
            return None;
        }
        number = number << 6 | (x & 0x3F) as u64;
    }
    let mut at = 5 + ones.saturating_sub(1);
    let mut more = |n: usize| {
        let v = b.get(at..at + n)?.iter().fold(0u32, |v, x| v << 8 | *x as u32);
        at += n;
        Some(v)
    };
    let samples = match b[2] >> 4 {
        0 => return None,
        1 => 192,
        n @ 2..=5 => 576 << (n - 2),
        6 => more(1)? + 1,
        7 => more(2)? + 1,
        n => 256 << (n - 8),
    };
    let rate = match b[2] & 15 {
        0 => info.rate,
        n @ 1..=11 => [88200, 176400, 192000, 8000, 16000, 22050, 24000, 32000, 44100, 48000, 96000][n as usize - 1],
        12 => more(1)? * 1000,
        13 => more(2)?,
        14 => more(2)? * 10,
        _ => return None,
    };
    let layout = b[3] >> 4;
    let channels = match layout {
        0..=7 => layout as u16 + 1,
        8..=10 => 2,
        _ => return None,
    };
    let bits = match b[3] >> 1 & 7 {
        0 => info.bits,
        3 => return None,
        n => [8, 12, 0, 16, 20, 24, 32][n as usize - 1],
    };
    if rate == 0 || *b.get(at)? != crc8(&b[..at]) {
        return None;
    }
    let first = if b[1] & 1 == 1 { number } else { number * info.block.unwrap_or(samples) as u64 };
    Some(Header { len: at + 1, at: first, samples, rate, channels, layout, bits })
}

/// Bits, the first ones first.
struct Bits<'a> {
    b: &'a [u8],
    at: usize,
}

impl Bits<'_> {
    /// The next 32 bits, zeros after the end.
    fn look(&self) -> u32 {
        let i = self.at / 8;
        let word = match self.b.get(i..i + 8) {
            Some(b) => u64::from_be_bytes(b.try_into().unwrap_or_default()),
            None => (0..8).fold(0, |v, k| v << 8 | self.b.get(i + k).copied().unwrap_or(0) as u64),
        };
        (word << (self.at % 8) >> 32) as u32
    }

    fn step(&mut self, n: u32) -> Result<()> {
        self.at += n as usize;
        if self.at > self.b.len() * 8 {
            bail!("a frame that is cut off");
        }
        Ok(())
    }

    fn bits(&mut self, n: u32) -> Result<u32> {
        if n == 0 {
            return Ok(0);
        }
        let v = self.look() >> (32 - n);
        self.step(n)?;
        Ok(v)
    }

    /// With a sign, up to 33 bits.
    fn signed(&mut self, n: u32) -> Result<i64> {
        if n == 0 {
            return Ok(0);
        }
        let v = if n > 32 { (self.bits(n - 32)? as i64) << 32 | self.bits(32)? as i64 } else { self.bits(n)? as i64 };
        Ok(v << (64 - n) >> (64 - n))
    }

    /// How many zeros stand before the next one.
    fn zeros(&mut self) -> Result<u32> {
        let mut n = 0;
        loop {
            let k = self.look().leading_zeros();
            if k < 32 {
                self.step(k + 1)?;
                return Ok(n + k);
            }
            self.step(32)?;
            n += 32;
        }
    }
}

pub struct Decoder {
    info: Info,
    /// What the last frame was.
    last: (u32, u16),
}

impl Decoder {
    pub fn new(extradata: &[u8]) -> Result<Decoder> {
        let info = Info::new(extradata).ok_or_else(|| anyhow!("no FLAC stream info"))?;
        Ok(Decoder { info, last: (info.rate, info.channels) })
    }

    pub fn sample_rate(&self) -> u32 {
        self.last.0
    }

    pub fn channels(&self) -> u16 {
        self.last.1
    }

    /// The channels in FLAC's order, which is not always what that many stand for elsewhere.
    pub fn channel_mask(&self) -> u64 {
        [0x4, 0x3, 0x7, 0x33, 0x37, 0x3F, 0x70F, 0x63F][(self.last.1 as usize - 1).min(7)]
    }

    /// How many samples (per channel) a frame says it has.
    pub fn samples(&self, data: &[u8]) -> u32 {
        header(data, &self.info).map_or(0, |h| h.samples)
    }

    /// One frame's samples, interleaved.
    pub fn decode(&mut self, data: &[u8]) -> Result<Vec<f32>> {
        let h = header(data, &self.info).ok_or_else(|| anyhow!("no FLAC frame"))?;
        let mut b = Bits { b: data, at: h.len * 8 };
        let (n, ch) = (h.samples as usize, h.channels as usize);
        let mut all = vec![vec![0i64; n]; ch];
        for (c, s) in all.iter_mut().enumerate() {
            // The difference takes a bit more.
            let side = matches!((h.layout, c), (8 | 10, 1) | (9, 0));
            subframe(&mut b, s, h.bits + side as u32)?;
        }
        if let [a, b] = &mut all[..] {
            for (x, y) in a.iter_mut().zip(b) {
                match h.layout {
                    8 => *y = x.wrapping_sub(*y),
                    9 => *x = x.wrapping_add(*y),
                    10 => {
                        let mid = x.wrapping_shl(1) | (*y & 1);
                        (*x, *y) = (mid.wrapping_add(*y) >> 1, mid.wrapping_sub(*y) >> 1);
                    }
                    _ => {}
                }
            }
        }
        self.last = (h.rate, h.channels);
        let scale = 1.0 / (1u64 << (h.bits - 1)) as f64;
        let mut out = vec![0f32; n * ch];
        for (c, s) in all.iter().enumerate() {
            for (o, v) in out[c..].iter_mut().step_by(ch).zip(s) {
                *o = (*v as f64 * scale) as f32;
            }
        }
        Ok(out)
    }
}

/// One channel of a frame.
fn subframe(b: &mut Bits, s: &mut [i64], mut bits: u32) -> Result<()> {
    if b.bits(1)? != 0 {
        bail!("a broken FLAC subframe");
    }
    let kind = b.bits(6)?;
    let wasted = if b.bits(1)? == 1 { b.zeros()? + 1 } else { 0 };
    if wasted >= bits {
        bail!("a FLAC subframe without bits");
    }
    bits -= wasted;
    match kind {
        0 => s.fill(b.signed(bits)?),
        1 => {
            for x in s.iter_mut() {
                *x = b.signed(bits)?;
            }
        }
        8..=12 | 32..=63 => {
            let order = if kind >= 32 { kind as usize - 31 } else { kind as usize - 8 };
            if order > s.len() {
                bail!("a FLAC frame shorter than its predictor");
            }
            for x in &mut s[..order] {
                *x = b.signed(bits)?;
            }
            const FIXED: [&[i64]; 5] = [&[], &[1], &[2, -1], &[3, -3, 1], &[4, -6, 4, -1]];
            let (mut from, mut shift) = ([0i64; 32], 0);
            if kind >= 32 {
                let size = b.bits(4)? + 1;
                shift = b.signed(5)?;
                if size == 16 || shift < 0 {
                    bail!("a broken FLAC predictor");
                }
                for c in &mut from[..order] {
                    *c = b.signed(size)?;
                }
            } else {
                from[..order].copy_from_slice(FIXED[order]);
            }
            residual(b, s, order)?;
            // The factors in the order of the samples they go with.
            let from = &mut from[..order];
            from.reverse();
            for i in order..s.len() {
                let (before, rest) = s.split_at_mut(i);
                let sum = before[i - order..].iter().zip(&*from).fold(0i64, |a, (x, c)| a.wrapping_add(x.wrapping_mul(*c)));
                // (No good stream needs more; a broken one must not grow without end.)
                rest[0] = rest[0].wrapping_add(sum >> shift) << 30 >> 30;
            }
        }
        _ => bail!("a FLAC subframe of an unknown kind"),
    }
    if wasted > 0 {
        s.iter_mut().for_each(|x| *x <<= wasted);
    }
    Ok(())
}

/// What the prediction of `s[order..]` is off by.
fn residual(b: &mut Bits, s: &mut [i64], order: usize) -> Result<()> {
    let size = match b.bits(2)? {
        0 => 4,
        1 => 5,
        _ => bail!("FLAC residuals of an unknown kind"),
    };
    let parts = 1usize << b.bits(4)?;
    let each = s.len() / parts;
    if each * parts != s.len() || each < order {
        bail!("broken FLAC partitions");
    }
    for p in 0..parts {
        let part = &mut s[if p == 0 { order } else { p * each }..(p + 1) * each];
        let k = b.bits(size)?;
        if k == (1 << size) - 1 {
            let raw = b.bits(5)?;
            for x in part {
                *x = b.signed(raw)?;
            }
            continue;
        }
        for x in part {
            let v = (b.zeros()? as u64) << k | b.bits(k)? as u64;
            *x = (v >> 1) as i64 ^ -((v & 1) as i64);
        }
    }
    Ok(())
}

#[cfg(all(test, any(windows, target_os = "linux"), feature = "platform"))]
mod tests {
    use super::*;
    use crate::decode::Reader;
    use crate::filter::reftool::ffmpeg;

    /// Every depth, rate and number of channels: bit for bit FFmpeg's, from FLAC files, Matroska
    /// and MP4.
    #[test]
    fn flac_is_ffmpegs() {
        let Some(ff) = ffmpeg() else { return };
        const ONE: &str = "aevalsrc=0.4*sin(2*PI*(300*t+200*t*t))+0.1*random(0):s=48000:d=2";
        const TWO: &str = "aevalsrc=0.4*sin(2*PI*(300*t+200*t*t))+0.1*random(0)|0.4*sin(2*PI*(300*t+200*t*t)):s=44100:d=2";
        for (i, (name, from, args)) in [
            ("a.flac", ONE, &["-sample_fmt", "s16"][..]),
            ("b.flac", TWO, &["-sample_fmt", "s16"]),
            ("c.flac", TWO, &["-sample_fmt", "s32", "-compression_level", "12"]),
            ("d.mkv", TWO, &["-sample_fmt", "s16", "-compression_level", "0"]),
            ("e.mp4", TWO, &["-sample_fmt", "s32", "-strict", "-2"]),
            ("f.flac", ONE, &["-sample_fmt", "s16", "-ac", "6", "-ar", "96000"]),
            ("g.flac", "aevalsrc=0:s=32000:d=2", &["-sample_fmt", "s16"]),
            ("h.flac", ONE, &["-sample_fmt", "s32", "-bits_per_raw_sample", "32", "-strict", "-2"]),
            ("i.flac", ONE, &["-sample_fmt", "s16", "-ar", "11025", "-frame_size", "1000"]),
        ].into_iter().enumerate() {
            let f = ff.path(name);
            ff.run(&[&["-v", "error", "-f", "lavfi", "-i", from, "-c:a", "flac"][..], args, &[&f]].concat());
            let want: Vec<f32> = ff.run(&["-v", "error", "-i", &f, "-f", "f32le", "-"]).as_chunks::<4>().0.iter().map(|c| f32::from_le_bytes(*c)).collect();
            let mut r = Reader::open(std::path::Path::new(&f), false, true).unwrap();
            for at in [None, Some(1.3), Some(0.0)] {
                if let Some(at) = at {
                    r.seek(at).unwrap();
                }
                let (mut got, mut first) = (Vec::new(), None);
                while let Some((s, t)) = r.next_sound().unwrap() {
                    first.get_or_insert(t);
                    got.extend(s);
                }
                let (a, first) = (r.audio.clone().unwrap(), first.unwrap());
                assert!(first <= at.unwrap_or(0.0), "{name} from {at:?}: landed at {first}");
                let skip = (first * a.sample_rate as f64).round() as usize * a.channels as usize;
                // Matroska's times are in milliseconds.
                let want = if i == 3 { &want[want.len() - got.len()..] } else { &want[skip..] };
                assert_eq!(got.len(), want.len(), "{name} from {at:?}: {a:?}");
                assert!(got == want, "{name} from {at:?}: other samples");
            }
        }
    }

    /// Damaged frames give errors at worst.
    #[test]
    fn damaged_frames_are_harmless() {
        let mut seed = 3u32;
        let mut rand = || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 11) as u8
        };
        for bits in [16u64, 32] {
            let mut info = vec![4, 0, 4, 0, 0, 0, 0, 0, 0, 0];
            info.extend((48000u64 << 44 | 1 << 41 | (bits - 1) << 36).to_be_bytes());
            let mut d = Decoder::new(&info).unwrap();
            let mut good = 0;
            for round in 0..30_000 {
                let mut b: Vec<u8> = (0..400 + round % 300).map(|_| rand() & rand()).collect();
                b[..5].copy_from_slice(&[0xFF, 0xF8, if round % 2 == 0 { 0x6A } else { 0x1A }, [0x10, 0x80, 0x90, 0xA0][round % 4], 0]);
                let n = if round % 2 == 0 { 6 } else { 5 };
                b[n] = crc8(&b[..n]);
                b[n + 1] = [0, 2, 0x10, 0x18, 0x40, 0x7E, 0x50][round % 7];
                good += d.decode(&b).is_ok_and(|s| s.iter().all(|x| x.is_finite())) as u32;
            }
            assert!(good > 0);
        }
    }
}
