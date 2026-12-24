//! AC-3 (ATSC A/52) and E-AC-3 (its annex E) decoder: every channel mode, coupling,
//! rematrixing, block switching, dither, dynamic range control as the stream asks for it, and
//! for E-AC-3 the adaptive hybrid transform, spectral extension and the dependent substream
//! that adds channels. What FFmpeg doesn't decode either gives an error: enhanced coupling,
//! the reduced sample rates of E-AC-3 and more than one programme (the first is decoded).
//!
//! The samples are FFmpeg's bit for bit (its plain C code, `-cpuflags 0`), the dither noise
//! included.
//!
//! Follows FFmpeg n9.1 libavcodec/ac3dec.c, ac3dec_float.c, eac3dec.c, ac3.c, ac3_parser.c,
//! ac3dsp.c and libavutil/lfg.h.
//! Rust port of FFmpeg (LGPL-2.1-or-later), see NOTICE.

// Loops and tables mirror FFmpeg's C so the port can be checked line by line.
#![allow(clippy::needless_range_loop, clippy::explicit_counter_loop, clippy::excessive_precision)]

mod tables;
#[cfg(test)]
mod tests;

use anyhow::{Result, bail};

use super::aac::dec::bits::Bits;
use super::aac::dec::dsp::vector_fmul_window;
use super::aac::dec::tx::Mdct;
use super::aac::mdct::kbd_window;
use super::resample::{Encoding, MixLevels, ch};
use tables::*;

const MAX_CHANNELS: usize = 7;
const MAX_OUT: usize = 16;
const MAX_CPL_BANDS: usize = 18;
const SPX_MAX_BANDS: usize = 17;
/// The coupling channel's index.
const CPL: usize = 0;
const BLOCK: usize = 256;
const CRITICAL_BANDS: usize = 50;
/// `AC3_FRAME_BUFFER_SIZE`.
const MOST: usize = 32768;

/// `exp_strategy`
const REUSE: u8 = 0;
/// `dba_mode`
const DBA_NEW: u8 = 1;
const DBA_NONE: u8 = 2;
const DBA_RESERVED: u8 = 3;
/// `channel_mode`
const DUAL_MONO: usize = 0;
const MONO: usize = 1;
const STEREO: usize = 2;
/// `frame_type`
const INDEPENDENT: u8 = 0;
const DEPENDENT: u8 = 1;
const CONVERTED: u8 = 2;

const CHANNELS: [usize; 8] = [2, 1, 2, 3, 3, 4, 4, 5];
/// `ff_ac3_channel_layout_tab`
const LAYOUTS: [u64; 8] = [
    ch::STEREO,
    ch::FRONT_CENTER,
    ch::STEREO,
    ch::SURROUND,
    ch::STEREO | ch::BACK_CENTER,
    ch::SURROUND | ch::BACK_CENTER,
    ch::STEREO | ch::SIDE_LEFT | ch::SIDE_RIGHT,
    ch::SURROUND | ch::SIDE_LEFT | ch::SIDE_RIGHT,
];
/// `ff_ac3_dec_channel_map`: which of the stream's channels each output channel is.
const ORDER: [[[usize; 6]; 2]; 8] = [
    [[0, 1, 0, 0, 0, 0], [0, 1, 2, 0, 0, 0]],
    [[0, 0, 0, 0, 0, 0], [0, 1, 0, 0, 0, 0]],
    [[0, 1, 0, 0, 0, 0], [0, 1, 2, 0, 0, 0]],
    [[0, 2, 1, 0, 0, 0], [0, 2, 1, 3, 0, 0]],
    [[0, 1, 2, 0, 0, 0], [0, 1, 3, 2, 0, 0]],
    [[0, 2, 1, 3, 0, 0], [0, 2, 1, 4, 3, 0]],
    [[0, 1, 2, 3, 0, 0], [0, 1, 4, 2, 3, 0]],
    [[0, 2, 1, 3, 4, 0], [0, 2, 1, 5, 3, 4]],
];
/// `ff_eac3_custom_channel_map_locations`: whether a place is one channel, and which channels.
const PLACES: [(bool, u64); 16] = [
    (true, ch::FRONT_LEFT),
    (true, ch::FRONT_CENTER),
    (true, ch::FRONT_RIGHT),
    (true, ch::SIDE_LEFT),
    (true, ch::SIDE_RIGHT),
    (false, ch::FRONT_LEFT_OF_CENTER | ch::FRONT_RIGHT_OF_CENTER),
    (false, ch::BACK_LEFT | ch::BACK_RIGHT),
    (false, ch::BACK_CENTER),
    (false, ch::TOP_CENTER),
    (false, 1 << 33 | 1 << 34), // surround direct
    (false, 1 << 31 | 1 << 32), // wide
    (false, ch::TOP_FRONT_LEFT | ch::TOP_FRONT_RIGHT),
    (false, ch::TOP_FRONT_CENTER),
    (false, ch::TOP_BACK_LEFT | ch::TOP_BACK_RIGHT),
    (false, ch::LOW_FREQUENCY_2),
    (true, ch::LOW_FREQUENCY),
];
/// `ff_ac3_gain_levels`
const GAINS: [f32; 9] = [std::f32::consts::SQRT_2, 1.189_207_1, 1.0, 0.840_896_4, std::f32::consts::FRAC_1_SQRT_2, 0.594_603_54, 0.5, 0.0, 0.353_553_38];
/// `ff_eac3_gain_levels_lfe`
const LFE_GAINS: [f32; 32] = [
    3.162275, 2.818382, 2.511886, 2.238719, 1.995261, 1.778278, 1.584893, 1.412536, 1.258924, 1.122018, 1.0, 0.891251, 0.794328, 0.707946, 0.630957, 0.562341, 0.501187, 0.446683, 0.398107, 0.354813, 0.316227,
    0.281838, 0.251188, 0.223872, 0.199526, 0.177828, 0.158489, 0.141253, 0.125892, 0.112201, 0.1, 0.089125,
];
const RATES: [u32; 3] = [48000, 44100, 32000];
/// `ff_ac3_rematrix_band_tab`
const REMATRIX_BANDS: [usize; 5] = [13, 25, 37, 61, 253];
const DEFAULT_CPL_BANDS: [u8; MAX_CPL_BANDS] = [0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 1, 1, 0, 1, 1, 1, 1, 1];
const DEFAULT_SPX_BANDS: [u8; SPX_MAX_BANDS] = [0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 1, 0, 1, 0, 1, 0, 1];
const SLOW_DECAY: [i32; 4] = [0x0f, 0x11, 0x13, 0x15];
const FAST_DECAY: [i32; 4] = [0x3f, 0x53, 0x67, 0x7b];
const SLOW_GAIN: [i32; 4] = [0x540, 0x4d8, 0x478, 0x410];
const DB_PER_BIT: [i32; 4] = [0x000, 0x700, 0x900, 0xb00];
const FLOOR: [i32; 8] = [0x2f0, 0x2b0, 0x270, 0x230, 0x1f0, 0x170, 0x0f0, -0x800];
const FAST_GAIN: [i32; 8] = [0x080, 0x100, 0x180, 0x200, 0x280, 0x300, 0x380, 0x400];
/// `ff_ac3_quantization_tab`
const MANTISSA_BITS: [u32; 16] = [0, 3, 5, 7, 11, 15, 5, 6, 7, 8, 9, 10, 11, 12, 14, 16];

/// `scale_factors`: 2^-e.
#[inline]
fn scale(e: i8) -> f32 {
    f32::from_bits((127 - e.clamp(0, 24) as u32) << 23)
}

/// `SYMMETRIC_DEQUANT`
#[inline]
fn dequant(code: i32, levels: i32) -> i32 {
    ((code - (levels >> 1)) * (1 << 24)) / levels
}

/// `get_sbits`
#[inline]
fn signed(b: &mut Bits, n: u32) -> i32 {
    ((b.get(n) << (32 - n)) as i32) >> (32 - n)
}

/// Why a header was refused, where the decoder goes on differently.
enum Refused {
    /// The frame before is repeated.
    Conceal,
    /// The packet gives nothing.
    Drop(&'static str),
}

/// What `ff_ac3_parse_header` reads.
#[derive(Default, Clone)]
struct Header {
    bitstream_id: u32,
    num_blocks: usize,
    center_mix_level: usize,
    surround_mix_level: usize,
    center_mix_level_ltrt: usize,
    surround_mix_level_ltrt: usize,
    lfe_mix_level: Option<usize>,
    preferred_downmix: u32,
    sr_code: usize,
    sr_shift: u32,
    sample_rate: u32,
    channel_mode: usize,
    lfe_on: bool,
    frame_size: usize,
    frame_type: u8,
    channel_map: u32,
}

impl Header {
    fn parse(b: &mut Bits) -> Result<Header, Refused> {
        use Refused::*;
        if b.get(16) != 0x0B77 {
            return Err(Drop("no sync word"));
        }
        let bitstream_id = b.show(29) & 0x1F;
        if bitstream_id > 16 {
            return Err(Conceal);
        }
        let mut h = Header { bitstream_id, num_blocks: 6, center_mix_level: 5, surround_mix_level: 6, ..Default::default() };
        if bitstream_id <= 10 {
            b.skip(16); // crc1
            h.sr_code = b.get(2) as usize;
            if h.sr_code == 3 {
                return Err(Conceal);
            }
            let code = b.get(6) as usize;
            if code > 37 {
                return Err(Conceal);
            }
            b.skip(5 + 3); // bsid, bsmod
            h.channel_mode = b.get(3) as usize;
            if h.channel_mode == STEREO {
                b.skip(2); // dsurmod
            } else {
                if h.channel_mode & 1 != 0 && h.channel_mode != MONO {
                    h.center_mix_level = [4, 5, 6, 5][b.get(2) as usize];
                }
                if h.channel_mode & 4 != 0 {
                    h.surround_mix_level = [4, 6, 7, 6][b.get(2) as usize];
                }
            }
            h.lfe_on = b.get1() == 1;
            h.sr_shift = bitstream_id.max(8) - 8;
            h.sample_rate = RATES[h.sr_code] >> h.sr_shift;
            h.frame_size = FRAME_SIZE[code][h.sr_code] as usize * 2;
            h.frame_type = CONVERTED;
            h.ac3(b);
        } else {
            h.frame_type = b.get(2) as u8;
            if h.frame_type == 3 {
                return Err(Conceal);
            }
            let substream = b.get(3);
            h.frame_size = (b.get(11) as usize + 1) << 1;
            if h.frame_size < 7 {
                return Err(Conceal);
            }
            h.sr_code = b.get(2) as usize;
            if h.sr_code == 3 {
                let code = b.get(2) as usize;
                if code == 3 {
                    return Err(Conceal);
                }
                h.sample_rate = RATES[code] / 2;
                h.sr_shift = 1;
            } else {
                h.num_blocks = [1, 2, 3, 6][b.get(2) as usize];
                h.sample_rate = RATES[h.sr_code];
            }
            h.channel_mode = b.get(3) as usize;
            h.lfe_on = b.get1() == 1;
            if substream != 0 {
                return Err(Conceal);
            }
            h.eac3(b)?;
        }
        Ok(h)
    }

    /// Programmes in a frame: two with two independent mono channels.
    fn programmes(&self) -> usize {
        if self.channel_mode == DUAL_MONO { 2 } else { 1 }
    }

    /// `ac3_parse_header`
    fn ac3(&mut self, b: &mut Bits) {
        for _ in 0..self.programmes() {
            b.skip(5); // dialnorm
            if b.get1() == 1 {
                b.skip(8); // compr
            }
            if b.get1() == 1 {
                b.skip(8); // language code
            }
            if b.get1() == 1 {
                b.skip(7); // production information
            }
        }
        b.skip(2); // copyright, original
        if self.bitstream_id != 6 {
            for _ in 0..2 {
                if b.get1() == 1 {
                    b.skip(14); // time code
                }
            }
        } else {
            // The alternate syntax, whose preferred downmix and Lt/Rt levels FFmpeg leaves out.
            if b.get1() == 1 {
                b.skip(2 + 3 + 3);
                self.center_mix_level = b.get(3) as usize;
                self.surround_mix_level = (b.get(3) as usize).clamp(3, 7);
            }
            if b.get1() == 1 {
                b.skip(2 + 2 + 10);
            }
        }
        if b.get1() == 1 {
            let n = b.get(6) + 1;
            b.skip(8 * n);
        }
    }

    /// `eac3_parse_header`
    fn eac3(&mut self, b: &mut Bits) -> Result<(), Refused> {
        b.skip(5); // bsid
        for _ in 0..self.programmes() {
            b.skip(5); // dialnorm
            if b.get1() == 1 {
                b.skip(8); // compr
            }
        }
        if self.frame_type == DEPENDENT && b.get1() == 1 {
            self.channel_map = b.get(16);
            if places(self.channel_map).fold(0, |m, p| m | p.1).count_ones() as usize > MAX_OUT {
                return Err(Refused::Drop("too many channels"));
            }
        }
        // mixing metadata
        if b.get1() == 1 {
            if self.channel_mode > STEREO {
                self.preferred_downmix = b.get(2);
                if self.channel_mode & 1 != 0 {
                    self.center_mix_level_ltrt = b.get(3) as usize;
                    self.center_mix_level = b.get(3) as usize;
                }
                if self.channel_mode & 4 != 0 {
                    self.surround_mix_level_ltrt = (b.get(3) as usize).clamp(3, 7);
                    self.surround_mix_level = (b.get(3) as usize).clamp(3, 7);
                }
            }
            if self.lfe_on && b.get1() == 1 {
                self.lfe_mix_level = Some(b.get(5) as usize);
            }
            if self.frame_type == INDEPENDENT {
                for _ in 0..self.programmes() {
                    if b.get1() == 1 {
                        b.skip(6);
                    }
                }
                if b.get1() == 1 {
                    b.skip(6);
                }
                match b.get(2) {
                    1 => b.skip(5),
                    2 => b.skip(12),
                    3 => {
                        let n = (b.get(5) + 2) << 3;
                        b.skip(n);
                    }
                    _ => {}
                }
                if self.channel_mode < STEREO {
                    for _ in 0..self.programmes() {
                        if b.get1() == 1 {
                            b.skip(8 + 6);
                        }
                    }
                }
                if b.get1() == 1 {
                    for _ in 0..self.num_blocks {
                        if self.num_blocks == 1 || b.get1() == 1 {
                            b.skip(5);
                        }
                    }
                }
            }
        }
        // informational metadata
        if b.get1() == 1 {
            b.skip(3 + 2);
            if self.channel_mode == STEREO {
                b.skip(2 + 2);
            }
            if self.channel_mode >= 6 {
                b.skip(2);
            }
            for _ in 0..self.programmes() {
                if b.get1() == 1 {
                    b.skip(8);
                }
            }
            if self.sr_code != 3 {
                b.skip(1);
            }
        }
        if self.frame_type == INDEPENDENT && self.num_blocks != 6 {
            b.skip(1); // converter synchronisation
        }
        if self.frame_type == CONVERTED && (self.num_blocks == 6 || b.get1() == 1) {
            b.skip(6); // AC-3 frame size code
        }
        if b.get1() == 1 {
            let n = b.get(6) + 1;
            b.skip(7);
            // (The flag that more follows, for Atmos: FFmpeg then takes a second byte even when
            // there is none.)
            let more = b.get1();
            b.skip(8 * (n - 1).max(more));
        }
        Ok(())
    }
}

/// Samples per channel a packet holds, by its frames' headers.
pub fn packet_samples(mut data: &[u8]) -> usize {
    let mut n = 0;
    while let Ok(h) = Header::parse(&mut Bits::new(&data[..data.len().min(256)])) {
        if h.frame_type != DEPENDENT {
            n += h.num_blocks * BLOCK;
        }
        data = data.get(h.frame_size..).unwrap_or_default();
    }
    n
}

/// The places a `chanmap` names.
fn places(map: u32) -> impl Iterator<Item = (bool, u64)> {
    PLACES.iter().enumerate().filter(move |(i, _)| map & (1 << (15 - i)) != 0).map(|(_, p)| *p)
}

/// `AC3BitAllocParameters`
#[derive(Default, Clone, Copy)]
struct Allocation {
    sr_code: usize,
    sr_shift: u32,
    slow_gain: i32,
    slow_decay: i32,
    fast_decay: i32,
    db_per_bit: i32,
    floor: i32,
    cpl_fast_leak: i32,
    cpl_slow_leak: i32,
}

/// `AVLFG`, the dither's noise.
#[cfg_attr(test, derive(Clone))]
struct Noise {
    state: [u32; 64],
    at: usize,
}

impl Noise {
    fn new() -> Noise {
        Noise { state: NOISE_SEED, at: 0 }
    }

    /// `av_lfg_get`
    #[inline]
    fn get(&mut self) -> u32 {
        let i = self.at;
        let v = self.state[i.wrapping_sub(24) & 63].wrapping_add(self.state[i.wrapping_sub(55) & 63]);
        self.state[i & 63] = v;
        self.at = i.wrapping_add(1);
        v
    }
}

/// Mantissas read together with an earlier one (`mant_groups`).
#[derive(Default)]
struct Groups {
    b1: ([i32; 2], usize),
    b2: ([i32; 2], usize),
    b4: Option<i32>,
}

type PerChannel<T> = [T; MAX_CHANNELS];

/// What a seek clears: FFmpeg's context from `frame_type` on.
#[cfg_attr(test, derive(Clone))]
struct State {
    input: Vec<u8>,
    header: Header,
    frame_type: u8,
    frame_size: usize,
    num_blocks: usize,
    channel_mode: usize,
    lfe_on: bool,
    eac3: bool,
    channels: usize,
    fbw: usize,
    lfe_ch: usize,
    out_channels: usize,
    /// The channel mode and whether there is an LFE channel.
    out_mode: (usize, bool),
    prev_out_mode: (usize, bool),
    /// No downmixing is done here, but FFmpeg starts as if it had been, which counts for the
    /// first block with transforms of different lengths.
    downmixed: bool,

    snr_offset_strategy: u32,
    block_switch_syntax: bool,
    dither_flag_syntax: bool,
    bit_allocation_syntax: bool,
    fast_gain_syntax: bool,
    dba_syntax: bool,
    skip_syntax: bool,

    cpl_in_use: [bool; 6],
    cpl_strategy_exists: [bool; 6],
    in_cpl: PerChannel<bool>,
    phase_flags_in_use: bool,
    phase_flags: [bool; MAX_CPL_BANDS],
    num_cpl_bands: usize,
    cpl_band_struct: [u8; MAX_CPL_BANDS],
    cpl_band_sizes: [u8; 22],
    first_cpl_coords: PerChannel<bool>,
    cpl_coords: PerChannel<[i32; MAX_CPL_BANDS]>,

    spx_in_use: bool,
    uses_spx: PerChannel<bool>,
    spx_atten_code: PerChannel<i8>,
    spx_src_start: usize,
    spx_dst_start: usize,
    spx_dst_end: usize,
    num_spx_bands: usize,
    spx_band_struct: [u8; SPX_MAX_BANDS],
    spx_band_sizes: [u8; 22],
    first_spx_coords: PerChannel<bool>,
    spx_noise: PerChannel<[f32; SPX_MAX_BANDS]>,
    spx_signal: PerChannel<[f32; SPX_MAX_BANDS]>,

    uses_aht: PerChannel<bool>,
    pre_mantissa: Vec<[[i32; 6]; BLOCK]>,

    dynamic_range: [f32; 2],
    start_freq: PerChannel<usize>,
    end_freq: PerChannel<usize>,
    num_rematrixing_bands: usize,
    rematrixing_flags: [bool; 4],

    num_exp_groups: PerChannel<usize>,
    dexps: PerChannel<[i8; BLOCK]>,
    exp_strategy: [PerChannel<u8>; 6],

    alloc: Allocation,
    first_cpl_leak: bool,
    snr_offset: PerChannel<i32>,
    fast_gain: PerChannel<i32>,
    bap: PerChannel<[u8; BLOCK]>,
    psd: PerChannel<[i16; BLOCK]>,
    band_psd: PerChannel<[i16; CRITICAL_BANDS]>,
    mask: PerChannel<[i16; CRITICAL_BANDS]>,
    dba_mode: PerChannel<u8>,
    dba: PerChannel<Vec<(usize, usize, i32)>>,

    dither: PerChannel<bool>,
    block_switch: PerChannel<bool>,

    coeffs: Vec<[f32; BLOCK]>,
    scaled: Vec<[f32; BLOCK]>,
    delay: Vec<[f32; BLOCK]>,
    /// Each output channel's last block, repeated for what can't be decoded.
    last: Vec<[f32; BLOCK]>,
    out: Vec<[f32; BLOCK * 6]>,
}

impl State {
    fn new(downmixed: bool) -> State {
        State {
            input: vec![0; MOST + 64],
            header: Header::default(),
            frame_type: 0,
            frame_size: 0,
            num_blocks: 0,
            channel_mode: 0,
            lfe_on: false,
            eac3: false,
            channels: 0,
            fbw: 0,
            lfe_ch: 0,
            out_channels: 0,
            out_mode: (0, false),
            prev_out_mode: (0, false),
            downmixed,
            snr_offset_strategy: 0,
            block_switch_syntax: false,
            dither_flag_syntax: false,
            bit_allocation_syntax: false,
            fast_gain_syntax: false,
            dba_syntax: false,
            skip_syntax: false,
            cpl_in_use: [false; 6],
            cpl_strategy_exists: [false; 6],
            in_cpl: [false; MAX_CHANNELS],
            phase_flags_in_use: false,
            phase_flags: [false; MAX_CPL_BANDS],
            num_cpl_bands: 0,
            cpl_band_struct: [0; MAX_CPL_BANDS],
            cpl_band_sizes: [0; 22],
            first_cpl_coords: [false; MAX_CHANNELS],
            cpl_coords: [[0; MAX_CPL_BANDS]; MAX_CHANNELS],
            spx_in_use: false,
            uses_spx: [false; MAX_CHANNELS],
            spx_atten_code: [0; MAX_CHANNELS],
            spx_src_start: 0,
            spx_dst_start: 0,
            spx_dst_end: 0,
            num_spx_bands: 0,
            spx_band_struct: [0; SPX_MAX_BANDS],
            spx_band_sizes: [0; 22],
            first_spx_coords: [false; MAX_CHANNELS],
            spx_noise: [[0.0; SPX_MAX_BANDS]; MAX_CHANNELS],
            spx_signal: [[0.0; SPX_MAX_BANDS]; MAX_CHANNELS],
            uses_aht: [false; MAX_CHANNELS],
            pre_mantissa: vec![[[0; 6]; BLOCK]; MAX_CHANNELS],
            dynamic_range: [0.0; 2],
            start_freq: [0; MAX_CHANNELS],
            end_freq: [0; MAX_CHANNELS],
            num_rematrixing_bands: 0,
            rematrixing_flags: [false; 4],
            num_exp_groups: [0; MAX_CHANNELS],
            dexps: [[0; BLOCK]; MAX_CHANNELS],
            exp_strategy: [[0; MAX_CHANNELS]; 6],
            alloc: Allocation::default(),
            first_cpl_leak: false,
            snr_offset: [0; MAX_CHANNELS],
            fast_gain: [0; MAX_CHANNELS],
            bap: [[0; BLOCK]; MAX_CHANNELS],
            psd: [[0; BLOCK]; MAX_CHANNELS],
            band_psd: [[0; CRITICAL_BANDS]; MAX_CHANNELS],
            mask: [[0; CRITICAL_BANDS]; MAX_CHANNELS],
            dba_mode: [0; MAX_CHANNELS],
            dba: Default::default(),
            dither: [false; MAX_CHANNELS],
            block_switch: [false; MAX_CHANNELS],
            coeffs: vec![[0.0; BLOCK]; MAX_CHANNELS],
            scaled: vec![[0.0; BLOCK]; MAX_CHANNELS],
            delay: vec![[0.0; BLOCK]; MAX_OUT],
            last: vec![[0.0; BLOCK]; MAX_OUT],
            out: vec![[0.0; BLOCK * 6]; MAX_OUT],
        }
    }
}

pub struct Ac3Decoder {
    tx_128: Mdct,
    tx_256: Mdct,
    window: Vec<f32>,
    noise: Noise,
    s: Box<State>,
    sample_rate: u32,
    layout: u64,
    mix: Option<MixLevels>,
}

impl Default for Ac3Decoder {
    fn default() -> Self {
        Ac3Decoder::new()
    }
}

impl Ac3Decoder {
    pub fn new() -> Ac3Decoder {
        Ac3Decoder {
            tx_128: Mdct::new(128, true, 1.0),
            tx_256: Mdct::new(256, true, 1.0),
            window: kbd_window(5.0, 256),
            noise: Noise::new(),
            s: Box::new(State::new(true)),
            sample_rate: 0,
            layout: 0,
            mix: None,
        }
    }

    /// After a seek.
    pub fn flush(&mut self) {
        *self.s = State::new(false);
        self.noise = Noise::new();
    }

    /// Of the samples last given; 0 before the first.
    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    pub fn channels(&self) -> u16 {
        self.layout.count_ones() as u16
    }

    /// `AV_CH_*` bits, in the order of the samples.
    pub fn channel_mask(&self) -> u64 {
        self.layout
    }

    /// How the stream wants its channels mixed into two, when it says (`AVDownmixInfo`).
    pub fn mix(&self) -> Option<MixLevels> {
        self.mix
    }

    /// The samples (interleaved) of a packet: one frame with its dependent ones, or more. A
    /// broken frame repeats the block before it or gives nothing, as in FFmpeg. Frames in
    /// another format than the packet's first are left out.
    pub fn decode(&mut self, mut data: &[u8]) -> Result<Vec<f32>> {
        let mut out = Vec::new();
        let mut format = None;
        while !data.is_empty() {
            match self.frame(data) {
                Ok((used, samples)) => {
                    if samples > 0 {
                        let now = (self.sample_rate, self.layout);
                        if *format.get_or_insert(now) != now {
                            log::debug!("AC-3: the format changes inside a packet");
                            break;
                        }
                        let n = self.channels() as usize;
                        let first = out.len();
                        out.resize(first + samples * n, 0.0);
                        for c in 0..n {
                            let from = &self.s.out[self.source(c)];
                            // Without the sign of zeros, see audio/aac/dec/tx.rs.
                            out[first + c..].iter_mut().step_by(n).zip(&from[..samples]).for_each(|(o, v)| *o = v + 0.0);
                        }
                    }
                    data = data.get(used.max(1)..).unwrap_or_default();
                }
                Err(e) if out.is_empty() => return Err(e),
                Err(e) => {
                    log::debug!("AC-3: {e:#}");
                    break;
                }
            }
        }
        Ok(out)
    }

    /// Which of the decoded channels an output channel is (`extended_channel_map`).
    fn source(&self, channel: usize) -> usize {
        let s = &self.s;
        if s.frame_type != DEPENDENT {
            return channel;
        }
        let lfe = s.lfe_on as usize;
        let order = &ORDER[s.out_mode.0][lfe];
        let size = CHANNELS[s.out_mode.0] + lfe;
        let mut map: [usize; MAX_OUT] = std::array::from_fn(|i| i);
        let mut used = 0;
        let channels = places(s.header.channel_map).flat_map(|p| (0..64).map(|i| 1u64 << i).filter(move |b| p.1 & b != 0));
        for bit in channels.take(size) {
            map[(self.layout & (bit - 1)).count_ones() as usize] = MAX_CHANNELS + order[used];
            used += 1;
        }
        map[channel]
    }

    /// `ac3_decode_frame`: how much of `data` was used, and how many samples are in `out`.
    fn frame(&mut self, data: &[u8]) -> Result<(usize, usize)> {
        // ff_ac3_find_syncword
        let sync = |i: usize| matches!(data.get(i..i + 2), Some([0x0B, 0x77] | [0x77, 0x0B]));
        let Some(start) = (0..data.len()).find(|i| sync(*i)) else { bail!("no sync word") };
        if start > 10 {
            return Ok((start, 0));
        }
        let full = data.len();
        let data = &data[start..];
        let size = data.len();
        // Past the packet's end a broken frame reads what longer ones before it left there.
        let mut input = std::mem::take(&mut self.s.input);
        if data[0] == 0x77 {
            for (to, from) in input.as_chunks_mut::<2>().0.iter_mut().zip(data[..size.min(MOST)].as_chunks::<2>().0) {
                *to = [from[1], from[0]];
            }
        } else {
            input[..size.min(MOST)].copy_from_slice(&data[..size.min(MOST)]);
        }
        let done = self.packet(&input, size, full);
        self.s.input = input;
        done
    }

    /// The frame and those depending on it at the start of `input`, `size` bytes long.
    fn packet(&mut self, input: &[u8], size: usize, full: usize) -> Result<(usize, usize)> {
        let (mut at, mut total, mut skip, mut independent) = (0, 0, 0, false);
        let mut broken;
        loop {
            let left = size - at;
            let mut b = Bits::within(input.get(at..).unwrap_or_default(), left);
            broken = match self.header(&mut b) {
                Ok(()) => {
                    total += self.s.frame_size;
                    // An incomplete frame.
                    self.s.frame_size > left
                }
                Err(Refused::Conceal) => true,
                Err(Refused::Drop(why)) => bail!(why),
            };
            let s = &mut self.s;
            if s.frame_type == DEPENDENT && !independent {
                return Ok((s.frame_size.min(full), 0));
            }
            if !broken || (s.channels > 0 && s.out_channels != s.channels) {
                s.out_channels = s.channels;
                s.out_mode = (s.channel_mode, s.lfe_on);
            } else if s.channels == 0 {
                bail!("a broken frame before the first whole one");
            }
            self.blocks(&mut b, &mut broken);
            let s = &mut self.s;
            if left > s.frame_size {
                if left - s.frame_size <= 16 {
                    skip = left - s.frame_size;
                    break;
                }
                let next = input.get(at + s.frame_size..).unwrap_or_default();
                let h = match Header::parse(&mut Bits::within(next, left - s.frame_size)) {
                    Ok(h) => h,
                    Err(_) => bail!("not a frame after this one"),
                };
                // (Dependent frames that don't fit are left out.)
                if h.frame_type == DEPENDENT && h.num_blocks == s.num_blocks && h.sample_rate == s.header.sample_rate {
                    at += s.frame_size;
                    s.prev_out_mode = s.out_mode;
                    independent = true;
                    continue;
                }
            }
            break;
        }
        if !broken {
            self.sample_rate = self.s.header.sample_rate;
        }
        if self.sample_rate == 0 {
            bail!("no sample rate");
        }
        let s = &self.s;
        let layout = |(mode, lfe): (usize, bool)| LAYOUTS[mode] | if lfe { ch::LOW_FREQUENCY } else { 0 };
        self.layout = if s.frame_type == DEPENDENT {
            let all = places(s.header.channel_map).fold(layout(s.prev_out_mode), |m, p| m | p.1);
            if all.count_ones() as usize > MAX_OUT {
                bail!("too many channels");
            }
            all
        } else {
            layout(s.out_mode)
        };
        self.mix = (s.channel_mode > STEREO && s.out_mode.0 > STEREO).then(|| {
            let h = &s.header;
            let ltrt = || (GAINS[h.center_mix_level_ltrt], GAINS[h.surround_mix_level_ltrt]);
            let (encoding, (center, surround)) = match h.preferred_downmix {
                1 => (Encoding::Dolby, ltrt()),
                3 => (Encoding::Dplii, ltrt()),
                _ => (Encoding::None, (GAINS[h.center_mix_level], GAINS[h.surround_mix_level])),
            };
            MixLevels { center, surround, lfe: h.lfe_mix_level.map_or(0.0, |i| LFE_GAINS[i]), encoding }
        });
        let used = if total == 0 { s.frame_size } else { total } + skip;
        Ok((used.min(full), s.num_blocks * BLOCK))
    }

    /// The blocks of a frame: decoded, or the one before again.
    fn blocks(&mut self, b: &mut Bits, broken: &mut bool) {
        let offset = if self.s.frame_type == DEPENDENT { MAX_CHANNELS } else { 0 };
        for blk in 0..self.s.num_blocks {
            if !*broken && let Err(e) = self.block(b, blk, offset) {
                log::debug!("AC-3: {e:#}");
                *broken = true;
            }
            let State { out_channels, out, last, .. } = &mut *self.s;
            for c in 0..*out_channels {
                let block = &mut out[c + offset][blk * BLOCK..][..BLOCK];
                if *broken {
                    block.copy_from_slice(&last[c + offset]);
                } else {
                    last[c + offset].copy_from_slice(block);
                }
            }
        }
    }

    /// `parse_frame_header`
    fn header(&mut self, b: &mut Bits) -> Result<(), Refused> {
        let mut h = Header::parse(b)?;
        let s = &mut *self.s;
        s.alloc.sr_code = h.sr_code;
        s.alloc.sr_shift = h.sr_shift;
        s.channel_mode = h.channel_mode;
        s.lfe_on = h.lfe_on;
        s.fbw = CHANNELS[h.channel_mode];
        s.channels = s.fbw + h.lfe_on as usize;
        s.lfe_ch = s.fbw + 1;
        s.frame_size = h.frame_size;
        s.num_blocks = h.num_blocks;
        s.frame_type = h.frame_type;
        let ac3 = h.bitstream_id <= 10;
        if ac3 {
            // (Not used: no downmix is preferred.)
            (h.center_mix_level_ltrt, h.surround_mix_level_ltrt) = (4, 4);
        }
        s.header = h;
        if s.lfe_on {
            let l = s.lfe_ch;
            (s.start_freq[l], s.end_freq[l], s.num_exp_groups[l], s.in_cpl[l]) = (0, 7, 2, false);
        }
        s.eac3 = !ac3;
        if !ac3 {
            return self.eac3_header(b);
        }
        s.snr_offset_strategy = 2;
        s.block_switch_syntax = true;
        s.dither_flag_syntax = true;
        s.bit_allocation_syntax = true;
        s.fast_gain_syntax = false;
        s.first_cpl_leak = false;
        s.dba_syntax = true;
        s.skip_syntax = true;
        s.uses_aht = [false; MAX_CHANNELS];
        Ok(())
    }

    /// `ff_eac3_parse_header`
    fn eac3_header(&mut self, b: &mut Bits) -> Result<(), Refused> {
        let s = &mut *self.s;
        if s.alloc.sr_code == 3 {
            return Err(Refused::Drop("E-AC-3 with a reduced sample rate"));
        }
        let (ac3_strategy, parse_aht) = if s.num_blocks == 6 { (b.get1() == 1, b.get1() == 1) } else { (true, false) };
        s.snr_offset_strategy = b.get(2);
        let parse_transient = b.get1() == 1;
        s.block_switch_syntax = b.get1() == 1;
        if !s.block_switch_syntax {
            s.block_switch = [false; MAX_CHANNELS];
        }
        s.dither_flag_syntax = b.get1() == 1;
        if !s.dither_flag_syntax {
            s.dither[1..=s.fbw].fill(true);
        }
        s.dither[CPL] = false;
        s.dither[s.lfe_ch] = false;
        s.bit_allocation_syntax = b.get1() == 1;
        if !s.bit_allocation_syntax {
            s.alloc.slow_decay = SLOW_DECAY[2];
            s.alloc.fast_decay = FAST_DECAY[1];
            s.alloc.slow_gain = SLOW_GAIN[1];
            s.alloc.db_per_bit = DB_PER_BIT[2];
            s.alloc.floor = FLOOR[7];
        }
        s.fast_gain_syntax = b.get1() == 1;
        s.dba_syntax = b.get1() == 1;
        s.skip_syntax = b.get1() == 1;
        let parse_spx_atten = b.get1() == 1;

        // coupling
        let mut cpl_blocks = 0;
        if s.channel_mode > 1 {
            for blk in 0..s.num_blocks {
                s.cpl_strategy_exists[blk] = blk == 0 || b.get1() == 1;
                s.cpl_in_use[blk] = if s.cpl_strategy_exists[blk] { b.get1() == 1 } else { s.cpl_in_use[blk - 1] };
                cpl_blocks += s.cpl_in_use[blk] as usize;
            }
        } else {
            s.cpl_in_use = [false; 6];
        }

        // exponent strategies
        if ac3_strategy {
            for blk in 0..s.num_blocks {
                for c in !s.cpl_in_use[blk] as usize..=s.fbw {
                    s.exp_strategy[blk][c] = b.get(2) as u8;
                }
            }
        } else {
            for c in !(s.channel_mode > 1 && cpl_blocks > 0) as usize..=s.fbw {
                let strategy = FRAME_EXP_STRATEGY[b.get(5) as usize];
                for blk in 0..6 {
                    s.exp_strategy[blk][c] = strategy[blk];
                }
            }
        }
        if s.lfe_on {
            for blk in 0..s.num_blocks {
                s.exp_strategy[blk][s.lfe_ch] = b.get1() as u8;
            }
        }
        if s.frame_type == INDEPENDENT && (s.num_blocks == 6 || b.get1() == 1) {
            b.skip(5 * s.fbw as u32);
        }

        // adaptive hybrid transform
        if parse_aht {
            s.uses_aht[CPL] = false;
            for c in (cpl_blocks != 6) as usize..=s.channels {
                let usable = (1..6).all(|blk| s.exp_strategy[blk][c] == REUSE && (c != 0 || !s.cpl_strategy_exists[blk]));
                s.uses_aht[c] = usable && b.get1() == 1;
            }
        } else {
            s.uses_aht = [false; MAX_CHANNELS];
        }

        if s.snr_offset_strategy == 0 {
            let coarse = (b.get(6) as i32 - 15) << 4;
            let offset = (coarse + b.get(4) as i32) << 2;
            s.snr_offset[..=s.channels].fill(offset);
        }
        if parse_transient {
            for _ in 0..s.fbw {
                if b.get1() == 1 {
                    b.skip(10 + 8);
                }
            }
        }
        for c in 1..=s.fbw {
            s.spx_atten_code[c] = if parse_spx_atten && b.get1() == 1 { b.get(5) as i8 } else { -1 };
        }
        if s.num_blocks > 1 && b.get1() == 1 {
            // block start information
            b.skip((s.num_blocks as u32 - 1) * (4 + (s.frame_size as u32 - 2).max(1).ilog2()));
        }
        s.first_spx_coords[1..=s.fbw].fill(true);
        s.first_cpl_coords[1..=s.fbw].fill(true);
        s.first_cpl_leak = true;
        Ok(())
    }

    /// `decode_audio_block`
    fn block(&mut self, b: &mut Bits, blk: usize, offset: usize) -> Result<()> {
        let s = &mut *self.s;
        let (fbw, channels, eac3) = (s.fbw, s.channels, s.eac3);
        // How much of the bit allocation is done again.
        let mut stages = [0u8; MAX_CHANNELS];
        let again = |stage: &mut u8, n: u8| *stage = (*stage).max(n);

        let mut different = false;
        if s.block_switch_syntax {
            for c in 1..=fbw {
                s.block_switch[c] = b.get1() == 1;
                different |= c > 1 && s.block_switch[c] != s.block_switch[1];
            }
        }
        if s.dither_flag_syntax {
            for c in 1..=fbw {
                s.dither[c] = b.get1() == 1;
            }
        }
        for i in (0..=(s.channel_mode == DUAL_MONO) as usize).rev() {
            if b.get1() == 1 {
                // dynamic_range_tab
                let code = b.get(8) as i32;
                let v = (code >> 5) - ((code >> 7) << 3) - 5;
                s.dynamic_range[i] = 2f32.powi(v) * ((code & 0x1F) | 0x20) as f32;
            } else if blk == 0 {
                s.dynamic_range[i] = 1.0;
            }
        }

        // spectral extension
        if eac3 && (blk == 0 || b.get1() == 1) {
            s.spx_in_use = b.get1() == 1;
            if s.spx_in_use {
                s.spx_strategy(b, blk)?;
            }
        }
        if !eac3 || !s.spx_in_use {
            s.spx_in_use = false;
            s.uses_spx[1..=fbw].fill(false);
            s.first_spx_coords[1..=fbw].fill(true);
        }
        if s.spx_in_use {
            s.spx_coordinates(b);
        }

        // coupling
        if if eac3 { s.cpl_strategy_exists[blk] } else { b.get1() == 1 } {
            stages = [3; MAX_CHANNELS];
            s.coupling_strategy(b, blk)?;
        } else if !eac3 {
            if blk == 0 {
                bail!("no coupling strategy in the first block");
            }
            s.cpl_in_use[blk] = s.cpl_in_use[blk - 1];
        }
        let cpl_in_use = s.cpl_in_use[blk];
        if cpl_in_use {
            s.coupling_coordinates(b, blk)?;
        }
        // The coupling channel comes first.
        let first = !cpl_in_use as usize;

        if s.channel_mode == STEREO {
            if (eac3 && blk == 0) || b.get1() == 1 {
                s.num_rematrixing_bands = 4;
                if cpl_in_use && s.start_freq[CPL] <= 61 {
                    s.num_rematrixing_bands -= 1 + (s.start_freq[CPL] == 37) as usize;
                } else if s.spx_in_use && s.spx_src_start <= 61 {
                    s.num_rematrixing_bands -= 1;
                }
                for i in 0..s.num_rematrixing_bands {
                    s.rematrixing_flags[i] = b.get1() == 1;
                }
            } else if blk == 0 {
                s.num_rematrixing_bands = 0;
            }
        }

        // exponents
        for c in first..=channels {
            if !eac3 {
                s.exp_strategy[blk][c] = b.get(2 - (c == s.lfe_ch) as u32) as u8;
            }
            if s.exp_strategy[blk][c] != REUSE {
                stages[c] = 3;
            }
        }
        for c in 1..=fbw {
            s.start_freq[c] = 0;
            let strategy = s.exp_strategy[blk][c];
            if strategy == REUSE {
                continue;
            }
            let before = s.end_freq[c];
            s.end_freq[c] = if s.in_cpl[c] {
                s.start_freq[CPL]
            } else if s.uses_spx[c] {
                s.spx_src_start
            } else {
                let code = b.get(6) as usize;
                if code > 60 {
                    bail!("bandwidth code {code}");
                }
                code * 3 + 73
            };
            let group = 3 << (strategy - 1);
            s.num_exp_groups[c] = (s.end_freq[c] + group).saturating_sub(4) / group;
            if blk > 0 && s.end_freq[c] != before {
                stages = [3; MAX_CHANNELS];
            }
        }
        if cpl_in_use && s.exp_strategy[blk][CPL] != REUSE {
            s.num_exp_groups[CPL] = (s.end_freq[CPL] - s.start_freq[CPL]) / (3 << (s.exp_strategy[blk][CPL] - 1));
        }
        for c in first..=channels {
            if s.exp_strategy[blk][c] != REUSE {
                let absolute = (b.get(4) << (c == CPL) as u32) as i32;
                s.dexps[c][0] = absolute as i8;
                let from = s.start_freq[c] + (c != CPL) as usize;
                exponents(b, s.exp_strategy[blk][c], s.num_exp_groups[c], absolute, &mut s.dexps[c][from..])?;
                if c != CPL && c != s.lfe_ch {
                    b.skip(2); // gainrng
                }
            }
        }

        // bit allocation
        if s.bit_allocation_syntax {
            if b.get1() == 1 {
                s.alloc.slow_decay = SLOW_DECAY[b.get(2) as usize] >> s.alloc.sr_shift;
                s.alloc.fast_decay = FAST_DECAY[b.get(2) as usize] >> s.alloc.sr_shift;
                s.alloc.slow_gain = SLOW_GAIN[b.get(2) as usize];
                s.alloc.db_per_bit = DB_PER_BIT[b.get(2) as usize];
                s.alloc.floor = FLOOR[b.get(3) as usize];
                stages[first..=channels].iter_mut().for_each(|x| again(x, 2));
            } else if blk == 0 {
                bail!("no bit allocation in the first block");
            }
        }
        if !eac3 || blk == 0 {
            if s.snr_offset_strategy != 0 && b.get1() == 1 {
                let coarse = (b.get(6) as i32 - 15) << 4;
                let mut snr = 0;
                for c in first..=channels {
                    if c == first || s.snr_offset_strategy == 2 {
                        snr = (coarse + b.get(4) as i32) << 2;
                    }
                    if blk > 0 && s.snr_offset[c] != snr {
                        again(&mut stages[c], 1);
                    }
                    s.snr_offset[c] = snr;
                    if !eac3 {
                        let before = s.fast_gain[c];
                        s.fast_gain[c] = FAST_GAIN[b.get(3) as usize];
                        if blk > 0 && before != s.fast_gain[c] {
                            again(&mut stages[c], 2);
                        }
                    }
                }
            } else if !eac3 && blk == 0 {
                bail!("no SNR offsets in the first block");
            }
        }
        if s.fast_gain_syntax && b.get1() == 1 {
            for c in first..=channels {
                let before = s.fast_gain[c];
                s.fast_gain[c] = FAST_GAIN[b.get(3) as usize];
                if blk > 0 && before != s.fast_gain[c] {
                    again(&mut stages[c], 2);
                }
            }
        } else if eac3 && blk == 0 {
            s.fast_gain[first..=channels].fill(FAST_GAIN[4]);
        }
        if s.frame_type == INDEPENDENT && b.get1() == 1 {
            b.skip(10); // converter SNR offset
        }
        if cpl_in_use {
            if s.first_cpl_leak || b.get1() == 1 {
                let (fast, slow) = (b.get(3) as i32, b.get(3) as i32);
                if blk > 0 && (fast, slow) != (s.alloc.cpl_fast_leak, s.alloc.cpl_slow_leak) {
                    again(&mut stages[CPL], 2);
                }
                (s.alloc.cpl_fast_leak, s.alloc.cpl_slow_leak) = (fast, slow);
            } else if !eac3 && blk == 0 {
                bail!("no coupling leak in the first block");
            }
            s.first_cpl_leak = false;
        }
        if s.dba_syntax && b.get1() == 1 {
            for c in first..=fbw {
                s.dba_mode[c] = b.get(2) as u8;
                if s.dba_mode[c] == DBA_RESERVED {
                    bail!("reserved delta bit allocation");
                }
                again(&mut stages[c], 2);
            }
            for c in first..=fbw {
                if s.dba_mode[c] == DBA_NEW {
                    let n = b.get(3) + 1;
                    s.dba[c] = (0..n).map(|_| (b.get(5) as usize, b.get(4) as usize, b.get(3) as i32)).collect();
                }
            }
        } else if blk == 0 {
            s.dba_mode[..=channels].fill(DBA_NONE);
        }
        for c in first..=channels {
            let (from, to) = (s.start_freq[c], s.end_freq[c]);
            if stages[c] > 2 {
                psd(&s.dexps[c], from, to, &mut s.psd[c], &mut s.band_psd[c]);
            }
            if stages[c] > 1 {
                let dba: &[_] = if s.dba_mode[c] <= DBA_NEW { &s.dba[c] } else { &[] };
                mask(&s.alloc, &s.band_psd[c], from, to, s.fast_gain[c], c == s.lfe_ch, dba, &mut s.mask[c])?;
            }
            if stages[c] > 0 {
                let table = if s.uses_aht[c] { &HEBAP } else { &BAP };
                bap(&s.mask[c], &s.psd[c], from, to, s.snr_offset[c], s.alloc.floor, table, &mut s.bap[c]);
            }
        }
        if s.skip_syntax && b.get1() == 1 {
            let n = b.get(9);
            b.skip(8 * n);
        }

        // coefficients
        s.coefficients(b, blk, &mut self.noise);
        if s.channel_mode == STEREO {
            let end = s.end_freq[1].min(s.end_freq[2]);
            let (left, right) = s.coeffs.split_at_mut(2);
            for i in (0..s.num_rematrixing_bands).filter(|i| s.rematrixing_flags[*i]) {
                for k in REMATRIX_BANDS[i]..end.min(REMATRIX_BANDS[i + 1]) {
                    let (l, r) = (left[1][k], right[0][k]);
                    (left[1][k], right[0][k]) = (l + r, l - r);
                }
            }
        }
        for c in 1..=channels {
            let gain = s.dynamic_range[if s.channel_mode == DUAL_MONO && c <= 2 { 2 - c } else { 0 }] * (1.0 / 4194304.0);
            for (d, v) in s.scaled[c].iter_mut().zip(&s.coeffs[c]) {
                *d = v * gain;
            }
        }
        if s.spx_in_use {
            s.extend_spectrum(&mut self.noise);
        }
        if different && s.downmixed {
            s.downmixed = false;
            s.upmix_delay();
        }

        // Back to samples, into the output's order.
        let order = &ORDER[s.out_mode.0][s.lfe_on as usize];
        for (o, &from) in order.iter().enumerate().take(s.out_channels) {
            let c = from + 1;
            let mut tmp = [0f32; BLOCK];
            let delay = &mut s.delay[from + offset];
            let out = &mut s.out[o + offset][blk * BLOCK..][..BLOCK];
            if s.block_switch[c] {
                let half = |k: usize| -> [f32; 128] { std::array::from_fn(|i| s.scaled[c][2 * i + k]) };
                self.tx_128.inverse(&mut tmp, &half(0));
                vector_fmul_window(out, delay, &tmp, &self.window, 128);
                self.tx_128.inverse(delay, &half(1));
            } else {
                self.tx_256.inverse(&mut tmp, &s.scaled[c]);
                vector_fmul_window(out, delay, &tmp, &self.window, 128);
                delay[..128].copy_from_slice(&tmp[128..]);
            }
        }
        Ok(())
    }
}

impl State {
    /// `spx_strategy`
    fn spx_strategy(&mut self, b: &mut Bits, blk: usize) -> Result<()> {
        if self.channel_mode == MONO {
            self.uses_spx[1] = true;
        } else {
            for c in 1..=self.fbw {
                self.uses_spx[c] = b.get1() == 1;
            }
        }
        let dst_start = b.get(2) as usize * 12 + 25;
        let mut start = b.get(3) as usize + 2;
        if start > 7 {
            start += start - 7;
        }
        let mut end = b.get(3) as usize + 5;
        if end > 7 {
            end += end - 7;
        }
        let src_start = start * 12 + 25;
        if start >= end || dst_start >= src_start {
            bail!("spectral extension from {start} to {end}, copied from {dst_start}");
        }
        self.spx_dst_start = dst_start;
        self.spx_src_start = src_start;
        self.spx_dst_end = end * 12 + 25;
        self.num_spx_bands = band_structure(b, blk, self.eac3, start, end, &DEFAULT_SPX_BANDS, &mut self.spx_band_sizes, &mut self.spx_band_struct);
        Ok(())
    }

    /// `spx_coordinates`
    fn spx_coordinates(&mut self, b: &mut Bits) {
        for c in 1..=self.fbw {
            if !self.uses_spx[c] {
                self.first_spx_coords[c] = true;
                continue;
            }
            if !self.first_spx_coords[c] && b.get1() == 0 {
                continue;
            }
            self.first_spx_coords[c] = false;
            let blend = b.get(5) as f32 * (1.0 / 32.0);
            let master = b.get(2) * 3;
            let mut bin = self.spx_src_start;
            for i in 0..self.num_spx_bands {
                let size = self.spx_band_sizes[i] as usize;
                let ratio = ((bin + (size >> 1)) as f32 / self.spx_dst_end as f32 - blend).clamp(0.0, 1.0);
                let (noise, signal) = ((3.0 * ratio).sqrt(), (1.0 - ratio).sqrt());
                bin += size;
                let exponent = b.get(4);
                let mantissa = b.get(2) as i32;
                let mantissa = if exponent == 15 { mantissa << 1 } else { mantissa + 4 } << (25 - exponent - master);
                let coordinate = mantissa as f32 * (1.0 / (1 << 23) as f32);
                self.spx_noise[c][i] = noise * coordinate;
                self.spx_signal[c][i] = signal * coordinate;
            }
        }
    }

    /// `coupling_strategy`
    fn coupling_strategy(&mut self, b: &mut Bits, blk: usize) -> Result<()> {
        if !self.eac3 {
            self.cpl_in_use[blk] = b.get1() == 1;
        }
        if !self.cpl_in_use[blk] {
            self.in_cpl[1..=self.fbw].fill(false);
            self.first_cpl_coords[1..=self.fbw].fill(true);
            self.first_cpl_leak = self.eac3;
            self.phase_flags_in_use = false;
            return Ok(());
        }
        if self.channel_mode < STEREO {
            bail!("coupling with one channel");
        }
        if self.eac3 && b.get1() == 1 {
            bail!("enhanced coupling");
        }
        if self.eac3 && self.channel_mode == STEREO {
            self.in_cpl[1] = true;
            self.in_cpl[2] = true;
        } else {
            for c in 1..=self.fbw {
                self.in_cpl[c] = b.get1() == 1;
            }
        }
        if self.channel_mode == STEREO {
            self.phase_flags_in_use = b.get1() == 1;
        }
        let start = b.get(4) as usize;
        let end = if self.spx_in_use { (self.spx_src_start - 37) / 12 } else { b.get(4) as usize + 3 };
        if start >= end {
            bail!("coupling from {start} to {end}");
        }
        self.start_freq[CPL] = start * 12 + 37;
        self.end_freq[CPL] = end * 12 + 37;
        self.num_cpl_bands = band_structure(b, blk, self.eac3, start, end, &DEFAULT_CPL_BANDS, &mut self.cpl_band_sizes, &mut self.cpl_band_struct);
        Ok(())
    }

    /// `coupling_coordinates`
    fn coupling_coordinates(&mut self, b: &mut Bits, blk: usize) -> Result<()> {
        let mut exist = false;
        for c in 1..=self.fbw {
            if !self.in_cpl[c] {
                self.first_cpl_coords[c] = true;
            } else if (self.eac3 && self.first_cpl_coords[c]) || b.get1() == 1 {
                self.first_cpl_coords[c] = false;
                exist = true;
                let master = 3 * b.get(2);
                for coordinate in &mut self.cpl_coords[c][..self.num_cpl_bands] {
                    let exponent = b.get(4);
                    let mantissa = b.get(4) as i32;
                    let v = if exponent == 15 { mantissa << 22 } else { (mantissa + 16) << 21 };
                    *coordinate = v >> (exponent + master);
                }
            } else if blk == 0 {
                bail!("no coupling coordinates in the first block");
            }
        }
        if self.channel_mode == STEREO && exist {
            for i in 0..self.num_cpl_bands {
                self.phase_flags[i] = self.phase_flags_in_use && b.get1() == 1;
            }
        }
        Ok(())
    }

    /// `decode_transform_coeffs`
    fn coefficients(&mut self, b: &mut Bits, blk: usize, noise: &mut Noise) {
        let mut groups = Groups::default();
        let mut got_coupling = false;
        for c in 1..=self.channels {
            self.channel_coefficients(b, blk, c, &mut groups, noise);
            let end = if self.in_cpl[c] {
                if !got_coupling {
                    self.channel_coefficients(b, blk, CPL, &mut groups, noise);
                    self.uncouple();
                    got_coupling = true;
                }
                self.end_freq[CPL]
            } else {
                self.end_freq[c]
            };
            self.coeffs[c][end..].fill(0.0);
        }
        // remove_dithering
        for c in (1..=self.fbw).filter(|c| !self.dither[*c] && self.in_cpl[*c]) {
            for k in self.start_freq[CPL]..self.end_freq[CPL] {
                if self.bap[CPL][k] == 0 {
                    self.coeffs[c][k] = 0.0;
                }
            }
        }
    }

    /// `decode_transform_coeffs_ch`
    fn channel_coefficients(&mut self, b: &mut Bits, blk: usize, c: usize, groups: &mut Groups, noise: &mut Noise) {
        if self.uses_aht[c] {
            if blk == 0 {
                self.hybrid_mantissas(b, c, noise);
            }
            for k in self.start_freq[c]..self.end_freq[c] {
                self.coeffs[c][k] = self.pre_mantissa[c][k][blk] as f32 * scale(self.dexps[c][k]);
            }
            return;
        }
        let dither = c == CPL || self.dither[c];
        for k in self.start_freq[c]..self.end_freq[c] {
            let mantissa = match self.bap[c][k] {
                0 if dither => ((((noise.get() >> 8) * 181) >> 8) as i32) - 5931008,
                0 => 0,
                1 => match &mut groups.b1 {
                    (next, n @ 1..) => {
                        *n -= 1;
                        next[*n]
                    }
                    (next, n) => {
                        let v = b.get(5) as i32;
                        *next = [dequant(v % 9 % 3, 3), dequant(v % 9 / 3, 3)];
                        *n = 2;
                        dequant(v / 9, 3)
                    }
                },
                2 => match &mut groups.b2 {
                    (next, n @ 1..) => {
                        *n -= 1;
                        next[*n]
                    }
                    (next, n) => {
                        let v = b.get(7) as i32;
                        *next = [dequant(v % 25 % 5, 5), dequant(v % 25 / 5, 5)];
                        *n = 2;
                        dequant(v / 25, 5)
                    }
                },
                // The tables have a zero past the last level.
                3 => Some(b.get(3) as i32).filter(|v| *v < 7).map_or(0, |v| dequant(v, 7)),
                4 => match groups.b4.take() {
                    Some(v) => v,
                    None => {
                        let v = b.get(7) as i32;
                        groups.b4 = Some(dequant(v % 11, 11));
                        dequant(v / 11, 11)
                    }
                },
                5 => Some(b.get(4) as i32).filter(|v| *v < 15).map_or(0, |v| dequant(v, 15)),
                n => {
                    let bits = MANTISSA_BITS[(n as usize).min(15)];
                    signed(b, bits) << (24 - bits)
                }
            };
            self.coeffs[c][k] = mantissa as f32 * scale(self.dexps[c][k]);
        }
    }

    /// `calc_transform_coeffs_cpl`
    fn uncouple(&mut self) {
        let mut bin = self.start_freq[CPL];
        let (coupling, coeffs) = self.coeffs.split_at_mut(1);
        for band in 0..self.num_cpl_bands {
            let end = bin + self.cpl_band_sizes[band] as usize;
            for c in (1..=self.fbw).filter(|c| self.in_cpl[*c]) {
                let coordinate = self.cpl_coords[c][band] as f32 * (1.0 / (1 << 23) as f32);
                let negate = c == 2 && self.phase_flags[band];
                for (d, v) in coeffs[c - 1][bin..end].iter_mut().zip(&coupling[0][bin..end]) {
                    let v = v * coordinate;
                    *d = if negate { -v } else { v };
                }
            }
            bin = end;
        }
    }

    /// `ff_eac3_decode_transform_coeffs_aht_ch`
    fn hybrid_mantissas(&mut self, b: &mut Bits, c: usize, noise: &mut Noise) {
        let bins = self.start_freq[c]..self.end_freq[c];
        let mode = b.get(2);
        let end_bap = if mode < 2 { 12 } else { 17 };
        let bap = &self.bap[c];
        let gained = bap[bins.clone()].iter().filter(|h| (8..end_bap).contains(*h)).count();
        let mut gains = Vec::new();
        match mode {
            1 | 2 => gains.extend((0..gained).map(|_| b.get1() << (mode - 1))),
            3 => {
                for _ in 0..gained.div_ceil(3) {
                    let v = b.get(5).min(26);
                    gains.extend([v / 9, v % 9 / 3, v % 9 % 3]);
                }
            }
            _ => {}
        }
        let mut gains = gains.into_iter();
        for k in bins {
            let hebap = bap[k] as usize;
            let bits = BITS_VS_HEBAP[hebap] as u32;
            let pre = &mut self.pre_mantissa[c][k];
            if hebap == 0 {
                pre.fill_with(|| (noise.get() & 0x7FFFFF) as i32 - 0x400000);
            } else if hebap < 8 {
                let v = b.get(bits) as usize;
                let vector = match hebap {
                    1 => &VQ_HEBAP1[v],
                    2 => &VQ_HEBAP2[v],
                    3 => &VQ_HEBAP3[v],
                    4 => &VQ_HEBAP4[v],
                    5 => &VQ_HEBAP5[v],
                    6 => &VQ_HEBAP6[v],
                    _ => &VQ_HEBAP7[v],
                };
                *pre = vector.map(|v| v as i32 * 256);
            } else {
                let gain = if mode != 0 && hebap < end_bap as usize { gains.next().unwrap_or(0) } else { 0 };
                let small = bits - gain;
                for out in pre.iter_mut() {
                    let v = signed(b, small);
                    *out = if gain > 0 && v == -(1 << (small - 1)) {
                        let large = bits - (2 - gain);
                        let v = signed(b, large) << (23 - (large - 1));
                        let (i, g) = (hebap - 8, gain as usize - 1);
                        let add = if v >= 0 { 1 << (23 - gain) } else { GAQ_REMAP_2_4_B[i][g] as i32 * 256 };
                        v.wrapping_add(((GAQ_REMAP_2_4_A[i][g] as i64 * v as i64) >> 15) as i32).wrapping_add(add)
                    } else {
                        let v = v * (1 << (24 - bits));
                        if gain == 0 { v.wrapping_add(((GAQ_REMAP_1[hebap - 8] as i64 * v as i64) >> 15) as i32) } else { v }
                    };
                }
            }
            idct6(pre);
        }
    }

    /// `ff_eac3_apply_spectral_extension`
    fn extend_spectrum(&mut self, noise: &mut Noise) {
        let (start, src) = (self.spx_dst_start, self.spx_src_start);
        let sizes: Vec<usize> = self.spx_band_sizes[..self.num_spx_bands].iter().map(|s| *s as usize).collect();
        // What is copied, piece by piece, and the bands that start with the copy's start.
        let mut wraps = [false; SPX_MAX_BANDS];
        wraps[0] = true;
        let mut pieces = Vec::new();
        let mut bin = start;
        for (band, &size) in sizes.iter().enumerate() {
            if bin + size > src {
                pieces.push(bin - start);
                bin = start;
                wraps[band] = true;
            }
            let mut i = 0;
            while i < size {
                if bin == src {
                    pieces.push(bin - start);
                    bin = start;
                }
                let n = (size - i).min(src - bin);
                bin += n;
                i += n;
            }
        }
        pieces.push(bin - start);
        for c in (1..=self.fbw).filter(|c| self.uses_spx[*c]) {
            let coeffs = &mut self.scaled[c];
            let mut bin = src;
            for &n in &pieces {
                coeffs.copy_within(start..start + n, bin);
                bin += n;
            }
            let mut rms = [0f32; SPX_MAX_BANDS];
            let mut bin = src;
            for (r, &size) in rms.iter_mut().zip(&sizes) {
                let mut sum = 0f32;
                for v in &coeffs[bin..bin + size] {
                    sum += v * v;
                }
                *r = (sum / size as f32).sqrt();
                bin += size;
            }
            if let Some(a) = SPX_ATTENUATION.get(self.spx_atten_code[c] as usize) {
                let mut bin = src - 2;
                for (wrapped, size) in wraps.iter().zip(&sizes) {
                    if *wrapped {
                        for (v, a) in coeffs[bin..].iter_mut().zip([a[0], a[1], a[2], a[1], a[0]]) {
                            *v *= a;
                        }
                    }
                    bin += size;
                }
            }
            let mut bin = src;
            for (i, &size) in sizes.iter().enumerate() {
                let n = self.spx_noise[c][i] * rms[i] * (1.0 / i32::MIN as f32);
                let signal = self.spx_signal[c][i];
                for v in &mut coeffs[bin..bin + size] {
                    let hiss = n * noise.get() as i32 as f32;
                    *v = *v * signal + hiss;
                }
                bin += size;
            }
        }
    }

    /// `ac3_upmix_delay`
    fn upmix_delay(&mut self) {
        let d = &mut self.delay;
        let zero = [0.0; BLOCK];
        match self.channel_mode {
            DUAL_MONO | STEREO => d[1] = d[0],
            4 => d[2] = zero,
            6 => (d[2], d[3]) = (zero, zero),
            m @ (3 | 5 | 7) => {
                for c in 3..CHANNELS[m] {
                    d[c] = zero;
                }
                d[2] = d[1];
                d[1] = zero;
            }
            _ => {}
        }
    }
}

/// `decode_band_structure` (without enhanced coupling): the number of bands.
#[allow(clippy::too_many_arguments)]
fn band_structure(b: &mut Bits, blk: usize, eac3: bool, start: usize, end: usize, default: &[u8], sizes: &mut [u8; 22], structure: &mut [u8]) -> usize {
    if blk == 0 {
        structure.copy_from_slice(default);
    }
    let joined = &mut structure[start + 1..end];
    if !eac3 || b.get1() == 1 {
        joined.iter_mut().for_each(|j| *j = b.get1() as u8);
    }
    let mut bands = 1;
    sizes[0] = 12;
    for j in joined {
        if *j == 1 {
            sizes[bands - 1] += 12;
        } else {
            sizes[bands] = 12;
            bands += 1;
        }
    }
    bands
}

/// `decode_exponents`
fn exponents(b: &mut Bits, strategy: u8, groups: usize, absolute: i32, out: &mut [i8]) -> Result<()> {
    let each = if strategy == 3 { 4 } else { strategy as usize };
    let mut deltas = Vec::with_capacity(groups * 3);
    for _ in 0..groups {
        let v = b.get(7) as i32;
        if v >= 125 {
            bail!("exponent group {v}");
        }
        deltas.extend([v / 25, v % 25 / 5, v % 25 % 5]);
    }
    let mut e = absolute;
    for (d, out) in deltas.into_iter().zip(out.chunks_mut(each)) {
        e += d - 2;
        if !(0..=24).contains(&e) {
            bail!("exponent {e}");
        }
        out.fill(e as i8);
    }
    Ok(())
}

/// `ff_ac3_bit_alloc_calc_psd`
fn psd(exps: &[i8; BLOCK], start: usize, end: usize, psd: &mut [i16; BLOCK], band_psd: &mut [i16; CRITICAL_BANDS]) {
    for k in start..end {
        psd[k] = 3072 - ((exps[k] as i16) << 7);
    }
    let mut k = start;
    let mut band = BIN_TO_BAND[start] as usize;
    loop {
        let mut v = psd[k] as i32;
        k += 1;
        let band_end = end.min(CRITICAL_BAND_START[band + 1] as usize);
        while k < band_end {
            let p = psd[k] as i32;
            let max = v.max(p);
            v = max + LOG_ADD[(max - ((v + p + 1) >> 1)).clamp(0, 255) as usize] as i32;
            k += 1;
        }
        band_psd[band] = v as i16;
        band += 1;
        if end <= CRITICAL_BAND_START[band] as usize {
            return;
        }
    }
}

/// `calc_lowcomp1`
fn low_compensation(a: i32, b0: i32, b1: i32, c: i32) -> i32 {
    if b0 + 256 == b1 {
        c
    } else if b0 > b1 {
        (a - 64).max(0)
    } else {
        a
    }
}

/// `ff_ac3_bit_alloc_calc_mask`
#[allow(clippy::too_many_arguments)]
fn mask(p: &Allocation, band_psd: &[i16; CRITICAL_BANDS], start: usize, end: usize, fast_gain: i32, lfe: bool, dba: &[(usize, usize, i32)], mask: &mut [i16; CRITICAL_BANDS]) -> Result<()> {
    if end == 0 {
        bail!("no bandwidth");
    }
    let band = |k: usize| band_psd[k] as i32;
    let mut excite = [0i16; CRITICAL_BANDS];
    let band_start = BIN_TO_BAND[start] as usize;
    let band_end = BIN_TO_BAND[end - 1] as usize + 1;
    let (mut fast, mut slow);
    let mut begin;
    if band_start == 0 {
        let mut low = low_compensation(0, band(0), band(1), 384);
        excite[0] = (band(0) - fast_gain - low) as i16;
        low = low_compensation(low, band(1), band(2), 384);
        excite[1] = (band(1) - fast_gain - low) as i16;
        begin = 7;
        (fast, slow) = (0, 0);
        for k in 2..7 {
            let last = lfe && k == 6;
            if !last {
                low = low_compensation(low, band(k), band(k + 1), 384);
            }
            fast = band(k) - fast_gain;
            slow = band(k) - p.slow_gain;
            excite[k] = (fast - low) as i16;
            if !last && band(k) <= band(k + 1) {
                begin = k + 1;
                break;
            }
        }
        for k in begin..band_end.min(22) {
            if !(lfe && k == 6) {
                low = match k {
                    0..7 => low_compensation(low, band(k), band(k + 1), 384),
                    7..20 => low_compensation(low, band(k), band(k + 1), 320),
                    _ => (low - 128).max(0),
                };
            }
            fast = (fast - p.fast_decay).max(band(k) - fast_gain);
            slow = (slow - p.slow_decay).max(band(k) - p.slow_gain);
            excite[k] = (fast - low).max(slow) as i16;
        }
        begin = 22;
    } else {
        begin = band_start;
        fast = (p.cpl_fast_leak << 8) + 768;
        slow = (p.cpl_slow_leak << 8) + 768;
    }
    for k in begin..band_end {
        fast = (fast - p.fast_decay).max(band(k) - fast_gain);
        slow = (slow - p.slow_decay).max(band(k) - p.slow_gain);
        excite[k] = fast.max(slow) as i16;
    }
    for k in band_start..band_end {
        let below = p.db_per_bit - band(k);
        if below > 0 {
            excite[k] = (excite[k] as i32 + (below >> 2)) as i16;
        }
        mask[k] = (HEARING_THRESHOLD[k >> p.sr_shift][p.sr_code] as i16).max(excite[k]);
    }
    let mut at = band_start;
    for &(offset, len, value) in dba {
        at += offset;
        if at >= CRITICAL_BANDS || len > CRITICAL_BANDS - at {
            bail!("delta bit allocation out of range");
        }
        let delta = (if value >= 4 { value - 3 } else { value - 4 } * 128) as i16;
        for m in &mut mask[at..at + len] {
            *m = m.wrapping_add(delta);
        }
        at += len;
    }
    Ok(())
}

/// `ac3_bit_alloc_calc_bap_c`
#[allow(clippy::too_many_arguments)]
fn bap(mask: &[i16; CRITICAL_BANDS], psd: &[i16; BLOCK], start: usize, end: usize, snr_offset: i32, floor: i32, table: &[u8; 64], bap: &mut [u8; BLOCK]) {
    if snr_offset == -960 {
        bap.fill(0);
        return;
    }
    for k in start..end {
        let m = ((mask[BIN_TO_BAND[k] as usize] as i32 - snr_offset - floor).max(0) & 0x1FE0) + floor;
        bap[k] = table[((psd[k] as i32 - m) >> 5).clamp(0, 63) as usize];
    }
}

/// `idct6`
fn idct6(m: &mut [i32; 6]) {
    let mul = |v: i32, c: i64| ((v as i64 * c) >> 23) as i32;
    let odd1 = m[1].wrapping_sub(m[3]).wrapping_sub(m[5]);
    let even2 = mul(m[2], 10273905);
    let tmp = mul(m[4], 11863283);
    let odd0 = mul(m[1].wrapping_add(m[5]), 3070444);
    let even0 = m[0].wrapping_add(tmp >> 1);
    let even1 = m[0].wrapping_sub(tmp);
    let (even0, even2) = (even0.wrapping_add(even2), even0.wrapping_sub(even2));
    let (odd0, odd2) = (odd0.wrapping_add(m[1]).wrapping_add(m[3]), odd0.wrapping_add(m[5]).wrapping_sub(m[3]));
    *m = [
        even0.wrapping_add(odd0),
        even1.wrapping_add(odd1),
        even2.wrapping_add(odd2),
        even2.wrapping_sub(odd2),
        even1.wrapping_sub(odd1),
        even0.wrapping_sub(odd0),
    ];
}
