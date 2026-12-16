//! What a Vorbis stream's headers and its packets' first bytes say: how many samples each packet
//! gives, as FFmpeg's vorbis_parser.c. The sound itself is decoded by the system.
//! Rust port of FFmpeg (LGPL-2.1-or-later), see NOTICE.

/// The three headers of a Matroska CodecPrivate (or any laced as Xiph does it).
pub fn headers(private: &[u8]) -> Option<[&[u8]; 3]> {
    let (2, mut at) = (*private.first()?, 1) else { return None };
    let mut size = || -> Option<usize> {
        let mut n = 0;
        loop {
            let b = *private.get(at)?;
            at += 1;
            n += b as usize;
            if b != 255 {
                return Some(n);
            }
        }
    };
    let (a, b) = (size()?, size()?);
    let all = private.get(at..)?;
    let h = [all.get(..a)?, all.get(a..a.checked_add(b)?)?, all.get(a + b..)?];
    (h.iter().zip([1, 3, 5]).all(|(h, kind)| h.first() == Some(&kind) && h.get(1..7) == Some(b"vorbis"))).then_some(h)
}

/// Bits from the end of the data to its start.
#[derive(Clone)]
struct Backwards<'a> {
    b: &'a [u8],
    at: usize,
}

impl Backwards<'_> {
    fn left(&self) -> usize {
        (self.b.len() * 8).saturating_sub(self.at)
    }

    fn bits(&mut self, n: usize) -> u32 {
        (0..n).fold(0, |v, _| {
            let byte = self.b.len().checked_sub(1 + self.at / 8).map_or(0, |i| self.b[i]);
            let bit = byte >> (7 - self.at % 8) & 1;
            self.at += 1;
            v << 1 | bit as u32
        })
    }
}

/// How many samples the packets of a stream give.
#[derive(Debug, Clone)]
pub struct Sizes {
    /// Of a short and a long block.
    blocks: [u32; 2],
    /// Whether each mode has long blocks.
    long: Vec<bool>,
    mode_mask: u8,
    /// The bit that says what the block before a long one was.
    before_mask: u8,
    before: u32,
}

impl Sizes {
    /// From the stream's headers; `None` when they are broken.
    pub fn new(headers: [&[u8]; 3]) -> Option<Sizes> {
        let b = *headers[0].get(28)?;
        let blocks = [1 << (b & 15), 1 << (b >> 4)];
        // The modes stand last: 1 bit, two numbers of 16 bits that are 0, and a mapping of 8
        // (up to 63) each, before them how many there are, behind them a bit that is 1.
        let mut g = Backwards { b: headers[2], at: 0 };
        loop {
            if g.left() <= 97 {
                return None;
            }
            if g.bits(1) == 1 {
                break;
            }
        }
        let modes = g.clone();
        let (mut n, mut count) = (0, None);
        while g.left() >= 97 {
            if g.bits(8) > 63 || g.bits(16) != 0 || g.bits(16) != 0 {
                break;
            }
            g.bits(1);
            n += 1;
            if n > 64 {
                break;
            }
            if g.clone().bits(6) + 1 == n {
                count = Some(n);
            }
        }
        let count = count?;
        let mut g = modes;
        let mut long: Vec<bool> = (0..count)
            .map(|_| {
                g.bits(40);
                g.bits(1) == 1
            })
            .collect();
        long.reverse();
        let bits = 32 - (count - 1).leading_zeros().min(31);
        let mode_mask = (((1u32 << bits) - 1) << 1) as u8;
        Some(Sizes { blocks, long, mode_mask, before_mask: ((mode_mask | 1) as u32 + 1) as u8, before: blocks[0] })
    }

    /// The samples of the next packet.
    pub fn packet(&mut self, data: &[u8]) -> u32 {
        let Some(&b) = data.first().filter(|b| *b & 1 == 0) else { return 0 };
        let mode = if self.long.len() == 1 { 0 } else { (b & self.mode_mask) as usize >> 1 };
        let Some(&long) = self.long.get(mode) else { return 0 };
        if long {
            self.before = self.blocks[(b & self.before_mask != 0) as usize];
        }
        let now = self.blocks[long as usize];
        let samples = (self.before + now) >> 2;
        self.before = now;
        samples
    }

    /// After a seek.
    pub fn reset(&mut self) {
        self.before = self.blocks[0];
    }
}

#[cfg(all(test, any(windows, target_os = "linux"), feature = "platform"))]
mod tests {
    use super::*;

    /// Surround sound: every channel on its own place, as FFmpeg has them.
    #[test]
    fn channels_are_ffmpegs() {
        let Some(ff) = crate::filter::reftool::ffmpeg() else { return };
        if crate::decode::lacking::skips("every file", "vorbis") {
            return;
        }
        for (name, n) in [("a.mkv", 6), ("b.ogg", 6), ("c.webm", 3), ("d.ogg", 1), ("e.ogg", 8), ("f.mkv", 2)] {
            let f = ff.path(name);
            let tones = (0..n).map(|c| format!("0.3*sin({}*t)", 2000 + 700 * c)).collect::<Vec<_>>().join("|");
            let layout = ["", "mono", "stereo", "3.0", "", "", "5.1", "", "7.1"][n];
            ff.run(&["-v", "error", "-f", "lavfi", "-i", &format!("aevalsrc='{tones}':s=48000:d=3:c={layout}"), "-c:a", "libvorbis", "-q:a", "8", &f]);
            let want: Vec<f32> = ff.run(&["-v", "error", "-i", &f, "-f", "f32le", "-"]).as_chunks::<4>().0.iter().map(|c| f32::from_le_bytes(*c)).collect();
            let mut r = crate::decode::Reader::open(std::path::Path::new(&f), false, true).unwrap();
            let mut got = Vec::new();
            while let Some((s, _)) = r.next_sound().unwrap() {
                got.extend(s);
            }
            let a = r.audio.clone().unwrap();
            eprintln!("{name}: {a:?}, {} samples for {}", got.len(), want.len());
            assert_eq!(a.channels as usize, n, "{name}");
            assert!(got.len().abs_diff(want.len()) <= n, "{name}: {} samples for {}", got.len(), want.len());
            let worst = got.iter().zip(&want).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max);
            assert!(worst < 1e-3, "{name}: {worst} apart");
        }
    }

    /// Broken headers and packets give nothing, and no panic.
    #[test]
    fn broken_headers_are_refused() {
        let mut seed = 5u32;
        let mut rand = || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 11) as u8
        };
        let mut good = vec![2, 30, 8];
        good.extend([&[1][..], b"vorbis", &[0; 21], &[0xB8, 1], &[3], b"vorbis", &[0], &[5], b"vorbis"].concat());
        good.extend([0x40; 40]);
        assert!(headers(&good).is_some());
        for n in 0..good.len() {
            let _ = headers(&good[..n]).and_then(Sizes::new);
        }
        for _ in 0..20_000 {
            let mut b = good.clone();
            for x in &mut b[40..] {
                *x = rand() & rand() & rand();
            }
            if let Some(mut s) = headers(&b).and_then(Sizes::new) {
                for _ in 0..8 {
                    assert!(s.packet(&[rand()]) <= 1 << 14);
                }
            }
        }
    }
}
