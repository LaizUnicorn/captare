//! Band quantization, codebook sectioning, special-band scalefactors and PNS candidacy.
//!
//! Follows FFmpeg n9.1 libavcodec/aaccoder.c (quantize_and_encode_band_cost_template,
//! set_special_band_scalefactors, mark_pns), libavcodec/aaccoder_trellis.h
//! (codebook_trellis_rate), libavcodec/aacenc_utils.h, libavcodec/aacenc_quantization.h,
//! libavcodec/aacenc_quantization_misc.h (cost cache), libavcodec/aacencdsp.c and
//! libavcodec/aacenctab.h / aactab.c (pow2sf/pow34sf tables, codebook limits).
//! Rust port of FFmpeg (LGPL-2.1-or-later), see NOTICE.

use std::sync::OnceLock;

use super::bits::BitWriter;
use super::tables::{CODEBOOK_VECTORS, SPECTRAL_BITS, SPECTRAL_CODES};
use super::{Ctx, INTENSITY_BT, INTENSITY_BT2, NOISE_BT, POW_SF2_ZERO, SCALE_DIV_512, SCALE_MAX_DIFF, SCALE_ONE_POS, Sce};

pub(crate) const ROUND_STANDARD: f32 = 0.4054;
pub(crate) const ROUND_TO_ZERO: f32 = 0.1054;
const C_QUANT: f32 = 0.4054;
const ESC_BT: usize = 11;

pub(crate) const RUN_VALUE_BITS_LONG: [u8; 64] = [
    5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 10, 10, 10, 10, 10, 10, 10, 10, 10,
    10, 10, 10, 10, 10, 10, 10, 10, 10, 10, 10, 10, 10, 10, 10, 10, 10, 10, 10, 10, 10, 10, 10, 15,
];
pub(crate) const RUN_VALUE_BITS_SHORT: [u8; 16] = [3, 3, 3, 3, 3, 3, 3, 6, 6, 6, 6, 6, 6, 6, 6, 9];
pub(crate) const TNS_MIN_SFB_SHORT: [u8; 16] = [2, 2, 2, 3, 3, 4, 6, 6, 8, 10, 10, 12, 12, 12, 12, 12];
pub(crate) const TNS_MIN_SFB_LONG: [u8; 16] = [12, 13, 15, 16, 17, 20, 25, 26, 24, 28, 30, 31, 31, 31, 31, 31];
const CB_TOT_ALL: usize = 15;
const AAC_CB_OUT_MAP: [u8; CB_TOT_ALL] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 14, 15];
const AAC_CB_IN_MAP: [u8; CB_TOT_ALL + 1] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 0, 12, 13, 14];
const AAC_CB_RANGE: [u8; 12] = [0, 3, 3, 3, 3, 9, 9, 8, 8, 13, 13, 17];
const AAC_CB_MAXVAL: [u8; 12] = [0, 1, 1, 2, 2, 4, 4, 7, 7, 12, 12, 16];
const AAC_MAXVAL_CB: [u8; 14] = [0, 1, 3, 5, 5, 7, 7, 7, 9, 9, 9, 9, 9, 11];

pub(crate) struct Tabs {
    pub pow2sf: [f32; 428],
    pub pow34sf: [f32; 428],
    pub esc_pow43: Vec<f32>,
}

/// aac_tableinit + ff_aac_coder_init_tables.
pub(crate) fn tabs() -> &'static Tabs {
    static T: OnceLock<Tabs> = OnceLock::new();
    T.get_or_init(|| {
        #[allow(clippy::excessive_precision, clippy::approx_constant)]
        const EXP2_LUT: [f32; 16] = [
            1.000_000_000_000_000_000_00,
            1.044_273_782_427_413_840_32,
            1.090_507_732_665_257_659_21,
            1.138_788_634_756_691_653_70,
            1.189_207_115_002_721_066_72,
            1.241_857_812_073_484_048_59,
            1.296_839_554_651_009_665_93,
            1.354_255_546_936_892_728_30,
            1.414_213_562_373_095_048_80,
            1.476_826_145_939_499_311_39,
            1.542_210_825_407_940_823_61,
            1.610_490_331_949_254_308_18,
            1.681_792_830_507_429_086_06,
            1.756_252_160_373_299_483_11,
            1.834_008_086_409_342_463_49,
            1.915_206_561_397_147_293_87,
        ];
        #[allow(clippy::excessive_precision)]
        let mut t1: f32 = 8.881_784_197_001_252_323_389_053_344_726_562_5e-16;
        #[allow(clippy::excessive_precision)]
        let mut t2: f32 = 3.637_978_807_091_712_951_660_156_25e-12;
        let mut t1_inc_prev = 0;
        let mut t2_inc_prev = 8;
        let mut pow2sf = [0.0f32; 428];
        let mut pow34sf = [0.0f32; 428];
        for i in 0..428usize {
            let t1_inc_cur = 4 * (i % 4);
            let t2_inc_cur = (8 + 3 * i) % 16;
            if t1_inc_cur < t1_inc_prev {
                t1 *= 2.0;
            }
            if t2_inc_cur < t2_inc_prev {
                t2 *= 2.0;
            }
            pow2sf[i] = t1 * EXP2_LUT[t1_inc_cur];
            pow34sf[i] = t2 * EXP2_LUT[t2_inc_cur];
            t1_inc_prev = t1_inc_cur;
            t2_inc_prev = t2_inc_cur;
        }
        let esc_pow43 = (0..1 << 13).map(|c: i32| c as f32 * (c as f32).cbrt()).collect();
        Tabs { pow2sf, pow34sf, esc_pow43 }
    })
}

#[inline]
pub(crate) fn abs_pow34(out: &mut [f32], inp: &[f32]) {
    for (o, &i) in out.iter_mut().zip(inp) {
        let a = i.abs();
        *o = (a * a.sqrt()).sqrt();
    }
}

#[inline]
fn quant(coef: f32, q: f32, rounding: f32) -> i32 {
    let a = coef * q;
    ((a * a.sqrt()).sqrt() + rounding) as i32
}

#[inline]
fn av_log2(v: u32) -> i32 {
    31 - (v | 1).leading_zeros() as i32
}

pub(crate) fn find_max_val(group_len: usize, swb_size: usize, scaled: &[f32]) -> f32 {
    let mut maxval = 0.0f32;
    for w2 in 0..group_len {
        for i in 0..swb_size {
            let v = scaled[w2 * 128 + i];
            if v > maxval {
                maxval = v;
            }
        }
    }
    maxval
}

pub(crate) fn find_min_book(maxval: f32, sf: i32) -> i32 {
    let q34 = tabs().pow34sf[(POW_SF2_ZERO - sf + SCALE_ONE_POS - SCALE_DIV_512) as usize];
    let qmaxval = (maxval * q34 + C_QUANT) as i32;
    if qmaxval as usize >= AAC_MAXVAL_CB.len() { 11 } else { AAC_MAXVAL_CB[qmaxval as usize] as i32 }
}

/// coef2minsf
pub(crate) fn coef2minsf(coef: f32) -> i32 {
    let v = coef.log2() * 4.0 - 69.0 + SCALE_ONE_POS as f32 - SCALE_DIV_512 as f32;
    (v as i32).clamp(0, 255)
}

/// quantize_and_encode_band_cost_template: cost (distortion * lambda + bits) of coding `inp`
/// with codebook `cb` at scalefactor `sf`, written to `pb` when given. Returns (cost, bits,
/// energy).
#[allow(clippy::too_many_arguments)]
pub(crate) fn quantize_and_encode_band_cost(
    mut pb: Option<&mut BitWriter>,
    inp: &[f32],
    scaled: Option<&[f32]>,
    size: usize,
    scale_idx: i32,
    cb: usize,
    lambda: f32,
    uplim: f32,
    rtz: bool,
) -> (f32, i32, f32) {
    let t = tabs();
    let (bt_zero, bt_unsigned, bt_pair, bt_esc, bt_noise_stereo) = match cb {
        0 => (true, false, false, false, false),
        1 | 2 => (false, false, false, false, false),
        3 | 4 => (false, true, false, false, false),
        5 | 6 => (false, false, true, false, false),
        7..=10 => (false, true, true, false, false),
        11 => (false, true, true, true, false),
        13..=15 => (false, false, false, false, true),
        _ => panic!("AAC: codebook 12 does not exist"),
    };
    let rounding = if bt_esc && rtz { ROUND_TO_ZERO } else { ROUND_STANDARD };
    let cb = if bt_esc { ESC_BT } else { cb };
    let q_idx = (POW_SF2_ZERO - scale_idx + SCALE_ONE_POS - SCALE_DIV_512) as usize;
    let q = t.pow2sf[q_idx];
    let q34 = t.pow34sf[q_idx];
    let iq = t.pow2sf[(POW_SF2_ZERO + scale_idx - SCALE_ONE_POS + SCALE_DIV_512) as usize];
    let clipped_escape = 165140.0f32 * iq;
    let mut cost = 0.0f32;
    let mut qenergy = 0.0f32;
    let dim = if bt_pair { 2 } else { 4 };
    let mut resbits = 0i32;

    if bt_zero || bt_noise_stereo {
        for &v in &inp[..size] {
            cost += v * v;
        }
        return (cost * lambda, 0, qenergy);
    }
    let mut sbuf = [0.0f32; 128];
    let scaled = match scaled {
        Some(s) => s,
        None => {
            abs_pow34(&mut sbuf[..size], &inp[..size]);
            &sbuf[..size]
        }
    };
    let maxval = AAC_CB_MAXVAL[cb] as i32;
    let mut qcoefs = [0i32; 128];
    for i in 0..size {
        let qc = scaled[i] * q34;
        let mut tmp = (qc + rounding).min(maxval as f32) as i32;
        if !bt_unsigned && inp[i] < 0.0 {
            tmp = -tmp;
        }
        qcoefs[i] = tmp;
    }
    let off = if bt_unsigned { 0 } else { maxval };
    let range = AAC_CB_RANGE[cb] as i32;
    let bits_tab = SPECTRAL_BITS[cb - 1];
    let codes_tab = SPECTRAL_CODES[cb - 1];
    let vecs = CODEBOOK_VECTORS[cb - 1];
    let mut i = 0;
    while i < size {
        let quants = &qcoefs[i..i + dim];
        let mut curidx = 0i32;
        for &qv in quants {
            curidx *= range;
            curidx += qv + off;
        }
        let curidx = curidx as usize;
        let mut curbits = bits_tab[curidx] as i32;
        let vec = &vecs[curidx * dim..curidx * dim + dim];
        let mut rd = 0.0f32;
        if bt_unsigned {
            for j in 0..dim {
                let tv = inp[i + j].abs();
                let quantized;
                if bt_esc && vec[j] == 64.0 {
                    if tv >= clipped_escape {
                        quantized = clipped_escape;
                        curbits += 21;
                    } else {
                        let c = quant(tv, q, rounding).clamp(0, 8191);
                        quantized = t.esc_pow43[c as usize] * iq;
                        curbits += av_log2(c as u32) * 2 - 4 + 1;
                    }
                } else {
                    quantized = vec[j] * iq;
                }
                let di = tv - quantized;
                if vec[j] != 0.0 {
                    curbits += 1;
                }
                qenergy += quantized * quantized;
                rd += di * di;
            }
        } else {
            for j in 0..dim {
                let quantized = vec[j] * iq;
                qenergy += quantized * quantized;
                rd += (inp[i + j] - quantized) * (inp[i + j] - quantized);
            }
        }
        cost += rd * lambda + curbits as f32;
        resbits += curbits;
        if cost >= uplim {
            return (uplim, resbits, qenergy);
        }
        if let Some(pb) = pb.as_deref_mut() {
            pb.put(bits_tab[curidx] as u32, codes_tab[curidx] as u32);
            if bt_unsigned {
                for j in 0..dim {
                    if vec[j] != 0.0 {
                        pb.put(1, (inp[i + j] < 0.0) as u32);
                    }
                }
            }
            if bt_esc {
                for j in 0..2 {
                    if vec[j] == 64.0 {
                        let coef = quant(inp[i + j].abs(), q, rounding).clamp(16, (1 << 13) - 1);
                        let len = av_log2(coef as u32) as u32;
                        pb.put(len - 4 + 1, (1u32 << (len - 4 + 1)) - 2);
                        pb.put_signed(len, coef);
                    }
                }
            }
        }
        i += dim;
    }
    (cost, resbits, qenergy)
}

/// quantize_and_encode_band: write one band's spectral data.
pub(crate) fn quantize_and_encode_band(
    pb: &mut BitWriter,
    inp: &[f32],
    size: usize,
    scale_idx: i32,
    cb: usize,
    lambda: f32,
    rtz: bool,
) {
    quantize_and_encode_band_cost(Some(pb), inp, None, size, scale_idx, cb, lambda, f32::INFINITY, rtz);
}

#[derive(Clone, Copy, Default)]
struct CacheEntry {
    rd: f32,
    energy: f32,
    bits: i32,
    cb: u8,
    rtz: u8,
    generation: u16,
}

/// The quantize_band_cost memo (AACQuantizeBandCostCacheEntry[256][128]).
pub(crate) struct QuantCache {
    generation: u16,
    entries: Vec<CacheEntry>,
}

impl QuantCache {
    pub(crate) fn new() -> QuantCache {
        QuantCache { generation: 0, entries: vec![CacheEntry::default(); 256 * 128] }
    }

    /// ff_quantize_band_cost_cache_init
    pub(crate) fn init(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        if self.generation == 0 {
            self.entries.fill(CacheEntry::default());
            self.generation = 1;
        }
    }

    /// quantize_band_cost_cached (lambda is not part of the key, as in FFmpeg). Returns
    /// (rd, bits, energy).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn cost(
        &mut self,
        w: usize,
        g: usize,
        inp: &[f32],
        scaled: &[f32],
        size: usize,
        scale_idx: i32,
        cb: i32,
        lambda: f32,
        uplim: f32,
        rtz: bool,
    ) -> (f32, i32, f32) {
        let e = &mut self.entries[scale_idx as usize * 128 + w * 16 + g];
        if e.generation != self.generation || e.cb as i32 != cb || (e.rtz != 0) != rtz {
            let (rd, bits, energy) =
                quantize_and_encode_band_cost(None, inp, Some(scaled), size, scale_idx, cb as usize, lambda, uplim, false);
            e.rd = rd;
            e.bits = bits;
            e.energy = energy;
            e.cb = cb as u8;
            e.rtz = rtz as u8;
            e.generation = self.generation;
        }
        (e.rd, e.bits, e.energy)
    }
}

/// codebook_trellis_rate: choose codebooks and section lengths for one window group and
/// write the section data.
pub(crate) fn codebook_trellis_rate(pb: &mut BitWriter, scoefs: &mut [f32; 1024], sce: &mut Sce, win: usize, group_len: usize) {
    #[derive(Clone, Copy, Default)]
    struct P {
        prev_idx: i32,
        cost: f32,
        run: i32,
    }
    let mut path = [[P::default(); CB_TOT_ALL]; 121];
    let max_sfb = sce.ics.max_sfb;
    let short = sce.ics.num_windows == 8;
    let run_bits: i32 = if sce.ics.num_windows == 1 { 5 } else { 3 };
    let run_esc = (1 << run_bits) - 1;
    let rvb: &[u8] = if short { &RUN_VALUE_BITS_SHORT } else { &RUN_VALUE_BITS_LONG };
    let mut next_minbits = f32::INFINITY;
    let mut next_mincb = 0usize;

    abs_pow34(&mut scoefs[..], &sce.coeffs);
    let mut start = win * 128;
    for cb in 0..CB_TOT_ALL {
        path[0][cb] = P { prev_idx: -1, cost: (run_bits + 4) as f32, run: 0 };
    }
    for swb in 0..max_sfb {
        let size = sce.ics.swb_sizes[swb] as usize;
        if sce.zeroes[win * 16 + swb] != 0 {
            let mut cost_stay_here = path[swb][0].cost;
            let cost_get_here = next_minbits + run_bits as f32 + 4.0;
            let run = path[swb][0].run as usize;
            if rvb.get(run).copied() != rvb.get(run + 1).copied() {
                cost_stay_here += run_bits as f32;
            }
            if cost_get_here < cost_stay_here {
                path[swb + 1][0] = P { prev_idx: next_mincb as i32, cost: cost_get_here, run: 1 };
            } else {
                path[swb + 1][0] = P { prev_idx: 0, cost: cost_stay_here, run: path[swb][0].run + 1 };
            }
            next_minbits = path[swb + 1][0].cost;
            next_mincb = 0;
            for cb in 1..CB_TOT_ALL {
                path[swb + 1][cb] = P { prev_idx: -1, cost: 61450.0, run: 0 };
            }
        } else {
            let minbits = next_minbits;
            let mincb = next_mincb;
            let bt = sce.band_type[win * 16 + swb];
            let startcb = AAC_CB_IN_MAP[bt as usize] as usize;
            next_minbits = f32::INFINITY;
            next_mincb = 0;
            for cb in 0..startcb {
                path[swb + 1][cb] = P { prev_idx: -1, cost: 61450.0, run: 0 };
            }
            for cb in startcb..CB_TOT_ALL {
                if cb >= 12 && bt != AAC_CB_OUT_MAP[cb] {
                    path[swb + 1][cb] = P { prev_idx: -1, cost: 61450.0, run: 0 };
                    continue;
                }
                let mut bits = 0.0f32;
                for w in 0..group_len {
                    let off = start + w * 128;
                    let (_, b, _) = quantize_and_encode_band_cost(
                        None,
                        &sce.coeffs[off..off + size],
                        Some(&scoefs[off..off + size]),
                        size,
                        sce.sf_idx[win * 16 + swb],
                        AAC_CB_OUT_MAP[cb] as usize,
                        0.0,
                        f32::INFINITY,
                        false,
                    );
                    bits += b as f32;
                }
                let mut cost_stay_here = path[swb][cb].cost + bits;
                let cost_get_here = minbits + bits + run_bits as f32 + 4.0;
                let run = path[swb][cb].run as usize;
                if rvb.get(run).copied() != rvb.get(run + 1).copied() {
                    cost_stay_here += run_bits as f32;
                }
                if cost_get_here < cost_stay_here {
                    path[swb + 1][cb] = P { prev_idx: mincb as i32, cost: cost_get_here, run: 1 };
                } else {
                    path[swb + 1][cb] = P { prev_idx: cb as i32, cost: cost_stay_here, run: path[swb][cb].run + 1 };
                }
                if path[swb + 1][cb].cost < next_minbits {
                    next_minbits = path[swb + 1][cb].cost;
                    next_mincb = cb;
                }
            }
        }
        start += sce.ics.swb_sizes[swb] as usize;
    }

    let mut stackrun = [0i32; 120];
    let mut stackcb = [0usize; 120];
    let mut stack_len = 0;
    let mut idx = 0usize;
    for cb in 1..CB_TOT_ALL {
        if path[max_sfb][cb].cost < path[max_sfb][idx].cost {
            idx = cb;
        }
    }
    let mut ppos = max_sfb as i32;
    while ppos > 0 {
        let cb = idx;
        let run = path[ppos as usize][cb].run;
        stackrun[stack_len] = run;
        stackcb[stack_len] = cb;
        idx = path[(ppos - run + 1) as usize][cb].prev_idx.max(0) as usize;
        ppos -= run;
        stack_len += 1;
    }
    let mut start = 0usize;
    for i in (0..stack_len).rev() {
        let cb = AAC_CB_OUT_MAP[stackcb[i]];
        pb.put(4, cb as u32);
        let mut count = stackrun[i];
        for _ in 0..count {
            sce.zeroes[win * 16 + start] = (cb == 0) as u8;
            sce.band_type[win * 16 + start] = cb;
            start += 1;
        }
        while count >= run_esc {
            pb.put(run_bits as u32, run_esc as u32);
            count -= run_esc;
        }
        pb.put(run_bits as u32, count as u32);
    }
}

/// set_special_band_scalefactors: intensity and noise band scalefactors.
pub(crate) fn set_special_band_scalefactors(sce: &mut Sce) {
    let mut prevscaler_n = -255;
    let mut prevscaler_i = 0;
    let mut bands = 0;
    let mut w = 0;
    while w < sce.ics.num_windows {
        for g in 0..sce.ics.num_swb {
            let b = w * 16 + g;
            if sce.zeroes[b] != 0 {
                continue;
            }
            if sce.band_type[b] == INTENSITY_BT || sce.band_type[b] == INTENSITY_BT2 {
                sce.sf_idx[b] = ((sce.is_ener[b].log2() * 2.0).round() as i32).clamp(-155, 100);
                bands += 1;
            } else if sce.band_type[b] == NOISE_BT {
                sce.sf_idx[b] = ((3.0 + (sce.pns_ener[b].log2() * 2.0).ceil()) as i32).clamp(-100, 155);
                if prevscaler_n == -255 {
                    prevscaler_n = sce.sf_idx[b];
                }
                bands += 1;
            }
        }
        w += sce.ics.group_len[w] as usize;
    }
    if bands == 0 {
        return;
    }
    let mut w = 0;
    while w < sce.ics.num_windows {
        for g in 0..sce.ics.num_swb {
            let b = w * 16 + g;
            if sce.zeroes[b] != 0 {
                continue;
            }
            if sce.band_type[b] == INTENSITY_BT || sce.band_type[b] == INTENSITY_BT2 {
                prevscaler_i = sce.sf_idx[b].clamp(prevscaler_i - SCALE_MAX_DIFF, prevscaler_i + SCALE_MAX_DIFF);
                sce.sf_idx[b] = prevscaler_i;
            } else if sce.band_type[b] == NOISE_BT {
                prevscaler_n = sce.sf_idx[b].clamp(prevscaler_n - SCALE_MAX_DIFF, prevscaler_n + SCALE_MAX_DIFF);
                sce.sf_idx[b] = prevscaler_n;
            }
        }
        w += sce.ics.group_len[w] as usize;
    }
}

const NOISE_SPREAD_THRESHOLD: f32 = 0.9;
const NOISE_LOW_LIMIT: f32 = 4000.0;

/// mark_pns: flag noise-like bands as PNS candidates.
pub(crate) fn mark_pns(s: &Ctx, sce: &mut Sce) {
    let wlen = 1024 / sce.ics.num_windows as i32;
    let lambda = s.lambda;
    let freq_mult = s.sample_rate as f32 * 0.5 / wlen as f32;
    let spread_threshold = (NOISE_SPREAD_THRESHOLD * (lambda / 100.0).max(0.5)).min(0.75);
    let pns_transient_energy_r = (lambda / 140.0).min(0.7);
    let cutoff = s.bandwidth * 2 * wlen / s.sample_rate;
    let bands = &s.psy.ch[s.cur_channel].psy_bands;

    sce.band_alt = sce.band_type;
    let mut w = 0;
    while w < sce.ics.num_windows {
        for g in 0..sce.ics.num_swb {
            let mut sfb_energy = 0.0f32;
            let mut threshold = 0.0f32;
            let mut spread = 2.0f32;
            let mut min_energy = -1.0f32;
            let mut max_energy = 0.0f32;
            let start = sce.ics.swb_offset[g] as i32;
            let freq = start as f32 * freq_mult;
            let freq_boost = (0.88 * freq / NOISE_LOW_LIMIT).max(1.0);
            if freq < NOISE_LOW_LIMIT || start >= cutoff {
                sce.can_pns[w * 16 + g] = 0;
                continue;
            }
            for w2 in 0..sce.ics.group_len[w] as usize {
                let band = &bands[(w + w2) * 16 + g];
                sfb_energy += band.energy;
                spread = spread.min(band.spread);
                threshold += band.threshold;
                if w2 == 0 {
                    min_energy = band.energy;
                    max_energy = band.energy;
                } else {
                    min_energy = min_energy.min(band.energy);
                    max_energy = max_energy.max(band.energy);
                }
            }
            sce.pns_ener[w * 16 + g] = sfb_energy;
            let near = sfb_energy < 2.0 * threshold && sfb_energy > threshold * 0.25;
            sce.can_pns[w * 16 + g] = if near {
                (spread >= spread_threshold && min_energy >= 0.2 * max_energy) as u8
            } else if sfb_energy < threshold * (1.5 / freq_boost).sqrt()
                || spread < spread_threshold
                || min_energy < pns_transient_energy_r * max_energy
            {
                0
            } else {
                1
            };
        }
        w += sce.ics.group_len[w] as usize;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pow_tables_match_pow() {
        let t = tabs();
        for i in [0usize, 100, 200, 300, 427] {
            let p2 = 2f64.powf((i as f64 - 200.0) / 4.0);
            assert!(((t.pow2sf[i] as f64 - p2) / p2).abs() < 1e-6);
            let p34 = p2.powf(0.75);
            assert!(((t.pow34sf[i] as f64 - p34) / p34).abs() < 1e-6);
        }
    }
}
