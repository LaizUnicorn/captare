//! The AAC AudioSpecificConfig as FFmpeg reads it: `ff_mpeg4audio_get_config_gb`
//! (libavcodec/mpeg4audio.c) for what the demuxer reports, and for what the decoder gives
//! the channel count of `decode_ga_specific_config`, `decode_pce` and `count_channels` with
//! its sample rate rule (libavcodec/aac/aacdec.c).
//!
//! Rust port of FFmpeg n9.1 (LGPL-2.1-or-later), see NOTICE.

use anyhow::{Result, bail};

/// `ff_mpeg4audio_sample_rates`.
const SAMPLE_RATES: [u32; 16] = [96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000, 7350, 0, 0, 0];
/// `ff_mpeg4audio_channels`.
const CHANNELS: [u32; 15] = [0, 1, 2, 3, 4, 5, 6, 8, 0, 0, 0, 7, 8, 24, 8];
/// `ff_mpa_freq_tab` (old MP3-on-MP4 files).
const MPA_RATES: [u32; 3] = [44100, 48000, 32000];

const AOT_NULL: u32 = 0;
const AOT_AAC_MAIN: u32 = 1;
const AOT_AAC_LC: u32 = 2;
const AOT_AAC_SSR: u32 = 3;
const AOT_AAC_LTP: u32 = 4;
const AOT_SBR: u32 = 5;
const AOT_AAC_SCALABLE: u32 = 6;
const AOT_ER_AAC_LC: u32 = 17;
const AOT_ER_AAC_SCALABLE: u32 = 20;
const AOT_ER_BSAC: u32 = 22;
const AOT_ER_AAC_LD: u32 = 23;
const AOT_PS: u32 = 29;
const AOT_ESCAPE: u32 = 31;
const AOT_ALS: u32 = 36;
const AOT_ER_AAC_ELD: u32 = 39;
const AOT_USAC: u32 = 42;

/// MSB-first bits, zeros past the end (as FFmpeg's padded GetBitContext).
struct Bits<'a> {
    d: &'a [u8],
    pos: usize,
}

impl Bits<'_> {
    fn peek(&self, n: u32) -> u32 {
        let mut v = 0u32;
        for i in 0..n as usize {
            let p = self.pos + i;
            let byte = self.d.get(p / 8).copied().unwrap_or(0);
            v = (v << 1) | ((byte >> (7 - p % 8)) & 1) as u32;
        }
        v
    }

    fn bits(&mut self, n: u32) -> u32 {
        let v = self.peek(n);
        self.pos += n as usize;
        v
    }

    fn left(&self) -> isize {
        self.d.len() as isize * 8 - self.pos as isize
    }

    fn object_type(&mut self) -> u32 {
        let o = self.bits(5);
        if o == AOT_ESCAPE { 32 + self.bits(6) } else { o }
    }

    fn sample_rate(&mut self) -> (u32, u32) {
        let i = self.bits(4);
        (if i == 0x0f { self.bits(24) } else { SAMPLE_RATES[i as usize] }, i)
    }
}

/// `MPEG4AudioConfig`, the fields used here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Config {
    pub object_type: u32,
    pub sampling_index: u32,
    pub sample_rate: u32,
    pub chan_config: u32,
    pub channels: u32,
    /// -1 unknown (implicit signalling possible), 0 absent, 1 present.
    pub sbr: i32,
    pub ps: i32,
    pub ext_object_type: u32,
    pub ext_sample_rate: u32,
    /// Samples per frame at the core rate (960/1024, 480/512 for LD and ELD; 0 for others).
    pub frame_length: u32,
    /// Where the object type's specific config starts, in bits.
    specific: usize,
}

/// `ff_mpeg4audio_get_config_gb`. ALS stops after its marker (`parse_config_ALS` is not
/// needed for AAC), without the sync extension search.
pub fn parse(asc: &[u8], sync_extension: bool) -> Result<Config> {
    if asc.is_empty() {
        bail!("AAC: no AudioSpecificConfig");
    }
    let mut g = Bits { d: asc, pos: 0 };
    let mut object_type = g.object_type();
    let (sample_rate, sampling_index) = g.sample_rate();
    let chan_config = g.bits(4);
    let Some(&channels) = CHANNELS.get(chan_config as usize) else { bail!("Invalid chan_config {chan_config}") };
    let (mut sbr, mut ps) = (-1i32, -1i32);
    let (mut ext_object_type, mut ext_sample_rate);
    // the second test: W6132 Annex YYYY draft MP3onMP4
    if object_type == AOT_SBR || (object_type == AOT_PS && !(g.peek(3) & 0x03 != 0 && g.peek(9) & 0x3F == 0)) {
        if object_type == AOT_PS {
            ps = 1;
        }
        ext_object_type = AOT_SBR;
        sbr = 1;
        ext_sample_rate = g.sample_rate().0;
        object_type = g.object_type();
        if object_type == AOT_ER_BSAC {
            g.bits(4); // ext_chan_config
        }
    } else {
        ext_object_type = AOT_NULL;
        ext_sample_rate = 0;
    }
    let mut specific = g.pos;
    let mut frame_length = 0;
    if object_type == AOT_ALS {
        g.bits(5);
        if g.peek(24) != u32::from_be_bytes([0, b'A', b'L', b'S']) {
            g.bits(24);
        }
        specific = g.pos;
        return Ok(Config { object_type, sampling_index, sample_rate, chan_config, channels, sbr, ps, ext_object_type, ext_sample_rate, frame_length, specific });
    }
    match object_type {
        AOT_AAC_MAIN | AOT_AAC_LC | AOT_AAC_SSR | AOT_AAC_LTP | AOT_ER_AAC_LC => {
            frame_length = if g.bits(1) == 1 { 960 } else { 1024 }; // frame_length_short
        }
        AOT_ER_AAC_LD | AOT_ER_AAC_ELD => {
            frame_length = if g.bits(1) == 1 { 480 } else { 512 };
        }
        AOT_USAC => {
            if g.bits(5) == 0x1f {
                g.bits(24); // usacSamplingFrequency
            }
            // coreSbrFrameLengthIndex
            let idx = g.bits(3);
            let short = idx == 0 || idx == 2;
            // sbr_ratio 2 and 3 (index 4 is ratio 1, and FFmpeg's ratio 4 branch is unreachable)
            let (mult, div) = match idx {
                2 => (8, 3),
                3 => (2, 1),
                _ => (1, 1),
            };
            frame_length = (if short { 768 } else { 1024 }) * mult / div;
        }
        _ => {}
    }
    if ext_object_type != AOT_SBR && sync_extension {
        while g.left() > 15 {
            if g.peek(11) == 0x2b7 {
                // sync extension
                g.bits(11);
                ext_object_type = g.object_type();
                if ext_object_type == AOT_SBR {
                    sbr = g.bits(1) as i32;
                    if sbr == 1 {
                        ext_sample_rate = g.sample_rate().0;
                        if ext_sample_rate == sample_rate {
                            sbr = -1;
                        }
                    }
                }
                if g.left() > 11 && g.bits(11) == 0x548 {
                    ps = g.bits(1) as i32;
                }
                break;
            }
            g.bits(1);
        }
    }
    // PS requires SBR
    if sbr == 0 {
        ps = 0;
    }
    // implicit PS only in the HE-AACv2 profile
    if (ps == -1 && object_type != AOT_AAC_LC) || channels & !1 != 0 {
        ps = 0;
    }
    Ok(Config { object_type, sampling_index, sample_rate, chan_config, channels, sbr, ps, ext_object_type, ext_sample_rate, frame_length, specific })
}

/// An AAC track's frame size as FFmpeg's demuxer knows it after probing (used for the
/// discard padding of the last packet and frame counts): the decoder's output frame
/// (`avctx->frame_size = samples` in aac_decode_frame_int, taken into codecpar by
/// avformat_find_stream_info), which is the config's frame length (960 or 1024) doubled
/// where explicit SBR raises the rate. Implicit SBR is only found in the stream: 1024 there.
pub fn frame_size(asc: &[u8]) -> Option<u32> {
    let c = parse(asc, true).ok()?;
    if c.frame_length == 0 {
        return None;
    }
    Some(c.frame_length << u32::from(c.sbr == 1 && c.ext_sample_rate > c.sample_rate))
}

/// The (sample rate, channels) FFmpeg's MP4 demuxer gives an AAC track
/// (`ff_mp4_read_dec_config_descr`).
pub fn demuxed(asc: &[u8]) -> Result<(u32, u32)> {
    let c = parse(asc, true)?;
    let rate = if c.object_type == AOT_PS && c.sampling_index < 3 {
        MPA_RATES[c.sampling_index as usize]
    } else if c.ext_sample_rate != 0 {
        c.ext_sample_rate
    } else {
        c.sample_rate
    };
    Ok((rate, c.channels))
}

/// The (sample rate, channels) FFmpeg's AAC decoder outputs for this AudioSpecificConfig,
/// as signalled in it: one channel with SBR is decoded as stereo (parametric stereo, "HE-AAC
/// mono as stereo"), and SBR doubles the core rate. None for configs not decoded here
/// (ELD, USAC, invalid ones): the container's values hold then. SBR or PS only signalled in
/// the stream (implicit signalling) is not seen here.
pub fn decoded(asc: &[u8]) -> Option<(u32, u32)> {
    let mut c = parse(asc, true).ok()?;
    if c.sampling_index > 12 {
        return None;
    }
    if !matches!(c.object_type, AOT_AAC_MAIN | AOT_AAC_LC | AOT_AAC_SSR | AOT_AAC_LTP | AOT_ER_AAC_LC | AOT_ER_AAC_LD) {
        return None;
    }
    // decode_ga_specific_config
    let mut g = Bits { d: asc, pos: c.specific };
    g.bits(1); // frame_length_short
    if g.bits(1) == 1 {
        g.bits(14); // coreCoderDelay
    }
    g.bits(1); // extension_flag
    if c.object_type == AOT_AAC_SCALABLE || c.object_type == AOT_ER_AAC_SCALABLE {
        g.bits(3); // layerNr
    }
    let count = if c.chan_config == 0 {
        g.bits(4); // element_instance_tag
        pce_channels(&mut g)?
    } else {
        // ff_aac_set_default_channel_config: the layouts of ff_mpeg4audio_channels
        if c.channels == 0 {
            return None;
        }
        c.channels
    };
    if count > 1 {
        c.ps = 0;
    } else if c.sbr == 1 && c.ps == -1 {
        c.ps = 1;
    }
    let channels = if count == 1 && c.ps == 1 { 2 } else { count };
    if channels == 0 {
        return None;
    }
    let upsampled = c.sbr == 1 && c.ext_sample_rate > c.sample_rate;
    Some((c.sample_rate << u32::from(upsampled), channels))
}

/// `decode_pce` up to the channel map, counted as `count_channels` counts it: a channel pair
/// is two, coupling channels none.
fn pce_channels(g: &mut Bits) -> Option<u32> {
    g.bits(2); // object_type
    g.bits(4); // sampling_index
    let (front, side, back) = (g.bits(4), g.bits(4), g.bits(4));
    let (lfe, assoc, cc) = (g.bits(2), g.bits(3), g.bits(4));
    if g.bits(1) == 1 {
        g.bits(4); // mono_mixdown_tag
    }
    if g.bits(1) == 1 {
        g.bits(4); // stereo_mixdown_tag
    }
    if g.bits(1) == 1 {
        g.bits(3); // mixdown_coeff_index, pseudo_surround
    }
    if g.left() < (5 * (front + side + back + cc) + 4 * (lfe + assoc + cc)) as isize {
        return None;
    }
    let mut n = 0;
    for _ in 0..front + side + back {
        n += 1 + g.bits(1); // a channel pair counts twice
        g.bits(4); // element tag
    }
    for _ in 0..lfe {
        n += 1;
        g.bits(4);
    }
    Some(n)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_configs() {
        // AAC LC 44.1 kHz mono and 48 kHz stereo
        assert_eq!(demuxed(&[0x12, 0x08]).unwrap(), (44100, 1));
        assert_eq!(decoded(&[0x12, 0x08]), Some((44100, 1)));
        assert_eq!(demuxed(&[0x11, 0x90]).unwrap(), (48000, 2));
        assert_eq!(decoded(&[0x11, 0x90]), Some((48000, 2)));
        // 5.1
        assert_eq!(decoded(&[0x11, 0xB0]), Some((48000, 6)));
        // frame sizes: 1024, and 960 with frameLengthFlag (48 kHz mono)
        assert_eq!(frame_size(&[0x11, 0x88]), Some(1024));
        assert_eq!(frame_size(&[0x11, 0x8C]), Some(960));
        assert_eq!(decoded(&[0x11, 0x8C]), Some((48000, 1)));
    }

    #[test]
    fn explicit_sbr_and_ps() {
        // hierarchical HE-AAC: object 5, 24 kHz core mono, 48 kHz SBR, then LC
        let he = [0x2B, 0x09, 0x88, 0x00];
        let c = parse(&he, true).unwrap();
        assert_eq!((c.object_type, c.sbr, c.sample_rate, c.ext_sample_rate), (AOT_AAC_LC, 1, 24000, 48000));
        assert_eq!(demuxed(&he).unwrap(), (48000, 1));
        assert_eq!(frame_size(&he), Some(2048));
        // FFmpeg decodes HE-AAC mono as stereo
        assert_eq!(decoded(&he), Some((48000, 2)));
        // hierarchical HE-AAC v2: object 29
        let ps = [0xEB, 0x09, 0x88, 0x00];
        assert_eq!(parse(&ps, true).unwrap().ps, 1);
        assert_eq!(decoded(&ps), Some((48000, 2)));
        // HE-AAC stereo stays stereo, without PS
        let st = [0x2B, 0x11, 0x88, 0x00];
        assert_eq!(parse(&st, true).unwrap().ps, 0);
        assert_eq!(decoded(&st), Some((48000, 2)));
    }

    #[test]
    fn sync_extension_with_a_pce() {
        // FFmpeg's FATE sample al_sbr_ps_04_new.mp4: LC 16 kHz, a PCE with one channel,
        // then the 0x2b7 sync extension (SBR to 32 kHz) without 0x548: PS stays unknown
        // and the decoder takes it on for the one channel
        let asc = [0x14, 0x00, 0x06, 0x04, 0x00, 0x00, 0x00, 0x00, 0x56, 0xE5, 0xA8];
        let c = parse(&asc, true).unwrap();
        assert_eq!((c.object_type, c.sample_rate, c.chan_config, c.sbr, c.ext_sample_rate, c.ps), (AOT_AAC_LC, 16000, 0, 1, 32000, -1));
        assert_eq!(demuxed(&asc).unwrap(), (32000, 0));
        assert_eq!(decoded(&asc), Some((32000, 2)));
        // without the sync extension search it is plain LC
        assert_eq!(parse(&asc, false).unwrap().sbr, -1);
    }
}
