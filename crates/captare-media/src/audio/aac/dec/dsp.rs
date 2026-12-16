//! The decoder's signal processing: M/S and intensity stereo, TNS, AAC Main prediction, LTP,
//! channel coupling, IMDCT with windowing and overlap, and the plain-C float_dsp kernels they
//! use, each with FFmpeg's order of float operations.
//!
//! Follows FFmpeg n9.1 libavcodec/aac/aacdec_dsp_template.c (apply_mid_side_stereo,
//! apply_intensity_stereo, apply_tns, windowing_and_mdct_ltp, apply_ltp, update_ltp,
//! imdct_and_windowing, imdct_and_windowing_960, apply_prediction, reset_all_predictors, reset_predictor_group),
//! libavcodec/aac/aacdec_float_prediction.h (flt16_round, flt16_even, flt16_trunc, predict,
//! reset_predict_state), libavcodec/aac/aacdec_float_coupling.h (apply_dependent_coupling,
//! apply_independent_coupling), libavcodec/lpc_functions.h (compute_lpc_coefs, float) and
//! libavutil/float_dsp.c / float_scalarproduct.c (the C versions of vector_fmul,
//! vector_fmac_scalar, vector_fmul_scalar, vector_fmul_window, vector_fmul_reverse,
//! butterflies_float, scalarproduct_float).
//! Rust port of FFmpeg (LGPL-2.1-or-later), see NOTICE.

use super::ics::{EIGHT_SHORT_SEQUENCE, INTENSITY_BT, INTENSITY_BT2, LONG_START_SEQUENCE, LONG_STOP_SEQUENCE, NOISE_BT, ONLY_LONG_SEQUENCE, ZERO_BT};
use super::tables::{PRED_SFB_MAX, tables};
use super::tx::Mdct;
use super::{ChannelElement, MAX_LTP_LONG_SFB, MAX_PREDICTORS, PredictorState, Sce, TNS_MAX_ORDER};

// ---- float_dsp (C versions) ----

/// `ff_scalarproduct_float_c`.
pub(super) fn scalarproduct_float(v1: &[f32], v2: &[f32]) -> f32 {
    let mut p = 0.0f32;
    for i in 0..v1.len() {
        p += v1[i] * v2[i];
    }
    p
}

/// `vector_fmul_scalar_c` with dst == src.
pub(super) fn vector_fmul_scalar_inplace(v: &mut [f32], mul: f32) {
    for x in v {
        *x *= mul;
    }
}

/// `vector_fmul_c` with dst == src0.
fn vector_fmul_inplace(v: &mut [f32], src1: &[f32]) {
    for i in 0..v.len() {
        v[i] *= src1[i];
    }
}

/// `vector_fmul_reverse_c` with dst == src0: dst[i] = src0[i] * src1[len - 1 - i].
fn vector_fmul_reverse_inplace(v: &mut [f32], src1: &[f32]) {
    let len = v.len();
    for i in 0..len {
        v[i] *= src1[len - 1 - i];
    }
}

/// `vector_fmul_reverse_c` into a separate destination.
fn vector_fmul_reverse(dst: &mut [f32], src0: &[f32], src1: &[f32]) {
    let len = dst.len();
    for i in 0..len {
        dst[i] = src0[i] * src1[len - 1 - i];
    }
}

/// `vector_fmac_scalar_c`.
fn vector_fmac_scalar(dst: &mut [f32], src: &[f32], mul: f32) {
    for i in 0..dst.len() {
        dst[i] += src[i] * mul;
    }
}

/// `vector_fmul_window_c`: dst[0 .. 2 len] from src0[0 .. len], src1[0 .. len], win[0 .. 2 len].
pub(in crate::audio) fn vector_fmul_window(dst: &mut [f32], src0: &[f32], src1: &[f32], win: &[f32], len: usize) {
    for k in 0..len {
        // i = k - len (negative offsets from the middle), j = len - 1 - k
        let i = k;
        let j = len - 1 - k;
        let s0 = src0[i];
        let s1 = src1[j];
        let wi = win[i];
        let wj = win[len + j];
        dst[i] = s0 * wj - s1 * wi;
        dst[len + j] = s0 * wi + s1 * wj;
    }
}

/// `butterflies_float_c` on v1[a..a+len], v2[b..b+len].
fn butterflies(v1: &mut [f32], v2: &mut [f32]) {
    for i in 0..v1.len() {
        let t = v1[i] - v2[i];
        v1[i] += v2[i];
        v2[i] = t;
    }
}

// ---- stereo ----

/// `apply_mid_side_stereo`.
pub(super) fn apply_mid_side_stereo(cpe: &mut ChannelElement) {
    let ics = cpe.ch[0].ics.clone();
    let offsets = ics.swb_offset;
    let max_sfb_ste = cpe.max_sfb_ste as usize;
    let [c0, c1] = &mut cpe.ch;
    let mut base = 0usize;
    for g in 0..ics.num_window_groups {
        for sfb in 0..max_sfb_ste {
            let idx = g * max_sfb_ste + sfb;
            if cpe.ms_mask[idx] != 0 && c0.band_type[idx] < NOISE_BT && c1.band_type[idx] < NOISE_BT {
                let (a, b) = (offsets[sfb] as usize, offsets[sfb + 1] as usize);
                for group in 0..ics.group_len[g] as usize {
                    let o = base + group * 128;
                    butterflies(&mut c0.coeffs[o + a..o + b], &mut c1.coeffs[o + a..o + b]);
                }
            }
        }
        base += ics.group_len[g] as usize * 128;
    }
}

/// `apply_intensity_stereo`.
pub(super) fn apply_intensity_stereo(cpe: &mut ChannelElement, ms_present: bool) {
    let ics = cpe.ch[1].ics.clone();
    let offsets = ics.swb_offset;
    let max_sfb = ics.max_sfb as usize;
    let [c0, c1] = &mut cpe.ch;
    let mut base = 0usize;
    for g in 0..ics.num_window_groups {
        for sfb in 0..max_sfb {
            let idx = g * max_sfb + sfb;
            let bt = c1.band_type[idx];
            if bt == INTENSITY_BT || bt == INTENSITY_BT2 {
                let mut c = -1 + 2 * (bt as i32 - 14);
                if ms_present {
                    c *= 1 - 2 * cpe.ms_mask[idx] as i32;
                }
                let scale = c as f32 * c1.sf[idx];
                let (a, b) = (offsets[sfb] as usize, offsets[sfb + 1] as usize);
                for group in 0..ics.group_len[g] as usize {
                    let o = base + group * 128;
                    for k in o + a..o + b {
                        c1.coeffs[k] = c0.coeffs[k] * scale;
                    }
                }
            }
        }
        base += ics.group_len[g] as usize * 128;
    }
}

// ---- TNS ----

/// `compute_lpc_coefs(coefs, 0, order, lpc, 0, 0, 0, NULL)` (float): reflection
/// coefficients to the direct-form filter.
fn compute_lpc_coefs(autoc: &[f32], order: usize, lpc: &mut [f32; TNS_MAX_ORDER]) {
    for i in 0..order {
        let r = -autoc[i];
        lpc[i] = r;
        for j in 0..(i + 1) >> 1 {
            let f = lpc[j];
            let b = lpc[i - 1 - j];
            lpc[j] = f + r * b;
            lpc[i - 1 - j] = b + r * f;
        }
    }
}

/// `apply_tns`: `decode` runs the all-pole (synthesis) filter, else the moving-average one
/// (used by LTP).
pub(super) fn apply_tns(coef: &mut [f32], sce: &Sce, decode: bool) {
    let ics = &sce.ics;
    let tns = &sce.tns;
    let mmm = ics.tns_max_bands.min(ics.max_sfb as usize);
    if mmm == 0 {
        return;
    }
    let mut lpc = [0.0f32; TNS_MAX_ORDER];
    let mut tmp = [0.0f32; TNS_MAX_ORDER + 1];
    for w in 0..ics.num_windows {
        let mut bottom = ics.num_swb as i32;
        for filt in 0..tns.n_filt[w] {
            let top = bottom;
            bottom = (top - tns.length[w][filt]).max(0);
            let order = tns.order[w][filt];
            if order == 0 {
                continue;
            }
            compute_lpc_coefs(&tns.coef[w][filt], order, &mut lpc);
            let mut start = ics.swb_offset[(bottom as usize).min(mmm)] as isize;
            let end = ics.swb_offset[(top as usize).min(mmm)] as isize;
            let size = end - start;
            if size <= 0 {
                continue;
            }
            let inc: isize = if tns.direction[w][filt] {
                start = end - 1;
                -1
            } else {
                1
            };
            start += w as isize * 128;
            if decode {
                for m in 0..size as usize {
                    for i in 1..=m.min(order) {
                        let s = start as usize;
                        coef[s] -= coef[(start - i as isize * inc) as usize] * lpc[i - 1];
                    }
                    start += inc;
                }
            } else {
                for m in 0..size as usize {
                    let s = start as usize;
                    tmp[0] = coef[s];
                    for i in 1..=m.min(order) {
                        coef[s] += tmp[i] * lpc[i - 1];
                    }
                    for i in (1..=order).rev() {
                        tmp[i] = tmp[i - 1];
                    }
                    start += inc;
                }
            }
        }
    }
}

// ---- AAC Main prediction ----

#[inline]
fn flt16_round(pf: f32) -> f32 {
    f32::from_bits(pf.to_bits().wrapping_add(0x0000_8000) & 0xFFFF_0000)
}

#[inline]
fn flt16_even(pf: f32) -> f32 {
    let i = pf.to_bits();
    // (tmp.i & 0x00010000U >> 16) is tmp.i & 1 in C
    f32::from_bits(i.wrapping_add(0x0000_7FFF).wrapping_add(i & 1) & 0xFFFF_0000)
}

#[inline]
fn flt16_trunc(pf: f32) -> f32 {
    f32::from_bits(pf.to_bits() & 0xFFFF_0000)
}

/// `predict`.
#[inline]
fn predict(ps: &mut PredictorState, coef: &mut f32, output_enable: bool) {
    let a: f32 = 0.953125; // 61.0 / 64
    let alpha: f32 = 0.90625; // 29.0 / 32
    let (r0, r1) = (ps.r0, ps.r1);
    let (cor0, cor1) = (ps.cor0, ps.cor1);
    let (var0, var1) = (ps.var0, ps.var1);

    let k1 = if var0 > 1.0 { cor0 * flt16_even(a / var0) } else { 0.0 };
    let k2 = if var1 > 1.0 { cor1 * flt16_even(a / var1) } else { 0.0 };

    let pv = flt16_round(k1 * r0 + k2 * r1);
    if output_enable {
        *coef += pv;
    }

    let e0 = *coef;
    let e1 = e0 - k1 * r0;

    ps.cor1 = flt16_trunc(alpha * cor1 + r1 * e1);
    ps.var1 = flt16_trunc(alpha * var1 + 0.5 * (r1 * r1 + e1 * e1));
    ps.cor0 = flt16_trunc(alpha * cor0 + r0 * e0);
    ps.var0 = flt16_trunc(alpha * var0 + 0.5 * (r0 * r0 + e0 * e0));

    ps.r1 = flt16_trunc(a * (r0 - k1 * e0));
    ps.r0 = flt16_trunc(a * e0);
}

const RESET: PredictorState = PredictorState { r0: 0.0, r1: 0.0, cor0: 0.0, cor1: 0.0, var0: 1.0, var1: 1.0 };

/// `apply_prediction`.
pub(super) fn apply_prediction(sampling_index: usize, sce: &mut Sce) {
    if !sce.ics.predictor_initialized {
        sce.predictor_state.fill(RESET);
        sce.ics.predictor_initialized = true;
    }
    if sce.ics.window_sequence[0] != EIGHT_SHORT_SEQUENCE {
        let offsets = sce.ics.swb_offset;
        for sfb in 0..PRED_SFB_MAX[sampling_index] as usize {
            let enable = sce.ics.predictor_present && sce.ics.prediction_used[sfb] != 0;
            for k in offsets[sfb] as usize..offsets[sfb + 1] as usize {
                predict(&mut sce.predictor_state[k], &mut sce.coeffs[k], enable);
            }
        }
        if sce.ics.predictor_reset_group != 0 {
            let mut i = sce.ics.predictor_reset_group as usize - 1;
            while i < MAX_PREDICTORS {
                sce.predictor_state[i] = RESET;
                i += 30;
            }
        }
    } else {
        sce.predictor_state.fill(RESET);
    }
}

// ---- LTP ----

/// The four windows of a channel: (long now, short now, long previous, short previous).
fn windows(sce: &Sce) -> (&'static [f32], &'static [f32], &'static [f32], &'static [f32]) {
    let t = tables();
    let ics = &sce.ics;
    let (l0, s0) = if ics.use_kb_window[0] != 0 { (&t.kbd_long_1024, &t.kbd_short_128) } else { (&t.sine_1024, &t.sine_128) };
    let (l1, s1) = if ics.use_kb_window[1] != 0 { (&t.kbd_long_1024, &t.kbd_short_128) } else { (&t.sine_1024, &t.sine_128) };
    (l0, s0, l1, s1)
}

/// `apply_ltp`: adds the prediction from the previous output to the spectrum. The channel's
/// output buffer (2048) holds the predicted time signal, `pred_freq` is the context's
/// `buf_mdct`.
pub(super) fn apply_ltp(mdct_ltp: &mut Mdct, sce: &mut Sce, pred_freq: &mut [f32]) {
    if sce.ics.window_sequence[0] == EIGHT_SHORT_SEQUENCE {
        return;
    }
    let ltp = sce.ics.ltp.clone();
    let (lwindow, swindow, lwindow_prev, swindow_prev) = windows(sce);
    let pred_time = &mut sce.ret_buf[..];
    let mut num_samples = 2048usize;
    if ltp.lag < 1024 {
        num_samples = (ltp.lag + 1024) as usize;
    }
    let lag = ltp.lag as usize;
    for i in 0..num_samples {
        pred_time[i] = sce.ltp_state[i + 2048 - lag] * ltp.coef;
    }
    pred_time[num_samples..2048].fill(0.0);

    // windowing_and_mdct_ltp
    if sce.ics.window_sequence[0] != LONG_STOP_SEQUENCE {
        vector_fmul_inplace(&mut pred_time[..1024], lwindow_prev);
    } else {
        pred_time[..448].fill(0.0);
        vector_fmul_inplace(&mut pred_time[448..576], swindow_prev);
    }
    if sce.ics.window_sequence[0] != LONG_START_SEQUENCE {
        vector_fmul_reverse_inplace(&mut pred_time[1024..2048], lwindow);
    } else {
        vector_fmul_reverse_inplace(&mut pred_time[1024 + 448..1024 + 576], swindow);
        pred_time[1024 + 576..2048].fill(0.0);
    }
    mdct_ltp.forward(pred_freq, pred_time);

    if sce.tns.present {
        apply_tns(pred_freq, sce, false);
    }

    let offsets = sce.ics.swb_offset;
    for sfb in 0..(sce.ics.max_sfb as usize).min(MAX_LTP_LONG_SFB) {
        if ltp.used[sfb] != 0 {
            for i in offsets[sfb] as usize..offsets[sfb + 1] as usize {
                sce.coeffs[i] += pred_freq[i];
            }
        }
    }
}

/// `update_ltp`: `buf_mdct` holds this channel's last IMDCT output.
pub(super) fn update_ltp(sce: &mut Sce, buf_mdct: &[f32]) {
    let (lwindow, swindow, _, _) = windows(sce);
    // saved_ltp is sce->coeffs
    let ws = sce.ics.window_sequence[0];
    if ws == EIGHT_SHORT_SEQUENCE {
        sce.coeffs[..512].copy_from_slice(&sce.saved[..512]);
        sce.coeffs[576..1024].fill(0.0);
        vector_fmul_reverse(&mut sce.coeffs[448..512], &buf_mdct[960..1024], &swindow[64..128]);
        for i in 0..64 {
            sce.coeffs[i + 512] = buf_mdct[1023 - i] * swindow[63 - i];
        }
    } else if ws == LONG_START_SEQUENCE {
        sce.coeffs[..448].copy_from_slice(&buf_mdct[512..960]);
        sce.coeffs[576..1024].fill(0.0);
        vector_fmul_reverse(&mut sce.coeffs[448..512], &buf_mdct[960..1024], &swindow[64..128]);
        for i in 0..64 {
            sce.coeffs[i + 512] = buf_mdct[1023 - i] * swindow[63 - i];
        }
    } else {
        // LONG_STOP or ONLY_LONG
        vector_fmul_reverse(&mut sce.coeffs[..512], &buf_mdct[512..1024], &lwindow[512..1024]);
        for i in 0..512 {
            sce.coeffs[i + 512] = buf_mdct[1023 - i] * lwindow[511 - i];
        }
    }
    sce.ltp_state.copy_within(1024..2048, 0);
    sce.ltp_state[1024..2048].copy_from_slice(&sce.ret_buf[..1024]);
    let (state, coeffs) = (&mut sce.ltp_state, &sce.coeffs);
    state[2048..3072].copy_from_slice(&coeffs[..1024]);
}

// ---- coupling ----

/// `apply_dependent_coupling` (float): before the IMDCT.
pub(super) fn apply_dependent_coupling(is_ltp: bool, target: &mut Sce, cce: &ChannelElement, index: usize) {
    if is_ltp {
        // "Dependent coupling is not supported together with LTP"
        return;
    }
    let ics = &cce.ch[0].ics;
    let offsets = ics.swb_offset;
    let src = &cce.ch[0].coeffs;
    let mut idx = 0usize;
    let mut base = 0usize;
    for g in 0..ics.num_window_groups {
        for i in 0..ics.max_sfb as usize {
            if cce.ch[0].band_type[idx] != ZERO_BT {
                let gain = cce.coup.gain[index][idx];
                for group in 0..ics.group_len[g] as usize {
                    for k in offsets[i] as usize..offsets[i + 1] as usize {
                        let o = base + group * 128 + k;
                        target.coeffs[o] += gain * src[o];
                    }
                }
            }
            idx += 1;
        }
        base += ics.group_len[g] as usize * 128;
    }
}

/// `apply_independent_coupling` (float): after the IMDCT, `len` = 1024 << (sbr == 1).
pub(super) fn apply_independent_coupling(target: &mut Sce, cce: &ChannelElement, index: usize, len: usize) {
    let gain = cce.coup.gain[index][0];
    vector_fmac_scalar(&mut target.ret_buf[..len], &cce.ch[0].ret_buf[..len], gain);
}

// ---- filterbank ----

/// `imdct_and_windowing` (1024 / 128) into the channel's output; `buf` is the context's
/// `buf_mdct`, `temp` its `temp`.
pub(super) fn imdct_and_windowing(mdct1024: &mut Mdct, mdct128: &mut Mdct, sce: &mut Sce, buf: &mut [f32; 1024], temp: &mut [f32; 128]) {
    let (_, swindow, lwindow_prev, swindow_prev) = windows(sce);
    let out = &mut sce.ret_buf[..];
    let ics = &sce.ics;
    let input = &sce.coeffs;
    let saved = &mut sce.saved;

    if ics.window_sequence[0] == EIGHT_SHORT_SEQUENCE {
        for i in (0..1024).step_by(128) {
            mdct128.inverse(&mut buf[i..i + 128], &input[i..i + 128]);
        }
    } else {
        mdct1024.inverse(&mut buf[..], &input[..]);
    }

    let ws0 = ics.window_sequence[0];
    let ws1 = ics.window_sequence[1];
    if (ws1 == ONLY_LONG_SEQUENCE || ws1 == LONG_STOP_SEQUENCE) && (ws0 == ONLY_LONG_SEQUENCE || ws0 == LONG_START_SEQUENCE) {
        vector_fmul_window(out, &saved[..512], &buf[..512], lwindow_prev, 512);
    } else {
        out[..448].copy_from_slice(&saved[..448]);
        if ws0 == EIGHT_SHORT_SEQUENCE {
            vector_fmul_window(&mut out[448..], &saved[448..512], &buf[0..64], swindow_prev, 64);
            vector_fmul_window(&mut out[448 + 128..], &buf[64..128], &buf[128..192], swindow, 64);
            vector_fmul_window(&mut out[448 + 256..], &buf[192..256], &buf[256..320], swindow, 64);
            vector_fmul_window(&mut out[448 + 384..], &buf[320..384], &buf[384..448], swindow, 64);
            vector_fmul_window(&mut temp[..], &buf[448..512], &buf[512..576], swindow, 64);
            out[448 + 512..448 + 576].copy_from_slice(&temp[..64]);
        } else {
            vector_fmul_window(&mut out[448..], &saved[448..512], &buf[..64], swindow_prev, 64);
            out[576..1024].copy_from_slice(&buf[64..512]);
        }
    }

    // buffer update
    if ws0 == EIGHT_SHORT_SEQUENCE {
        saved[..64].copy_from_slice(&temp[64..128]);
        vector_fmul_window(&mut saved[64..], &buf[576..640], &buf[640..704], swindow, 64);
        vector_fmul_window(&mut saved[192..], &buf[704..768], &buf[768..832], swindow, 64);
        vector_fmul_window(&mut saved[320..], &buf[832..896], &buf[896..960], swindow, 64);
        saved[448..512].copy_from_slice(&buf[960..1024]);
    } else if ws0 == LONG_START_SEQUENCE {
        saved[..448].copy_from_slice(&buf[512..960]);
        saved[448..512].copy_from_slice(&buf[960..1024]);
    } else {
        saved[..512].copy_from_slice(&buf[512..1024]);
    }
}

/// `imdct_and_windowing_960` (960 / 120) into the channel's output; `buf` is the context's
/// `buf_mdct` (only its first 960 values are written), `temp` its `temp`.
pub(super) fn imdct_and_windowing_960(mdct960: &mut Mdct, mdct120: &mut Mdct, sce: &mut Sce, buf: &mut [f32; 1024], temp: &mut [f32; 128]) {
    let t = tables();
    let ics = &sce.ics;
    let swindow: &[f32] = if ics.use_kb_window[0] != 0 { &t.kbd_short_120 } else { &t.sine_120 };
    let lwindow_prev: &[f32] = if ics.use_kb_window[1] != 0 { &t.kbd_long_960 } else { &t.sine_960 };
    let swindow_prev: &[f32] = if ics.use_kb_window[1] != 0 { &t.kbd_short_120 } else { &t.sine_120 };
    let out = &mut sce.ret_buf[..];
    let input = &sce.coeffs;
    let saved = &mut sce.saved;

    if ics.window_sequence[0] == EIGHT_SHORT_SEQUENCE {
        for i in 0..8 {
            mdct120.inverse(&mut buf[i * 120..i * 120 + 120], &input[i * 128..i * 128 + 120]);
        }
    } else {
        mdct960.inverse(&mut buf[..960], &input[..960]);
    }

    let ws0 = ics.window_sequence[0];
    let ws1 = ics.window_sequence[1];
    if (ws1 == ONLY_LONG_SEQUENCE || ws1 == LONG_STOP_SEQUENCE) && (ws0 == ONLY_LONG_SEQUENCE || ws0 == LONG_START_SEQUENCE) {
        vector_fmul_window(out, &saved[..480], &buf[..480], lwindow_prev, 480);
    } else {
        out[..420].copy_from_slice(&saved[..420]);
        if ws0 == EIGHT_SHORT_SEQUENCE {
            vector_fmul_window(&mut out[420..], &saved[420..480], &buf[0..60], swindow_prev, 60);
            vector_fmul_window(&mut out[420 + 120..], &buf[60..120], &buf[120..180], swindow, 60);
            vector_fmul_window(&mut out[420 + 240..], &buf[180..240], &buf[240..300], swindow, 60);
            vector_fmul_window(&mut out[420 + 360..], &buf[300..360], &buf[360..420], swindow, 60);
            vector_fmul_window(&mut temp[..], &buf[420..480], &buf[480..540], swindow, 60);
            out[420 + 480..420 + 540].copy_from_slice(&temp[..60]);
        } else {
            vector_fmul_window(&mut out[420..], &saved[420..480], &buf[..60], swindow_prev, 60);
            out[540..960].copy_from_slice(&buf[60..480]);
        }
    }

    // buffer update
    if ws0 == EIGHT_SHORT_SEQUENCE {
        saved[..60].copy_from_slice(&temp[60..120]);
        vector_fmul_window(&mut saved[60..], &buf[540..600], &buf[600..660], swindow, 60);
        vector_fmul_window(&mut saved[180..], &buf[660..720], &buf[720..780], swindow, 60);
        vector_fmul_window(&mut saved[300..], &buf[780..840], &buf[840..900], swindow, 60);
        saved[420..480].copy_from_slice(&buf[900..960]);
    } else if ws0 == LONG_START_SEQUENCE {
        saved[..420].copy_from_slice(&buf[480..900]);
        saved[420..480].copy_from_slice(&buf[900..960]);
    } else {
        saved[..480].copy_from_slice(&buf[480..960]);
    }
}
