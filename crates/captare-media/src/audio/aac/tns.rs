//! Temporal noise shaping: filter search, filtering and bitstream syntax.
//!
//! Follows FFmpeg n9.1 libavcodec/aacenc_tns.c, libavcodec/lpc.c (ff_lpc_calc_ref_coefs_f),
//! libavcodec/lpc_functions.h (compute_ref_coefs, compute_lpc_coefs) and
//! libavcodec/x86/lpc_init.c (the SSE2 autocorrelation FFmpeg runs on x86, whose summation
//! order is reproduced here). Rust port of FFmpeg (LGPL-2.1-or-later), see NOTICE.

use super::bits::BitWriter;
use super::coder::{TNS_MIN_SFB_LONG, TNS_MIN_SFB_SHORT};
use super::tables::TNS_TMP2_MAP;
use super::{Ctx, EIGHT_SHORT_SEQUENCE, LONG_START_SEQUENCE, LONG_STOP_SEQUENCE, NOISE_BT, Sce, TNS_MAX_ORDER};

const TNS_PREDGAIN_GATE: f32 = 1.4;
const TNS_PG_C1_LONG: f32 = 1.4;
const TNS_PG_C1_SHORT: f32 = 3.2;
const TNS_PG_CLAMP: f32 = 6.0;
const TNS_WEIGHT_FLOOR: f32 = 0.01;
const MAX_LPC_ORDER: usize = 32;
/// Zero padding in front of the windowed samples (FFALIGN(TNS_MAX_ORDER, 4)).
const PAD: usize = 20;

/// LPCContext: the windowed-sample scratch.
pub(crate) struct Lpc {
    buf: Vec<f64>,
}

impl Lpc {
    pub(crate) fn new(blocksize: usize) -> Lpc {
        Lpc { buf: vec![0.0; blocksize + 2 + PAD + 2] }
    }

    /// ff_lpc_calc_ref_coefs_f: reflection coefficients of `samples`; returns the prediction
    /// gain (signal / average error) or NaN.
    fn calc_ref_coefs(&mut self, samples: &[f32], order: usize, refl: &mut [f64; MAX_LPC_ORDER], apply_window: bool) -> f64 {
        let len = samples.len();
        let a = 0.5f32 as f64;
        let b = 1.0 - a;
        let ws = &mut self.buf[PAD..];
        for i in 0..=len / 2 {
            let weight = if apply_window {
                a - b * ((2.0 * std::f64::consts::PI * i as f64) / (len - 1) as f64).cos()
            } else {
                1.0
            };
            ws[i] = weight * samples[i] as f64;
            ws[len - 1 - i] = weight * samples[len - 1 - i] as f64;
        }
        // the SSE2 loop reads whole pairs; len is always even here
        ws[len] = 0.0;
        let mut autoc = [0.0f64; MAX_LPC_ORDER + 1];
        autocorr_sse2(&self.buf, PAD, len, order, &mut autoc);
        let signal = autoc[0];
        let mut error = [0.0f64; MAX_LPC_ORDER + 1];
        compute_ref_coefs(&autoc, order, refl, &mut error);
        let mut avg_err = 0.0f64;
        for e in &error[..order] {
            avg_err = (avg_err + e) / 2.0;
        }
        if avg_err != 0.0 { signal / avg_err } else { f64::NAN }
    }
}

/// lpc_compute_autocorr_sse2: lags 0..=lag; each lag sums even and odd positions in two
/// lanes (the even lane starting at 1.0) over the whole block, reading zeros before it.
fn autocorr_sse2(buf: &[f64], base: usize, len: usize, lag: usize, autoc: &mut [f64]) {
    let at = |k: isize| -> f64 { buf[(base as isize + k) as usize] };
    let lane_sum = |l: usize| -> f64 {
        let mut s0 = 1.0f64;
        let mut s1 = 0.0f64;
        let mut k = 0isize;
        while (k as usize) < len {
            s0 += at(k) * at(k - l as isize);
            s1 += at(k + 1) * at(k + 1 - l as isize);
            k += 2;
        }
        s0 + s1
    };
    let mut j = 0;
    while j < lag {
        if j + 2 == lag {
            autoc[j] = lane_sum(j);
            autoc[j + 1] = lane_sum(j + 1);
            autoc[j + 2] = lane_sum(j + 2);
        } else {
            autoc[j] = lane_sum(j);
            autoc[j + 1] = lane_sum(j + 1);
        }
        j += 2;
    }
}

fn compute_ref_coefs(autoc: &[f64], max_order: usize, refl: &mut [f64], error: &mut [f64]) {
    let mut gen0 = [0.0f64; MAX_LPC_ORDER];
    let mut gen1 = [0.0f64; MAX_LPC_ORDER];
    for i in 0..max_order {
        gen0[i] = autoc[i + 1];
        gen1[i] = autoc[i + 1];
    }
    let mut err = autoc[0];
    refl[0] = -gen1[0] / if err != 0.0 { err } else { 1.0 };
    err += gen1[0] * refl[0];
    error[0] = err;
    for i in 1..max_order {
        for j in 0..max_order - i {
            gen1[j] = gen1[j + 1] + refl[i - 1] * gen0[j];
            gen0[j] = gen1[j + 1] * refl[i - 1] + gen0[j];
        }
        refl[i] = -gen1[0] / if err != 0.0 { err } else { 1.0 };
        err += gen1[0] * refl[i];
        error[i] = err;
    }
}

/// compute_lpc_coefs (float, not normalized): direct-form LPC from reflection coefficients.
fn compute_lpc_coefs(coef: &[f32], order: usize, lpc: &mut [f32]) {
    for i in 0..order {
        let r = -coef[i];
        lpc[i] = r;
        for j in 0..(i + 1) >> 1 {
            let f = lpc[j];
            let b = lpc[i - 1 - j];
            lpc[j] = f + r * b;
            lpc[i - 1 - j] = b + r * f;
        }
    }
}

fn compress_coeffs(coef: &mut [i32], order: usize, c_bits: bool) -> bool {
    let low_idx = if c_bits { 4 } else { 2 };
    let shift_val = if c_bits { 8 } else { 4 };
    let high_idx = if c_bits { 11 } else { 5 };
    if coef[..order].iter().any(|&c| c >= low_idx && c <= high_idx) {
        return false;
    }
    for c in &mut coef[..order] {
        if *c > high_idx {
            *c -= shift_val;
        }
    }
    true
}

/// ff_aac_encode_tns_info
pub(crate) fn encode_tns_info(pb: &mut BitWriter, sce: &mut Sce) {
    if !sce.tns.present {
        return;
    }
    let is8 = sce.ics.window_sequence[0] == EIGHT_SHORT_SEQUENCE;
    let is8u = is8 as u32;
    let c_bits = true;
    let tns = &mut sce.tns;
    for i in 0..sce.ics.num_windows {
        pb.put(2 - is8u, tns.n_filt[i] as u32);
        if tns.n_filt[i] == 0 {
            continue;
        }
        pb.put(1, c_bits as u32);
        for filt in 0..tns.n_filt[i] as usize {
            pb.put(6 - 2 * is8u, tns.length[i][filt] as u32);
            pb.put(5 - 2 * is8u, tns.order[i][filt] as u32);
            if tns.order[i][filt] == 0 {
                continue;
            }
            pb.put(1, tns.direction[i][filt] as u32);
            let order = tns.order[i][filt] as usize;
            let coef_compress = compress_coeffs(&mut tns.coef_idx[i][filt], order, c_bits);
            pb.put(1, coef_compress as u32);
            let coef_len = c_bits as u32 + 3 - coef_compress as u32;
            for w in 0..order {
                pb.put(coef_len, tns.coef_idx[i][filt][w] as u32);
            }
        }
    }
}

fn tns_max_nonpns(sce: &Sce, mut mmm: usize) -> usize {
    let mut w = 0;
    while w < sce.ics.num_windows {
        for g in 0..mmm {
            if sce.band_type[w * 16 + g] == NOISE_BT {
                mmm = g;
                break;
            }
        }
        w += sce.ics.group_len[w] as usize;
    }
    mmm
}

/// ff_aac_apply_tns: filter the coefficients with the chosen TNS filters.
pub(crate) fn apply_tns(sce: &mut Sce) {
    let ics = &sce.ics;
    let tns = &sce.tns;
    let mmm = tns_max_nonpns(sce, ics.tns_max_bands.min(ics.max_sfb));
    let mut lpc = [0.0f32; TNS_MAX_ORDER];
    let hist = sce.coeffs;
    for w in 0..ics.num_windows {
        let mut bottom = ics.num_swb as i32;
        for filt in 0..tns.n_filt[w] as usize {
            let top = bottom;
            bottom = 0.max(top - tns.length[w][filt]);
            let order = tns.order[w][filt] as usize;
            if order == 0 {
                continue;
            }
            compute_lpc_coefs(&tns.coef[w][filt], order, &mut lpc);
            let b0 = (bottom as usize).min(mmm);
            let e0 = (top as usize).min(mmm);
            let mut start = ics.swb_offset[b0] as isize;
            let end = ics.swb_offset[e0] as isize;
            let size = end - start;
            if size <= 0 {
                continue;
            }
            let inc: isize;
            if tns.direction[w][filt] != 0 {
                inc = -1;
                start = end - 1;
            } else {
                inc = 1;
            }
            start += w as isize * 128;
            for m in 0..size {
                for i in 1..=(m as usize).min(order) {
                    sce.coeffs[start as usize] += lpc[i - 1] * hist[(start - i as isize * inc) as usize];
                }
                start += inc;
            }
        }
    }
}

fn quant_array_idx(val: f32, arr: &[f32]) -> usize {
    let mut index = 0;
    let mut quant_min_err = f32::INFINITY;
    for (i, &a) in arr.iter().enumerate() {
        let error = (val - a) * (val - a);
        if error < quant_min_err {
            quant_min_err = error;
            index = i;
        }
    }
    index
}

fn quantize_coefs(coef: &[f64], idx: &mut [i32], lpc: &mut [f32], order: usize) {
    let quant_arr = &TNS_TMP2_MAP[1][..16];
    for i in 0..order {
        let k = quant_array_idx(coef[i] as f32, quant_arr);
        idx[i] = k as i32;
        lpc[i] = quant_arr[k];
    }
}

/// Per-band weights X/sqrt(thr) of one window over bands [g_lo, g_hi).
fn weighted(sce: &Sce, s: &Ctx, w: usize, g_lo: usize, g_hi: usize, c_lo: usize, out: &mut [f32]) {
    let psy = &s.psy.ch[s.cur_channel].psy_bands;
    let off = &sce.ics.swb_offset;
    let rms_of = |g: usize| -> f32 {
        let s0 = off[g] as i32;
        let s1 = off[g + 1] as i32;
        (psy[w * 16 + g].threshold.max(0.0) / (s1 - s0).max(1) as f32).sqrt()
    };
    let mut maxrms = 0.0f32;
    for g in g_lo..g_hi {
        maxrms = maxrms.max(rms_of(g));
    }
    let floorrms = (maxrms * TNS_WEIGHT_FLOOR).max(1e-9);
    for g in g_lo..g_hi {
        let wgt = 1.0 / rms_of(g).max(floorrms);
        for k in off[g] as usize..off[g + 1] as usize {
            out[k - c_lo] = sce.coeffs[w * 128 + k] * wgt;
        }
    }
}

fn search_short_pooled(s: &mut Ctx, sce: &mut Sce) {
    let mmm = tns_max_nonpns(
        sce,
        sce.ics.tns_max_bands.min(if sce.ics.max_sfb != 0 { sce.ics.max_sfb } else { sce.ics.num_swb }),
    );
    let sfb_start = (TNS_MIN_SFB_SHORT[s.samplerate_index] as usize).min(mmm);
    let sfb_end = sce.ics.num_swb.min(mmm);
    let mut count = 0;
    sce.tns = Default::default();
    if sfb_end <= sfb_start {
        return;
    }
    let c_lo = sce.ics.swb_offset[sfb_start] as usize;
    let c_hi = sce.ics.swb_offset[sfb_end] as usize;
    let clen = c_hi - c_lo;
    let ord_g = 7usize;
    if clen <= 2 * ord_g {
        return;
    }
    let cur = s.cur_channel;
    let mut wh = 0;
    while wh < sce.ics.num_windows {
        let gl = sce.ics.group_len[wh] as usize;
        let mut coefs = [0.0f64; MAX_LPC_ORDER];
        let mut pooled = [0.0f32; 1024];
        let mut lpc_q = [0.0f32; TNS_MAX_ORDER];
        let mut ok = true;
        for w2 in 0..gl {
            weighted(sce, s, wh + w2, sfb_start, sfb_end, c_lo, &mut pooled[w2 * clen..]);
        }
        let gain = s.lpc.calc_ref_coefs(&pooled[..clen * gl], ord_g, &mut coefs, false) as f32;
        if !gain.is_finite() || gain < TNS_PREDGAIN_GATE || gain > TNS_PG_CLAMP {
            wh += gl;
            continue;
        }
        for c in &mut coefs[..ord_g] {
            *c = -*c;
        }
        {
            let tns = &mut sce.tns;
            quantize_coefs(&coefs, &mut tns.coef_idx[wh][0], &mut tns.coef[wh][0], ord_g);
            compute_lpc_coefs(&tns.coef[wh][0], ord_g, &mut lpc_q);
        }
        let mut gmin = f32::MAX;
        for w2 in 0..gl {
            let msrc = &pooled[w2 * clen..w2 * clen + clen];
            let mut orig_e = 0.0f32;
            let mut filt_e = 0.0f32;
            for m in 0..clen {
                let mut acc = msrc[m];
                for i in 1..=m.min(ord_g) {
                    acc += lpc_q[i - 1] * msrc[m - i];
                }
                orig_e += msrc[m] * msrc[m];
                filt_e += acc * acc;
            }
            gmin = gmin.min(orig_e / filt_e.max(1e-9));
        }
        {
            let in_run = s.nmr.prev_was_short != 0;
            let prev_on = s.nmr.tns8_prev[cur & 15] != 0;
            let bar = TNS_PG_C1_SHORT * if !in_run { 1.0 } else if prev_on { 0.5 } else { 1.8 };
            if gmin < bar {
                ok = false;
            }
        }
        if ok {
            let tns = &mut sce.tns;
            for w2 in 0..gl {
                let w = wh + w2;
                tns.n_filt[w] = 1;
                tns.length[w][0] = (sfb_end - sfb_start) as i32;
                tns.order[w][0] = ord_g as i32;
                tns.direction[w][0] = 0;
                if w2 != 0 {
                    tns.coef_idx[w][0] = tns.coef_idx[wh][0];
                    tns.coef[w][0] = tns.coef[wh][0];
                }
                count += 1;
            }
        }
        wh += gl;
    }
    sce.tns.present = count != 0;
    s.nmr.tns8_prev[cur & 15] = (count != 0) as u8;
}

/// ff_aac_search_for_tns
pub(crate) fn search_for_tns(s: &mut Ctx, sce: &mut Sce) {
    let mmm = tns_max_nonpns(sce, sce.ics.tns_max_bands.min(sce.ics.max_sfb));
    let is8 = sce.ics.window_sequence[0] == EIGHT_SHORT_SEQUENCE;
    let min_sfb = if is8 { TNS_MIN_SFB_SHORT[s.samplerate_index] } else { TNS_MIN_SFB_LONG[s.samplerate_index] };
    let sfb_start = (min_sfb as usize).min(mmm);
    let sfb_end = sce.ics.num_swb.min(mmm);
    let order = if is8 { 7 } else { 12 };
    let slant = if sce.ics.window_sequence[0] == LONG_STOP_SEQUENCE {
        1
    } else if sce.ics.window_sequence[0] == LONG_START_SEQUENCE {
        0
    } else {
        2
    };
    let sfb_len = sfb_end as i32 - sfb_start as i32;
    let coef_len = sce.ics.swb_offset[sfb_end] as i32 - sce.ics.swb_offset[sfb_start] as i32;
    let n_filt = if is8 {
        1
    } else if order != TNS_MAX_ORDER {
        2
    } else {
        3
    };
    let ord_g = order / n_filt;
    let c1 = if is8 { TNS_PG_C1_SHORT } else { TNS_PG_C1_LONG };
    let mut count = 0;

    if coef_len <= 0 || sfb_len <= 0 {
        sce.tns.present = false;
        return;
    }
    if is8 {
        search_short_pooled(s, sce);
        return;
    }
    let tlen = 2048;
    for w in 0..sce.ics.num_windows {
        let mut any = false;
        let tw = &sce.ret_buf[w * tlen..w * tlen + tlen];
        let mut e_early = 0.0f32;
        let mut e_late = 0.0f32;
        for &v in &tw[..tlen / 2] {
            e_early += v * v;
        }
        for &v in &tw[tlen / 2..] {
            e_late += v * v;
        }
        let tdir = (e_early > e_late) as i32;
        let mut top_sfb = sce.ics.num_swb as i32;
        for filt in 0..n_filt {
            let mut coefs = [0.0f64; MAX_LPC_ORDER];
            let mut wspec = [0.0f32; 1024];
            let mut tmp = [0.0f32; 1024];
            let mut lpc_q = [0.0f32; TNS_MAX_ORDER];
            let len_sfb = if filt == n_filt - 1 { sfb_len - filt as i32 * (sfb_len / n_filt as i32) } else { sfb_len / n_filt as i32 };
            let bot_sfb = 0.max(top_sfb - len_sfb);
            let g_lo = (bot_sfb as usize).min(mmm);
            let g_hi = (top_sfb as usize).min(mmm);
            let c_lo = sce.ics.swb_offset[g_lo] as usize;
            let c_hi = sce.ics.swb_offset[g_hi] as usize;
            let clen = c_hi as i32 - c_lo as i32;
            let dir = if slant != 2 { slant } else { tdir };
            sce.tns.length[w][filt] = len_sfb;
            sce.tns.order[w][filt] = 0;
            top_sfb = bot_sfb;
            if clen <= 2 * ord_g as i32 {
                continue;
            }
            let clen = clen as usize;
            weighted(sce, s, w, g_lo, g_hi, c_lo, &mut wspec);
            let gain = s.lpc.calc_ref_coefs(&wspec[..clen], ord_g, &mut coefs, !is8) as f32;
            if !gain.is_finite() || gain < TNS_PREDGAIN_GATE || gain > TNS_PG_CLAMP {
                continue;
            }
            for c in &mut coefs[..ord_g] {
                *c = -*c;
            }
            quantize_coefs(&coefs, &mut sce.tns.coef_idx[w][filt], &mut sce.tns.coef[w][filt], ord_g);
            compute_lpc_coefs(&sce.tns.coef[w][filt], ord_g, &mut lpc_q);
            let inc: isize = if dir != 0 { -1 } else { 1 };
            let st: isize = if dir != 0 { clen as isize - 1 } else { 0 };
            for m in 0..clen {
                let idx = st + m as isize * inc;
                let mut acc = wspec[idx as usize];
                for i in 1..=m.min(ord_g) {
                    acc += lpc_q[i - 1] * wspec[(idx - i as isize * inc) as usize];
                }
                tmp[idx as usize] = acc;
            }
            let mut orig_e = 0.0f32;
            let mut filt_e = 0.0f32;
            for m in 0..clen {
                orig_e += wspec[m] * wspec[m];
                filt_e += tmp[m] * tmp[m];
            }
            filt_e = filt_e.max(1e-9);
            if orig_e < c1 * filt_e {
                continue;
            }
            sce.tns.order[w][filt] = ord_g as i32;
            sce.tns.direction[w][filt] = dir;
            any = true;
        }
        sce.tns.n_filt[w] = if any { n_filt as i32 } else { 0 };
        if any {
            count += 1;
        }
    }
    sce.tns.present = count != 0;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn autocorr_matches_plain_sum() {
        let len = 40;
        let mut buf = vec![0.0f64; len + PAD + 4];
        for i in 0..len {
            buf[PAD + i] = ((i * 37 % 11) as f64 - 5.0) / 3.0;
        }
        for lag in [6usize, 7] {
            let mut a = [0.0f64; 33];
            autocorr_sse2(&buf, PAD, len, lag, &mut a);
            for l in 0..=lag {
                let mut s = 1.0;
                for i in l..len {
                    s += buf[PAD + i] * buf[PAD + i - l];
                }
                assert!((a[l] - s).abs() < 1e-9, "lag {l}: {} vs {s}", a[l]);
            }
        }
    }
}
