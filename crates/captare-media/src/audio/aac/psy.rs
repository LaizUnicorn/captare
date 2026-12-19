//! The AAC encoder's psychoacoustic model: 3GPP TS 26.403-inspired thresholds and perceptual
//! entropy, LAME-derived block switching with FFmpeg n9.1's pair-synced decisions.
//!
//! Follows FFmpeg n9.1 libavcodec/aacpsy.c and libavcodec/psymodel.c / psymodel.h. Only the
//! constant-bitrate path is ported (Captare encodes with `-b:a`; the `-q:a` / ABR branches are
//! left out). Rust port of FFmpeg (LGPL-2.1-or-later), see NOTICE.

use super::{EIGHT_SHORT_SEQUENCE, LONG_START_SEQUENCE, LONG_STOP_SEQUENCE, ONLY_LONG_SEQUENCE};

const PSY_3GPP_THR_SPREAD_HI: f32 = 1.5;
const PSY_3GPP_THR_SPREAD_LOW: f32 = 3.0;
const PSY_3GPP_EN_SPREAD_HI_L1: f32 = 2.0;
const PSY_3GPP_EN_SPREAD_HI_S: f32 = 1.5;
const PSY_3GPP_EN_SPREAD_LOW_L: f32 = 3.0;
const PSY_3GPP_EN_SPREAD_LOW_S: f32 = 2.0;

const PSY_3GPP_RPEMIN: f32 = 0.01;
const PSY_3GPP_RPELEV: f32 = 2.0;

const PSY_3GPP_C1: f32 = 3.0;
const PSY_3GPP_C2: f32 = 1.3219281;
const PSY_3GPP_C3: f32 = 0.55935729;

const PSY_SNR_1DB: f32 = 7.9432821e-1;
const PSY_SNR_25DB: f32 = 3.1622776e-3;

const PSY_3GPP_SAVE_SLOPE_L: f32 = -0.46666667;
const PSY_3GPP_SAVE_SLOPE_S: f32 = -0.36363637;
const PSY_3GPP_SAVE_ADD_L: f32 = -0.84285712;
const PSY_3GPP_SAVE_ADD_S: f32 = -0.75;
const PSY_3GPP_SPEND_SLOPE_L: f32 = 0.66666669;
const PSY_3GPP_SPEND_SLOPE_S: f32 = 0.81818181;
const PSY_3GPP_SPEND_ADD_L: f32 = -0.35;
const PSY_3GPP_SPEND_ADD_S: f32 = -0.26111111;
const PSY_3GPP_CLIP_LO_L: f32 = 0.2;
const PSY_3GPP_CLIP_LO_S: f32 = 0.2;
const PSY_3GPP_CLIP_HI_L: f32 = 0.95;
const PSY_3GPP_CLIP_HI_S: f32 = 0.75;

const PSY_THRFL_CBR: f32 = 6.0;
const PSY_THRFL_CBR_KNEE: f32 = 8000.0;

const PSY_3GPP_DEMAND_SCALE: f32 = 2.5;

const PSY_3GPP_AH_THR_LONG: f32 = 0.5;
const PSY_3GPP_AH_THR_SHORT: f32 = 0.63;

const PSY_PE_FORGET_SLOPE: f32 = 511.0;

const PSY_3GPP_AH_NONE: i32 = 0;
const PSY_3GPP_AH_INACTIVE: i32 = 1;
const PSY_3GPP_AH_ACTIVE: i32 = 2;

#[inline]
fn bits_to_pe(bits: f32) -> f32 {
    bits * 1.18
}
#[inline]
fn pe_to_bits(pe: f32) -> f32 {
    pe / 1.18
}

const PSY_LAME_FIR_LEN: usize = 21;
const AAC_BLOCK_SIZE_LONG: usize = 1024;
const AAC_BLOCK_SIZE_SHORT: usize = 128;
const AAC_NUM_BLOCKS_SHORT: usize = 8;
const PSY_LAME_NUM_SUBBLOCKS: usize = 2;
const NSUB: usize = AAC_NUM_BLOCKS_SHORT * PSY_LAME_NUM_SUBBLOCKS;

const PSY_LAME_PE_GAP: i32 = 12;
const PSY_LAME_PE_QUIET: f32 = 0.4;
const PSY_LAME_PE_RED: f32 = 0.45;
const PSY_LAME_HIST: usize = 32;
const PSY_LAME_NOV_BACK: usize = 30;
const PSY_LAME_HFN_REL: f32 = 4.0;
const PSY_LAME_HFN_ABS: f32 = 2000.0;
const PSY_LAME_HFN_PRE: f32 = 8.0;
const PSY_LAME_GAP_DEPTH: f32 = 6.0;
const PSY_LAME_GAP_BACK: usize = 24;
const PSY_LAME_GAP_LEVEL: f32 = 0.4;
const PSY_LAME_GAP_FLOOR: f32 = 4000.0;
const PSY_LAME_GAP_TOWER: f32 = 4.0;
const PSY_LAME_GRP_RATIO: f32 = 2.5;
const PSY_LAME_GRP_MAX: i32 = 4;

/// LAME ABR preset table: kbps per channel and the short-block attack threshold.
const PSY_ABR_MAP: [(i32, f32); 13] = [
    (8, 7.60),
    (16, 7.60),
    (24, 7.60),
    (32, 7.60),
    (40, 7.60),
    (48, 7.60),
    (56, 7.60),
    (64, 7.40),
    (80, 7.00),
    (96, 6.60),
    (112, 6.20),
    (128, 6.20),
    (160, 6.20),
];

const PSY_FIR_COEFFS: [f32; 10] = [
    (-8.65163e-18 * 2.0) as f32,
    (-0.00851586 * 2.0) as f32,
    (-6.74764e-18 * 2.0) as f32,
    (0.0209036 * 2.0) as f32,
    (-3.36639e-17 * 2.0) as f32,
    (-0.0438162 * 2.0) as f32,
    (-1.54175e-17 * 2.0) as f32,
    (0.0931738 * 2.0) as f32,
    (-5.52212e-17 * 2.0) as f32,
    (-0.313819 * 2.0) as f32,
];

/// Window grouping bits per first-attack position (0 = new group, 1 = group continues).
const WINDOW_GROUPING: [u8; 9] = [0xB6, 0x6C, 0xD8, 0xB2, 0x66, 0xC6, 0x96, 0x36, 0x36];

const M_LOG2_10: f64 = std::f64::consts::LOG2_10;

#[inline]
fn ff_exp10(x: f64) -> f64 {
    (M_LOG2_10 * x).exp2()
}

#[inline]
fn ff_exp10f(x: f32) -> f32 {
    ((M_LOG2_10 * x as f64) as f32).exp2()
}

#[inline]
fn clipf(a: f32, lo: f32, hi: f32) -> f32 {
    if a < lo {
        lo
    } else if a > hi {
        hi
    } else {
        a
    }
}

#[inline]
fn fmax(a: f32, b: f32) -> f32 {
    if a > b { a } else { b }
}

#[inline]
fn fmin(a: f32, b: f32) -> f32 {
    if a > b { b } else { a }
}

/// What the model tells the coder about one band (FFPsyBand).
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct PsyBand {
    pub bits: i32,
    pub energy: f32,
    pub threshold: f32,
    pub spread: f32,
}

#[derive(Debug, Clone)]
pub(crate) struct PsyChannelOut {
    pub psy_bands: [PsyBand; 128],
    pub entropy: f32,
}

/// Window decision for one channel (FFPsyWindowInfo).
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct WindowInfo {
    pub window_type: [i32; 3],
    pub window_shape: i32,
    pub num_windows: i32,
    pub grouping: [i32; 8],
    pub clipping: [f32; 8],
}

#[derive(Debug, Clone, Copy, Default)]
struct AacPsyBand {
    energy: f32,
    thr: f32,
    thr_quiet: f32,
    nz_lines: f32,
    active_lines: f32,
    pe: f32,
    pe_const: f32,
    norm_fac: f32,
    avoid_holes: i32,
}

#[derive(Debug, Clone)]
struct AacPsyChannel {
    band: [AacPsyBand; 128],
    prev_band: [AacPsyBand; 128],
    next_grouping: u8,
    next_window_seq: i32,
    attack_threshold: f32,
    prev_energy_subshort: [f32; NSUB],
    next_win_level: [f32; AAC_NUM_BLOCKS_SHORT],
    dif_env_hist: [f32; PSY_LAME_HIST],
    hp_env_hist: [f32; PSY_LAME_HIST],
    raw_env_hist: [f32; PSY_LAME_HIST],
    gap_wall: f32,
    gap_wall_hp: f32,
    prev_attack: i32,
    next_attack0_zero: i32,
    frames_since_short: i32,
    rc_frame_num: i64,
    rc_prev_band: [AacPsyBand; 128],
}

#[derive(Debug, Clone, Copy, Default)]
struct AacPsyCoeffs {
    ath: f32,
    barks: f32,
    spread_low: [f32; 2],
    spread_hi: [f32; 2],
    min_snr: f32,
}

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct BitRes {
    pub size: i32,
    pub bits: i32,
    pub alloc: i32,
}

/// FFPsyContext with the AAC model's private data (AacPsyContext) folded in.
pub(crate) struct Psy {
    sample_rate: i32,
    pub cutoff: i32,
    pub bands: [&'static [u8]; 2],
    pub num_bands: [usize; 2],
    pub bitres: BitRes,
    pub pair_joint: [f32; 16],
    pub pair_decoupled: [u8; 16],
    pub ch: Vec<PsyChannelOut>,
    group_num_ch: Vec<usize>,

    chan_bitrate: i32,
    frame_bits: i32,
    fill_level: i32,
    pe_min: f32,
    pe_max: f32,
    pe_previous: f32,
    psy_coef: [[AacPsyCoeffs; 64]; 2],
    pch: Vec<AacPsyChannel>,
    rc_frame_num: i64,
    rc_first_ch: usize,
    rc_fill_level: i32,
    rc_pe_min: f32,
    rc_pe_max: f32,
    rc_pe_previous: f32,
}

fn calc_bark(f: f32) -> f32 {
    13.3 * (0.00076 * f).atan() + 3.5 * ((f / 7500.0) * (f / 7500.0)).atan()
}

const ATH_ADD: i32 = 4;

fn ath(f: f32, add: f32) -> f32 {
    let f = (f / 1000.0) as f64;
    let add = add as f64;
    (3.64 * f.powf(-0.8) - 6.8 * (-0.6 * (f - 3.4) * (f - 3.4)).exp() + 6.0 * (-0.15 * (f - 8.7) * (f - 8.7)).exp()
        + (0.6 + 0.04 * add) * 0.001 * f * f * f * f) as f32
}

fn lame_calc_attack_threshold(bitrate: i32) -> f32 {
    let mut lower_range = 12;
    let mut upper_range = 12;
    let mut lower_range_kbps = PSY_ABR_MAP[12].0;
    let mut upper_range_kbps = PSY_ABR_MAP[12].0;
    for i in 1..13 {
        if bitrate.max(PSY_ABR_MAP[i].0) != bitrate {
            upper_range = i;
            upper_range_kbps = PSY_ABR_MAP[i].0;
            lower_range = i - 1;
            lower_range_kbps = PSY_ABR_MAP[i - 1].0;
            break;
        }
    }
    if (upper_range_kbps - bitrate) > (bitrate - lower_range_kbps) {
        return PSY_ABR_MAP[lower_range].1;
    }
    PSY_ABR_MAP[upper_range].1
}

impl Psy {
    /// ff_psy_init + psy_3gpp_init + lame_window_init for constant-bitrate coding.
    /// `group_map[i]` is 1 for a channel pair element.
    pub(crate) fn new(
        sample_rate: i32,
        bit_rate: i64,
        channels: usize,
        bands: [&'static [u8]; 2],
        num_bands: [usize; 2],
        group_map: &[u8],
        cutoff: i32,
    ) -> Psy {
        let chan_bitrate = (bit_rate as f32 / channels as f32) as i32;
        let bandwidth = cutoff;
        let num_bark = calc_bark(bandwidth as f32);
        let frame_bits = 2560.min((chan_bitrate as i64 * AAC_BLOCK_SIZE_LONG as i64 / sample_rate as i64) as i32);
        let pe_min = 8.0f32 * AAC_BLOCK_SIZE_LONG as f32 * bandwidth as f32 / (sample_rate as f32 * 2.0);
        let pe_max = 12.0f32 * AAC_BLOCK_SIZE_LONG as f32 * bandwidth as f32 / (sample_rate as f32 * 2.0);
        let mut size = 6144 - frame_bits;
        size -= size % 8;
        let fill_level = size;
        let minath = ath((3410.0 - 0.733 * ATH_ADD as f64) as f32, ATH_ADD as f32);
        let mut psy_coef = [[AacPsyCoeffs::default(); 64]; 2];
        for j in 0..2 {
            let coeffs = &mut psy_coef[j];
            let band_sizes = bands[j];
            let line_to_frequency = sample_rate as f32 / if j != 0 { 256.0 } else { 2048.0 };
            let avg_chan_bits = chan_bitrate as f32 * if j != 0 { 128.0 } else { 1024.0 } / sample_rate as f32;
            let bark_pe = 0.024f32 * bits_to_pe(avg_chan_bits) / num_bark;
            let en_spread_low = if j != 0 { PSY_3GPP_EN_SPREAD_LOW_S } else { PSY_3GPP_EN_SPREAD_LOW_L };
            let en_spread_hi =
                if j != 0 || (chan_bitrate as f32) <= 22.0 { PSY_3GPP_EN_SPREAD_HI_S } else { PSY_3GPP_EN_SPREAD_HI_L1 };
            let mut i = 0i32;
            let mut prev = 0.0f32;
            for g in 0..num_bands[j] {
                i += band_sizes[g] as i32;
                let bark = calc_bark((i - 1) as f32 * line_to_frequency);
                coeffs[g].barks = ((bark + prev) as f64 / 2.0) as f32;
                prev = bark;
            }
            for g in 0..num_bands[j] - 1 {
                // FFmpeg measures every width from band 0 (`coeffs->barks`); kept as is.
                let bark_width = coeffs[g + 1].barks - coeffs[0].barks;
                let c = &mut coeffs[g];
                c.spread_low[0] = ff_exp10((-bark_width * PSY_3GPP_THR_SPREAD_LOW) as f64) as f32;
                c.spread_hi[0] = ff_exp10((-bark_width * PSY_3GPP_THR_SPREAD_HI) as f64) as f32;
                c.spread_low[1] = ff_exp10((-bark_width * en_spread_low) as f64) as f32;
                c.spread_hi[1] = ff_exp10((-bark_width * en_spread_hi) as f64) as f32;
                let pe_min = bark_pe * bark_width;
                let minsnr = (((pe_min / band_sizes[g] as f32) as f64).exp2() - 1.5) as f32;
                c.min_snr = clipf(1.0 / minsnr, PSY_SNR_25DB, PSY_SNR_1DB);
            }
            let mut start = 0usize;
            for g in 0..num_bands[j] {
                let mut minscale = ath(start as f32 * line_to_frequency, ATH_ADD as f32);
                for i in 1..band_sizes[g] as usize {
                    minscale = fmin(minscale, ath((start + i) as f32 * line_to_frequency, ATH_ADD as f32));
                }
                coeffs[g].ath = minscale - minath;
                start += band_sizes[g] as usize;
            }
        }

        let attack_threshold = lame_calc_attack_threshold((bit_rate / channels as i64 / 1000) as i32);
        let pch = (0..channels)
            .map(|_| AacPsyChannel {
                band: [AacPsyBand::default(); 128],
                prev_band: [AacPsyBand::default(); 128],
                next_grouping: 0,
                next_window_seq: ONLY_LONG_SEQUENCE,
                attack_threshold,
                prev_energy_subshort: [10.0; NSUB],
                next_win_level: [0.0; AAC_NUM_BLOCKS_SHORT],
                dif_env_hist: [10.0; PSY_LAME_HIST],
                hp_env_hist: [10.0; PSY_LAME_HIST],
                raw_env_hist: [10.0; PSY_LAME_HIST],
                gap_wall: 0.0,
                gap_wall_hp: 0.0,
                prev_attack: 0,
                next_attack0_zero: 0,
                frames_since_short: 0,
                rc_frame_num: -1,
                rc_prev_band: [AacPsyBand::default(); 128],
            })
            .collect();

        Psy {
            sample_rate,
            cutoff,
            bands,
            num_bands,
            bitres: BitRes { size, bits: 0, alloc: 0 },
            pair_joint: [0.0; 16],
            pair_decoupled: [0; 16],
            ch: (0..channels * 2)
                .map(|_| PsyChannelOut { psy_bands: [PsyBand::default(); 128], entropy: 0.0 })
                .collect(),
            group_num_ch: group_map.iter().map(|&g| g as usize + 1).collect(),
            chan_bitrate,
            frame_bits,
            fill_level,
            pe_min,
            pe_max,
            pe_previous: 0.0,
            psy_coef,
            pch,
            rc_frame_num: -1,
            rc_first_ch: 0,
            rc_fill_level: 0,
            rc_pe_min: 0.0,
            rc_pe_max: 0.0,
            rc_pe_previous: 0.0,
        }
    }

    fn find_group_num_ch(&self, channel: usize) -> usize {
        let mut i = 0;
        let mut ch = 0;
        while ch <= channel {
            ch += self.group_num_ch[i];
            i += 1;
        }
        self.group_num_ch[i - 1]
    }

    /// calc_bit_demand (5.6.1.2).
    fn calc_bit_demand(&mut self, pe: f32, bits: i32, size: i32, short_window: bool) -> i32 {
        let (bitsave_slope, bitsave_add, bitspend_slope, bitspend_add, clip_low, clip_high) = if short_window {
            (
                PSY_3GPP_SAVE_SLOPE_S,
                PSY_3GPP_SAVE_ADD_S,
                PSY_3GPP_SPEND_SLOPE_S,
                PSY_3GPP_SPEND_ADD_S,
                PSY_3GPP_CLIP_LO_S,
                PSY_3GPP_CLIP_HI_S,
            )
        } else {
            (
                PSY_3GPP_SAVE_SLOPE_L,
                PSY_3GPP_SAVE_ADD_L,
                PSY_3GPP_SPEND_SLOPE_L,
                PSY_3GPP_SPEND_ADD_L,
                PSY_3GPP_CLIP_LO_L,
                PSY_3GPP_CLIP_HI_L,
            )
        };
        self.fill_level += self.frame_bits - bits;
        self.fill_level = self.fill_level.clamp(0, size);
        let fill_level = clipf(self.fill_level as f32 / size as f32, clip_low, clip_high);
        let clipped_pe = clipf(pe, self.pe_min, self.pe_max);
        let bit_save = (fill_level + bitsave_add) * bitsave_slope;
        let bit_spend = (fill_level + bitspend_add) * bitspend_slope;
        let mut bit_factor =
            1.0 - bit_save + ((bit_spend - bit_save) / (self.pe_max - self.pe_min)) * (clipped_pe - self.pe_min);
        bit_factor = 1.0 + (bit_factor - 1.0) * PSY_3GPP_DEMAND_SCALE;
        self.pe_max = fmax(pe, self.pe_max);
        let forgetful_min_pe =
            ((self.pe_min * PSY_PE_FORGET_SLOPE) + fmax(self.pe_min, pe * (pe / self.pe_max))) / (PSY_PE_FORGET_SLOPE + 1.0);
        self.pe_min = fmin(pe, forgetful_min_pe);
        let a = self.frame_bits as f32 * bit_factor;
        let b = (self.frame_bits + size - bits).max(self.frame_bits / 8) as f32;
        fmin(a, b) as i32
    }

    /// psy_3gpp_analyze: thresholds for the channels of the group starting at `channel`.
    pub(crate) fn analyze(&mut self, frame_num: i64, channel: usize, coeffs: [&[f32]; 2], wi: &[WindowInfo]) {
        let num_ch = self.find_group_num_ch(channel);
        if frame_num != self.rc_frame_num {
            self.rc_frame_num = frame_num;
            self.rc_first_ch = channel;
            self.rc_fill_level = self.fill_level;
            self.rc_pe_min = self.pe_min;
            self.rc_pe_max = self.pe_max;
            self.rc_pe_previous = self.pe_previous;
        } else if channel == self.rc_first_ch {
            self.fill_level = self.rc_fill_level;
            self.pe_min = self.rc_pe_min;
            self.pe_max = self.rc_pe_max;
            self.pe_previous = self.rc_pe_previous;
        }
        for ch in 0..num_ch {
            let pch = &mut self.pch[channel + ch];
            if frame_num != pch.rc_frame_num {
                pch.rc_frame_num = frame_num;
                pch.rc_prev_band = pch.prev_band;
            } else {
                pch.prev_band = pch.rc_prev_band;
            }
            self.analyze_channel(channel + ch, coeffs[ch], &wi[ch]);
        }
    }

    fn analyze_channel(&mut self, channel: usize, coefs: &[f32], wi: &WindowInfo) {
        let short = wi.num_windows == 8;
        let num_bands = self.num_bands[short as usize];
        let band_sizes = self.bands[short as usize];
        let mut spread_en = [0.0f32; 128];
        let mut a = 0.0f32;
        let mut active_lines = 0.0f32;
        let mut norm_fac = 0.0f32;
        let mut pe: f32 = if self.chan_bitrate > 32000 {
            0.0
        } else {
            fmax(50.0, 100.0 - self.chan_bitrate as f32 * 100.0 / 32000.0)
        };
        let mut s2l = [0u8; 16];
        let start_after_long = short && wi.window_type[1] == LONG_START_SEQUENCE;
        if start_after_long {
            let ls = self.bands[0];
            let ln = self.num_bands[0];
            let ss = self.bands[1];
            let (mut lacc, mut sacc, mut gl) = (0usize, 0usize, 0usize);
            let mut gs = 0;
            while gs < num_bands && gs < 16 {
                let center8 = (sacc + ss[gs] as usize / 2) * 8;
                while gl < ln - 1 && lacc + ls[gl] as usize <= center8 {
                    lacc += ls[gl] as usize;
                    gl += 1;
                }
                s2l[gs] = gl as u8;
                sacc += ss[gs] as usize;
                gs += 1;
            }
        }
        let avoid_hole_thr = if short { PSY_3GPP_AH_THR_SHORT } else { PSY_3GPP_AH_THR_LONG };
        let bandwidth = self.cutoff;
        let cutoff = (bandwidth as i64 * 2048 / wi.num_windows as i64 / self.sample_rate as i64) as usize;
        let nw16 = wi.num_windows as usize * 16;

        let coeffs = &mut self.psy_coef[short as usize];
        let pch = &mut self.pch[channel];

        // calc_thr_3gpp: energies, initial thresholds, line counts
        {
            let mut start = 0usize;
            let mut w = 0;
            while w < nw16 {
                let mut wstart = 0usize;
                for g in 0..num_bands {
                    let band = &mut pch.band[w + g];
                    let mut form_factor = 0.0f32;
                    band.energy = 0.0;
                    if wstart < cutoff {
                        for i in 0..band_sizes[g] as usize {
                            let c = coefs[start + i];
                            band.energy += c * c;
                            form_factor += c.abs().sqrt();
                        }
                    }
                    let temp = if band.energy > 0.0 { (band_sizes[g] as f32 / band.energy).sqrt() } else { 0.0 };
                    band.thr = band.energy * 0.001258925;
                    band.nz_lines = form_factor * temp.sqrt();
                    start += band_sizes[g] as usize;
                    wstart += band_sizes[g] as usize;
                }
                w += 16;
            }
        }

        let mut w = 0;
        while w < nw16 {
            spread_en[w] = pch.band[w].energy;
            for g in 1..num_bands {
                pch.band[w + g].thr = fmax(pch.band[w + g].thr, pch.band[w + g - 1].thr * coeffs[g].spread_hi[0]);
                spread_en[w + g] = fmax(pch.band[w + g].energy, spread_en[w + g - 1] * coeffs[g].spread_hi[1]);
            }
            for g in (0..num_bands.saturating_sub(1)).rev() {
                pch.band[w + g].thr = fmax(pch.band[w + g].thr, pch.band[w + g + 1].thr * coeffs[g].spread_low[0]);
                spread_en[w + g] = fmax(spread_en[w + g], spread_en[w + g + 1] * coeffs[g].spread_low[1]);
            }
            for g in 0..num_bands {
                let prev_thr_quiet = pch.prev_band[w + g].thr_quiet;
                let prev_s2l_thr = pch.prev_band[s2l[g.min(15)] as usize].thr;
                let band = &mut pch.band[w + g];
                band.thr = fmax(band.thr, coeffs[g].ath);
                band.thr_quiet = band.thr;
                if !(wi.window_type[0] == LONG_STOP_SEQUENCE || (w == 0 && wi.window_type[1] == LONG_START_SEQUENCE)) {
                    band.thr = fmax(PSY_3GPP_RPEMIN * band.thr, fmin(band.thr, PSY_3GPP_RPELEV * prev_thr_quiet));
                } else if w == 0 && start_after_long {
                    band.thr = fmax(PSY_3GPP_RPEMIN * band.thr, fmin(band.thr, PSY_3GPP_RPELEV * prev_s2l_thr / 8.0));
                }
                pe += calc_pe_3gpp(band);
                a += band.pe_const;
                active_lines += band.active_lines;
                if spread_en[w + g] * avoid_hole_thr > band.energy || coeffs[g].min_snr > 1.0 {
                    band.avoid_holes = PSY_3GPP_AH_NONE;
                } else {
                    band.avoid_holes = PSY_3GPP_AH_INACTIVE;
                }
            }
            w += 16;
        }

        self.ch[channel].entropy = pe;
        let desired_bits_i;
        let mut desired_pe;
        {
            // calc_bit_demand needs &mut self; re-borrow afterwards.
            let bits = self.bitres.bits;
            let size = self.bitres.size;
            desired_bits_i = self.calc_bit_demand(pe, bits, size, short);
            let desired_bits = desired_bits_i as f32;
            desired_pe = bits_to_pe(desired_bits);
            if bits > 0 {
                desired_pe *= clipf(self.pe_previous / bits_to_pe(bits as f32), 1.0 / 1.15, 1.15);
            }
            self.pe_previous = bits_to_pe(desired_bits);
            self.bitres.alloc = desired_bits as i32;
        }
        let coeffs = &mut self.psy_coef[short as usize];
        let pch = &mut self.pch[channel];

        if desired_pe < pe {
            // 5.6.1.3.4 first estimation of the reduction value
            let mut w = 0;
            while w < nw16 {
                let reduction = calc_reduction_3gpp(a, desired_pe, pe, active_lines);
                pe = 0.0;
                a = 0.0;
                active_lines = 0.0;
                for g in 0..num_bands {
                    let band = &mut pch.band[w + g];
                    band.thr = calc_reduced_thr_3gpp(band, coeffs[g].min_snr, reduction);
                    pe += calc_pe_3gpp(band);
                    a += band.pe_const;
                    active_lines += band.active_lines;
                }
                w += 16;
            }
            // 5.6.1.3.5 second estimation
            let mut delta_pe = 0.0f32;
            let mut reduction = f32::NAN;
            for _ in 0..2 {
                let mut pe_no_ah = 0.0f32;
                active_lines = 0.0;
                a = 0.0;
                let mut w = 0;
                while w < nw16 {
                    for g in 0..num_bands {
                        let band = &pch.band[w + g];
                        if band.avoid_holes != PSY_3GPP_AH_ACTIVE {
                            pe_no_ah += band.pe;
                            a += band.pe_const;
                            active_lines += band.active_lines;
                        }
                    }
                    w += 16;
                }
                let desired_pe_no_ah = fmax(desired_pe - (pe - pe_no_ah), 0.0);
                if active_lines > 0.0 {
                    reduction = calc_reduction_3gpp(a, desired_pe_no_ah, pe_no_ah, active_lines);
                }
                pe = 0.0;
                let mut w = 0;
                while w < nw16 {
                    for g in 0..num_bands {
                        let band = &mut pch.band[w + g];
                        if active_lines > 0.0 {
                            band.thr = calc_reduced_thr_3gpp(band, coeffs[g].min_snr, reduction);
                        }
                        pe += calc_pe_3gpp(band);
                        band.norm_fac = if band.thr > 0.0 { band.active_lines / band.thr } else { 0.0 };
                        norm_fac += band.norm_fac;
                    }
                    w += 16;
                }
                delta_pe = desired_pe - pe;
                if delta_pe.abs() > 0.05 * desired_pe {
                    break;
                }
            }

            if pe < 1.15 * desired_pe {
                // final threshold modification by linearization
                norm_fac = if norm_fac != 0.0 { 1.0 / norm_fac } else { 0.0 };
                let mut w = 0;
                while w < nw16 {
                    for g in 0..num_bands {
                        let band = &mut pch.band[w + g];
                        if band.active_lines > 0.5 {
                            let delta_sfb_pe = band.norm_fac * norm_fac * delta_pe;
                            let mut thr = band.thr;
                            thr *= (delta_sfb_pe / band.active_lines).exp2();
                            if thr > coeffs[g].min_snr * band.energy && band.avoid_holes == PSY_3GPP_AH_INACTIVE {
                                thr = fmax(band.thr, coeffs[g].min_snr * band.energy);
                            }
                            band.thr = thr;
                        }
                    }
                    w += 16;
                }
            } else {
                // further perceptual entropy reduction
                let mut g = num_bands;
                while pe > desired_pe && g > 0 {
                    g -= 1;
                    let mut w = 0;
                    while w < nw16 {
                        let band = &mut pch.band[w + g];
                        if band.avoid_holes != PSY_3GPP_AH_NONE && coeffs[g].min_snr < PSY_SNR_1DB {
                            coeffs[g].min_snr = PSY_SNR_1DB;
                            band.thr = fmax(band.thr, band.energy * PSY_SNR_1DB);
                            pe += band.active_lines * 1.5 - band.pe;
                        }
                        w += 16;
                    }
                }
            }
        }

        // signal-relative mask ceiling (CBR: PSY_THRFL_CBR above the knee)
        {
            let lo = ff_exp10f(-PSY_THRFL_CBR / 10.0);
            let l2f = self.sample_rate as f32 / 2.0 / if wi.num_windows == 1 { 1024.0 } else { 128.0 };
            let mut w = 0;
            while w < nw16 {
                let mut start = 0i32;
                for g in 0..num_bands {
                    let band = &mut pch.band[w + g];
                    if start as f32 * l2f >= PSY_THRFL_CBR_KNEE {
                        band.thr = fmin(band.thr, fmax(coeffs[g].ath, band.energy * lo));
                    }
                    start += band_sizes[g] as i32;
                }
                w += 16;
            }
        }

        let out = &mut self.ch[channel].psy_bands;
        let mut w = 0;
        while w < nw16 {
            for g in 0..num_bands {
                let band = &pch.band[w + g];
                let pb = &mut out[w + g];
                pb.threshold = band.thr;
                pb.energy = band.energy;
                pb.spread = band.active_lines * 2.0 / band_sizes[g] as f32;
                pb.bits = pe_to_bits(band.pe) as i32;
            }
            w += 16;
        }
        pch.prev_band = pch.band;
        let _ = desired_bits_i;
    }

    /// psy_lame_window: block switching for one channel. `la` is the look-ahead (None while
    /// flushing).
    pub(crate) fn window(&mut self, la: Option<&[f32]>, channel: usize, prev_type: i32) -> WindowInfo {
        let mut attacks = [0i32; AAC_NUM_BLOCKS_SHORT + 1];
        let pch = &mut self.pch[channel];
        let uselongblock = lame_detect(pch, la, prev_type, &mut attacks);
        lame_apply(pch, uselongblock, &attacks, prev_type, la.is_some())
    }

    /// psy_lame_window_pair: both channels of a pair decided together.
    pub(crate) fn window_pair(
        &mut self,
        la0: &[f32],
        la1: &[f32],
        channel0: usize,
        channel1: usize,
        prev_type0: i32,
        prev_type1: i32,
    ) -> [WindowInfo; 2] {
        let mut att0 = [0i32; AAC_NUM_BLOCKS_SHORT + 1];
        let mut att1 = [0i32; AAC_NUM_BLOCKS_SHORT + 1];
        let decoupled = self.pair_decoupled[(channel0 >> 1) & 15] != 0;
        let (p0, p1) = two_mut(&mut self.pch, channel0, channel1);
        let u0 = lame_detect(p0, Some(la0), prev_type0, &mut att0);
        let u1 = lame_detect(p1, Some(la1), prev_type1, &mut att1);
        let u = u0 && u1;
        if decoupled {
            let w0 = lame_apply(p0, u0, &att0, prev_type0, true);
            let w1 = lame_apply(p1, u1, &att1, prev_type1, true);
            return [w0, w1];
        }
        let mut merged = [0i32; AAC_NUM_BLOCKS_SHORT + 1];
        for i in 0..AAC_NUM_BLOCKS_SHORT + 1 {
            merged[i] = if att0[i] != 0 { att0[i] } else { att1[i] };
        }
        for i in 0..AAC_NUM_BLOCKS_SHORT {
            let m = fmax(p0.next_win_level[i], p1.next_win_level[i]);
            p0.next_win_level[i] = m;
            p1.next_win_level[i] = m;
        }
        let w0 = lame_apply(p0, u, &merged, prev_type0, true);
        let w1 = lame_apply(p1, u, &merged, prev_type1, true);
        [w0, w1]
    }
}

fn two_mut<T>(v: &mut [T], a: usize, b: usize) -> (&mut T, &mut T) {
    assert!(a < b);
    let (x, y) = v.split_at_mut(b);
    (&mut x[a], &mut y[0])
}

fn calc_pe_3gpp(band: &mut AacPsyBand) -> f32 {
    band.pe = 0.0;
    band.pe_const = 0.0;
    band.active_lines = 0.0;
    if band.energy > band.thr {
        let mut a = band.energy.log2();
        let mut pe = a - band.thr.log2();
        band.active_lines = band.nz_lines;
        if pe < PSY_3GPP_C1 {
            pe = pe * PSY_3GPP_C3 + PSY_3GPP_C2;
            a = a * PSY_3GPP_C3 + PSY_3GPP_C2;
            band.active_lines *= PSY_3GPP_C3;
        }
        band.pe = pe * band.nz_lines;
        band.pe_const = a * band.nz_lines;
    }
    band.pe
}

fn calc_reduction_3gpp(a: f32, desired_pe: f32, pe: f32, active_lines: f32) -> f32 {
    if active_lines == 0.0 {
        return 0.0;
    }
    let thr_avg = ((a - pe) / (4.0 * active_lines)).exp2();
    let reduction = ((a - desired_pe) / (4.0 * active_lines)).exp2() - thr_avg;
    fmax(reduction, 0.0)
}

fn calc_reduced_thr_3gpp(band: &mut AacPsyBand, min_snr: f32, reduction: f32) -> f32 {
    let mut thr = band.thr;
    if band.energy > thr {
        thr = thr.sqrt();
        thr = thr.sqrt() + reduction;
        thr *= thr;
        thr *= thr;
        if thr > band.energy * min_snr && band.avoid_holes != PSY_3GPP_AH_NONE {
            thr = fmax(band.thr, band.energy * min_snr);
            band.avoid_holes = PSY_3GPP_AH_ACTIVE;
        }
    }
    thr
}

fn psy_hp_filter(firbuf: &[f32], hpfsmpl: &mut [f32; AAC_BLOCK_SIZE_LONG]) {
    for i in 0..AAC_BLOCK_SIZE_LONG {
        let mut sum1 = firbuf[i + (PSY_LAME_FIR_LEN - 1) / 2];
        let mut sum2 = 0.0f32;
        let mut j = 0;
        while j < ((PSY_LAME_FIR_LEN - 1) / 2) - 1 {
            sum1 += PSY_FIR_COEFFS[j] * (firbuf[i + j] + firbuf[i + PSY_LAME_FIR_LEN - j]);
            sum2 += PSY_FIR_COEFFS[j + 1] * (firbuf[i + j + 1] + firbuf[i + PSY_LAME_FIR_LEN - j - 1]);
            j += 2;
        }
        hpfsmpl[i] = (sum1 + sum2) * 32768.0;
    }
}

fn lame_apply_block_type(ctx: &mut AacPsyChannel, wi: &mut WindowInfo, uselongblock: bool) {
    let mut blocktype = ONLY_LONG_SEQUENCE;
    if uselongblock {
        if ctx.next_window_seq == EIGHT_SHORT_SEQUENCE {
            blocktype = LONG_STOP_SEQUENCE;
        }
    } else {
        blocktype = EIGHT_SHORT_SEQUENCE;
        if ctx.next_window_seq == ONLY_LONG_SEQUENCE {
            ctx.next_window_seq = LONG_START_SEQUENCE;
        }
        if ctx.next_window_seq == LONG_STOP_SEQUENCE {
            ctx.next_window_seq = EIGHT_SHORT_SEQUENCE;
        }
    }
    wi.window_type[0] = ctx.next_window_seq;
    ctx.next_window_seq = blocktype;
}

/// psy_lame_detect: attack detection; fills `attacks` and returns the raw long/short choice.
/// `la` holds at least 1024 + 32 samples from the look-ahead point (frame offset 1536).
fn lame_detect(pch: &mut AacPsyChannel, la: Option<&[f32]>, prev_type: i32, attacks: &mut [i32; 9]) -> bool {
    let Some(la_full) = la else {
        return prev_type != EIGHT_SHORT_SEQUENCE;
    };
    let mut uselongblock = true;
    let mut hpfsmpl = [0.0f32; AAC_BLOCK_SIZE_LONG];
    let mut attack_intensity = [0.0f32; (AAC_NUM_BLOCKS_SHORT + 1) * PSY_LAME_NUM_SUBBLOCKS];
    let mut energy_subshort = [0.0f32; (AAC_NUM_BLOCKS_SHORT + 1) * PSY_LAME_NUM_SUBBLOCKS];
    let mut energy_short = [0.0f32; AAC_NUM_BLOCKS_SHORT + 1];
    let la = la_full;
    let firbuf = &la_full[AAC_BLOCK_SIZE_SHORT / 4 - PSY_LAME_FIR_LEN..];
    let mut att_sum = 0i32;

    psy_hp_filter(firbuf, &mut hpfsmpl);

    for i in 0..PSY_LAME_NUM_SUBBLOCKS {
        energy_subshort[i] = pch.prev_energy_subshort[i + (AAC_NUM_BLOCKS_SHORT - 1) * PSY_LAME_NUM_SUBBLOCKS];
        attack_intensity[i] =
            energy_subshort[i] / pch.prev_energy_subshort[i + (AAC_NUM_BLOCKS_SHORT - 1) * PSY_LAME_NUM_SUBBLOCKS - 2];
        energy_short[0] += energy_subshort[i];
    }

    let sub = AAC_BLOCK_SIZE_LONG / NSUB;
    for i in 0..NSUB {
        let mut p = 1.0f32;
        for v in &hpfsmpl[i * sub..(i + 1) * sub] {
            p = fmax(p, v.abs());
        }
        pch.prev_energy_subshort[i] = p;
        energy_subshort[i + PSY_LAME_NUM_SUBBLOCKS] = p;
        energy_short[1 + i / PSY_LAME_NUM_SUBBLOCKS] += p;
        let r = energy_subshort[i + PSY_LAME_NUM_SUBBLOCKS - 2];
        if p > r {
            p /= r;
        } else if r > p * 10.0 {
            p = r / (p * 10.0);
        } else {
            p = 0.0;
        }
        attack_intensity[i + PSY_LAME_NUM_SUBBLOCKS] = p;
    }
    pch.next_win_level.copy_from_slice(&energy_short[1..AAC_NUM_BLOCKS_SHORT + 1]);

    {
        let mut frame_peak = 1.0f32;
        let mut env = [0.0f32; PSY_LAME_HIST + NSUB];
        let mut denv = [0.0f32; PSY_LAME_HIST + NSUB];
        let nov_gate = 1.25f32;
        denv[..PSY_LAME_HIST].copy_from_slice(&pch.dif_env_hist);
        for i in 0..NSUB {
            let mut p = 0.0f32;
            for j2 in i * sub + 1..(i + 1) * sub {
                p = fmax(p, (la[j2] - la[j2 - 1]).abs());
            }
            denv[PSY_LAME_HIST + i] = fmax(p * 32768.0, 1.0);
        }
        pch.dif_env_hist.copy_from_slice(&denv[NSUB..NSUB + PSY_LAME_HIST]);
        env[..PSY_LAME_HIST].copy_from_slice(&pch.hp_env_hist);
        env[PSY_LAME_HIST..].copy_from_slice(&energy_subshort[PSY_LAME_NUM_SUBBLOCKS..PSY_LAME_NUM_SUBBLOCKS + NSUB]);
        for &e in &energy_subshort[PSY_LAME_NUM_SUBBLOCKS..(AAC_NUM_BLOCKS_SHORT + 1) * PSY_LAME_NUM_SUBBLOCKS] {
            frame_peak = fmax(frame_peak, e);
        }
        for i in 0..(AAC_NUM_BLOCKS_SHORT + 1) * PSY_LAME_NUM_SUBBLOCKS {
            if attacks[i / PSY_LAME_NUM_SUBBLOCKS] != 0 {
                continue;
            }
            let mut thr = pch.attack_threshold;
            if i >= PSY_LAME_NUM_SUBBLOCKS
                && pch.frames_since_short >= PSY_LAME_PE_GAP
                && energy_subshort[i - PSY_LAME_NUM_SUBBLOCKS] < PSY_LAME_PE_QUIET * frame_peak
            {
                thr *= PSY_LAME_PE_RED;
            }
            if attack_intensity[i] > thr {
                if nov_gate > 0.0 && i >= PSY_LAME_NUM_SUBBLOCKS {
                    let pos = PSY_LAME_HIST + i - PSY_LAME_NUM_SUBBLOCKS;
                    let mut nearmax = 1.0f32;
                    let mut deepmax = 1.0f32;
                    for k in 3..=8 {
                        nearmax = fmax(nearmax, env[pos - k]);
                    }
                    for k in 3..=PSY_LAME_NOV_BACK {
                        deepmax = fmax(deepmax, env[pos - k]);
                    }
                    if energy_subshort[i] < nov_gate * nearmax
                        || (energy_subshort[i] < nov_gate * deepmax && pch.frames_since_short >= PSY_LAME_PE_GAP)
                    {
                        continue;
                    }
                }
                if i >= PSY_LAME_NUM_SUBBLOCKS {
                    let pos = PSY_LAME_HIST + i - PSY_LAME_NUM_SUBBLOCKS;
                    let mut dmax = 1.0f32;
                    let mut premin = 1e30f32;
                    for k in 1..=PSY_LAME_NOV_BACK {
                        dmax = fmax(dmax, denv[pos - k]);
                    }
                    for k in 1..=4 {
                        premin = fmin(premin, env[pos - k]);
                    }
                    if denv[pos] < PSY_LAME_HFN_REL * dmax
                        && denv[pos] < PSY_LAME_HFN_ABS
                        && premin * PSY_LAME_HFN_PRE > energy_subshort[i]
                    {
                        continue;
                    }
                }
                attacks[i / PSY_LAME_NUM_SUBBLOCKS] = (i % PSY_LAME_NUM_SUBBLOCKS) as i32 + 1;
            }
        }
    }

    for i in 1..AAC_NUM_BLOCKS_SHORT + 1 {
        let u = energy_short[i - 1];
        let v = energy_short[i];
        let m = fmax(u, v);
        if m < 40000.0 && u < 2.3 * v && v < 2.3 * u {
            if i == 1 && attacks[0] < attacks[i] {
                attacks[0] = 0;
            }
            attacks[i] = 0;
        }
        att_sum += attacks[i];
    }

    {
        let mut renv = [0.0f32; PSY_LAME_HIST + NSUB];
        let mut henv = [0.0f32; PSY_LAME_HIST + NSUB];
        renv[..PSY_LAME_HIST].copy_from_slice(&pch.raw_env_hist);
        for i in 0..NSUB {
            let mut p = 0.0f32;
            for j2 in 0..64 {
                p = fmax(p, la[i * 64 + j2].abs());
            }
            renv[PSY_LAME_HIST + i] = fmax(p * 32768.0, 1.0);
        }
        henv[..PSY_LAME_HIST].copy_from_slice(&pch.hp_env_hist);
        henv[PSY_LAME_HIST..].copy_from_slice(&energy_subshort[PSY_LAME_NUM_SUBBLOCKS..PSY_LAME_NUM_SUBBLOCKS + NSUB]);
        for e in 0..2 {
            let ev: &[f32] = if e == 0 { &renv } else { &henv };
            let mut wall = if e == 0 { pch.gap_wall } else { pch.gap_wall_hp };
            for i in 0..NSUB {
                let b = (i + PSY_LAME_NUM_SUBBLOCKS) / PSY_LAME_NUM_SUBBLOCKS;
                let pos = PSY_LAME_HIST + i;
                let cand = ev[pos];
                let quiet = wall / PSY_LAME_GAP_DEPTH;
                let mut run = 0;
                let mut k0 = 0;
                for k in 3..=8 {
                    if ev[pos - k] < quiet {
                        k0 = k;
                        break;
                    }
                }
                if k0 != 0 {
                    let mut k = k0;
                    while k <= PSY_LAME_GAP_BACK && ev[pos - k] < quiet {
                        run += 1;
                        k += 1;
                    }
                }
                if e == 1 && run < 4 {
                    let mut dmax = 1.0f32;
                    for k in 3..=PSY_LAME_GAP_BACK {
                        dmax = fmax(dmax, ev[pos - k]);
                    }
                    if cand > PSY_LAME_GAP_TOWER * dmax {
                        run = 4;
                    }
                }
                if attacks[b] == 0 && run >= 4 && cand > PSY_LAME_GAP_LEVEL * wall && cand > PSY_LAME_GAP_FLOOR {
                    attacks[b] = ((i + PSY_LAME_NUM_SUBBLOCKS) % PSY_LAME_NUM_SUBBLOCKS) as i32 + 1;
                    att_sum += attacks[b];
                }
                wall = fmax(wall * 0.996, cand);
            }
            if e == 0 {
                pch.gap_wall = wall;
            } else {
                pch.gap_wall_hp = wall;
            }
        }
        pch.raw_env_hist.copy_from_slice(&renv[NSUB..NSUB + PSY_LAME_HIST]);
    }

    pch.hp_env_hist.copy_within(NSUB.., 0);
    pch.hp_env_hist[PSY_LAME_HIST - NSUB..]
        .copy_from_slice(&energy_subshort[PSY_LAME_NUM_SUBBLOCKS..PSY_LAME_NUM_SUBBLOCKS + NSUB]);

    if pch.next_attack0_zero != 0 {
        attacks[0] = 0;
    }
    pch.next_attack0_zero = (attacks[AAC_NUM_BLOCKS_SHORT] == 0) as i32;

    if attacks[0] <= pch.prev_attack {
        attacks[0] = 0;
    }
    att_sum += attacks[0];

    if pch.prev_attack == PSY_LAME_NUM_SUBBLOCKS as i32 || att_sum != 0 {
        uselongblock = false;
        for i in 1..AAC_NUM_BLOCKS_SHORT + 1 {
            if attacks[i] != 0 && attacks[i - 1] != 0 {
                attacks[i] = 0;
            }
        }
    }
    uselongblock
}

/// psy_lame_apply: the block-type state machine and grouping.
fn lame_apply(pch: &mut AacPsyChannel, uselongblock: bool, attacks: &[i32; 9], prev_type: i32, have_la: bool) -> WindowInfo {
    let mut wi = WindowInfo::default();
    if have_la {
        pch.frames_since_short = if uselongblock { pch.frames_since_short + 1 } else { 0 };
    }
    lame_apply_block_type(pch, &mut wi, uselongblock);
    wi.window_type[1] = prev_type;
    if wi.window_type[0] != EIGHT_SHORT_SEQUENCE {
        wi.num_windows = 1;
        wi.grouping[0] = 1;
        wi.window_shape = if wi.window_type[0] == LONG_START_SEQUENCE { 0 } else { 1 };
    } else {
        let mut lastgrp = 0;
        wi.num_windows = 8;
        wi.window_shape = 0;
        for i in 0..8 {
            if (pch.next_grouping >> i) & 1 == 0 {
                lastgrp = i;
            }
            wi.grouping[lastgrp] += 1;
        }
    }
    let mut grouping = 0;
    for (i, &a) in attacks.iter().enumerate() {
        if a != 0 {
            grouping = i;
            break;
        }
    }
    pch.next_grouping = WINDOW_GROUPING[grouping];
    {
        let mut bits = 0u8;
        let mut glen = 1;
        for i in 1..AAC_NUM_BLOCKS_SHORT {
            let a = pch.next_win_level[i];
            let b = pch.next_win_level[i - 1];
            let hi = fmax(a, b);
            let lo = fmax(fmin(a, b), 1.0);
            if hi <= lo * PSY_LAME_GRP_RATIO && glen < PSY_LAME_GRP_MAX {
                bits |= 1 << i;
                glen += 1;
            } else {
                glen = 1;
            }
        }
        pch.next_grouping = bits;
    }
    pch.prev_attack = attacks[AAC_NUM_BLOCKS_SHORT - 1];
    wi
}
