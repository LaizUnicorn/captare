// Rust port of FFmpeg (LGPL-2.1-or-later), see NOTICE
//! Plain sound samples of every kind FFmpeg's decoders take (pcm.c, pcm_tablegen.h). The systems'
//! readers know some of them in some files.

#[cfg(all(any(windows, target_os = "linux"), feature = "platform"))]
use super::super::decode::AudioInfo;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    U8,
    S8,
    /// Whole numbers of 2 to 4 bytes.
    Int(usize),
    F32,
    F64,
    ALaw,
    MuLaw,
}

const NAMES: [&str; 14] = [
    "pcm_u8", "pcm_s8", "pcm_s16le", "pcm_s16be", "pcm_s24le", "pcm_s24be", "pcm_s32le", "pcm_s32be", "pcm_f32le", "pcm_f32be", "pcm_f64le", "pcm_f64be", "pcm_alaw", "pcm_mulaw",
];

/// FFmpeg's name for what is called `name`, when it is decoded here.
pub fn name(name: &str) -> Option<&'static str> {
    NAMES.into_iter().find(|n| *n == name)
}

/// `ff_get_pcm_codec_id` for signed numbers of `bits`, and floating-point ones.
pub fn name_of(bits: u32, float: bool, big: bool) -> Option<&'static str> {
    let kind = match (float, bits) {
        (true, 32 | 64) => format!("pcm_f{bits}"),
        (false, 1..=8) => return Some("pcm_s8"),
        (false, 9..=32) => format!("pcm_s{}", bits.div_ceil(8) * 8),
        _ => return None,
    };
    name(&format!("{kind}{}", if big { "be" } else { "le" }))
}

pub struct Pcm {
    kind: Kind,
    big: bool,
    #[cfg_attr(not(all(any(windows, target_os = "linux"), feature = "platform")), allow(dead_code))]
    rate: u32,
    channels: u16,
}

impl Pcm {
    pub fn new(name: &str, rate: u32, channels: u16) -> Option<Pcm> {
        let kind = match name {
            "pcm_u8" => Kind::U8,
            "pcm_s8" => Kind::S8,
            "pcm_s16le" | "pcm_s16be" => Kind::Int(2),
            "pcm_s24le" | "pcm_s24be" => Kind::Int(3),
            "pcm_s32le" | "pcm_s32be" => Kind::Int(4),
            "pcm_f32le" | "pcm_f32be" => Kind::F32,
            "pcm_f64le" | "pcm_f64be" => Kind::F64,
            "pcm_alaw" => Kind::ALaw,
            "pcm_mulaw" => Kind::MuLaw,
            _ => return None,
        };
        Some(Pcm { kind, big: name.ends_with("be"), rate, channels: channels.max(1) })
    }

    /// How many bytes the samples of one moment take.
    pub fn frame(&self) -> usize {
        let one = match self.kind {
            Kind::U8 | Kind::S8 | Kind::ALaw | Kind::MuLaw => 1,
            Kind::Int(n) => n,
            Kind::F32 => 4,
            Kind::F64 => 8,
        };
        one * self.channels as usize
    }

    pub fn channels(&self) -> usize {
        self.channels as usize
    }

    #[cfg(all(any(windows, target_os = "linux"), feature = "platform"))]
    pub fn update(&self, info: &mut AudioInfo) -> bool {
        let changed = (info.sample_rate, info.channels) != (self.rate, self.channels);
        (info.sample_rate, info.channels, info.channel_mask, info.mix) = (self.rate, self.channels, 0, None);
        changed
    }

    pub fn decode(&self, data: &[u8]) -> Vec<f32> {
        // (What is left of a moment isn't played.)
        let data = &data[..data.len() - data.len() % self.frame()];
        let turned = |b: &[u8]| {
            let mut a = [0u8; 8];
            a[..b.len()].copy_from_slice(b);
            if self.big {
                a[..b.len()].reverse();
            }
            a
        };
        match self.kind {
            Kind::U8 => data.iter().map(|b| (*b as f32 - 128.0) / 128.0).collect(),
            Kind::S8 => data.iter().map(|b| *b as i8 as f32 / 128.0).collect(),
            Kind::Int(n) => data.chunks_exact(n).map(|b| ((u32::from_le_bytes(turned(b)[..4].try_into().unwrap_or_default()) << (32 - 8 * n)) as i32 as f64 / 2147483648.0) as f32).collect(),
            Kind::F32 => data.as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(turned(b)[..4].try_into().unwrap_or_default())).collect(),
            Kind::F64 => data.as_chunks::<8>().0.iter().map(|b| f64::from_le_bytes(turned(b)) as f32).collect(),
            Kind::ALaw => data.iter().map(|b| alaw(*b) as f32 / 32768.0).collect(),
            Kind::MuLaw => data.iter().map(|b| mulaw(*b) as f32 / 32768.0).collect(),
        }
    }
}

/// `alaw2linear`
fn alaw(v: u8) -> i32 {
    let v = v as i32 ^ 0x55;
    let (seg, low) = ((v & 0x70) >> 4, v & 15);
    let t = if seg > 0 { (2 * low + 1 + 32) << (seg + 2) } else { (2 * low + 1) << 3 };
    if v & 0x80 != 0 { t } else { -t }
}

/// `ulaw2linear`
fn mulaw(v: u8) -> i32 {
    let v = !v as i32;
    let t = (((v & 15) << 3) + 0x84) << ((v & 0x70) >> 4);
    if v & 0x80 != 0 { 0x84 - t } else { t - 0x84 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_kind_gives_the_same_sound() {
        // A half up and a quarter down, as each stores them.
        let all: [(&str, &[u8]); 12] = [
            ("pcm_u8", &[192, 96]),
            ("pcm_s8", &[64, 0xE0]),
            ("pcm_s16le", &[0, 0x40, 0, 0xE0]),
            ("pcm_s16be", &[0x40, 0, 0xE0, 0]),
            ("pcm_s24le", &[0, 0, 0x40, 0, 0, 0xE0]),
            ("pcm_s24be", &[0x40, 0, 0, 0xE0, 0, 0]),
            ("pcm_s32le", &[0, 0, 0, 0x40, 0, 0, 0, 0xE0]),
            ("pcm_s32be", &[0x40, 0, 0, 0, 0xE0, 0, 0, 0]),
            ("pcm_f32le", &[0, 0, 0, 0x3F, 0, 0, 0x80, 0xBE]),
            ("pcm_f32be", &[0x3F, 0, 0, 0, 0xBE, 0x80, 0, 0]),
            ("pcm_f64le", &[0, 0, 0, 0, 0, 0, 0xE0, 0x3F, 0, 0, 0, 0, 0, 0, 0xD0, 0xBF]),
            ("pcm_f64be", &[0x3F, 0xE0, 0, 0, 0, 0, 0, 0, 0xBF, 0xD0, 0, 0, 0, 0, 0, 0]),
        ];
        for (n, bytes) in all {
            let p = Pcm::new(n, 48000, 1).unwrap();
            assert_eq!(p.decode(bytes), [0.5, -0.25], "{n}");
            // Half a sample more is nothing.
            if p.frame() > 1 {
                assert_eq!(p.decode(&[bytes, &[1]].concat()), [0.5, -0.25], "{n}");
            }
        }
        // The ends and the middle of the two curves (ITU-T G.711).
        assert_eq!([0x2A, 0xAA, 0x55, 0xD5].map(alaw), [-32256, 32256, -8, 8]);
        assert_eq!([0x00, 0x80, 0x7F, 0xFF].map(mulaw), [-32124, 32124, 0, 0]);
        assert_eq!([name_of(24, false, true), name_of(64, true, false), name_of(20, false, false), name_of(16, true, false)], [Some("pcm_s24be"), Some("pcm_f64le"), Some("pcm_s24le"), None]);
    }
}
