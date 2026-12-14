//! The NMR (noise-to-mask ratio) scalefactor-trellis coder, FFmpeg n9.1's default AAC coder,
//! with its constant-bitrate global-lambda rate control and the pre-quantization stereo
//! (L/R, M/S, intensity) decision.
//!
//! Follows FFmpeg n9.1 libavcodec/aaccoder_nmr.h (search_for_quantizers_nmr and helpers),
//! libavcodec/aacencdsp.c (nmr_trellis_step_c), libavcodec/aacenc.h (AACNMRCurves, NMRSlot)
//! and libavcodec/aacenc.c (nmr_decide_stereo, nmr_apply_ms_band, nmr_apply_is_band,
//! nmr_is_image_masked). Only the CBR path is ported: the `-q:a` VBR and `aac_rc abr`
//! branches are left out, as Captare always encodes with a bit rate.
//! Rust port of FFmpeg (LGPL-2.1-or-later), see NOTICE.

use super::coder::{QuantCache, abs_pow34, coef2minsf, find_max_val, find_min_book};
use super::tables::SCALEFACTOR_BITS;
use super::{
    ChannelElement, Ctx, EIGHT_SHORT_SEQUENCE, INTENSITY_BT, INTENSITY_BT2, LONG_START_SEQUENCE, NOISE_BT, RESERVED_BT,
    SCALE_DIFF_ZERO, SCALE_MAX_DIFF, SCALE_MAX_POS, Sce,
};

pub(crate) const NMR_NCAND: usize = 96;

const NMR_ITERS: usize = 14;
const NMR_IFINE: usize = 9;
const NMR_CITERS: usize = 7;
const NMR_CWARM: usize = 5;
const NMR_COARSE: i32 = 8;
const NMR_STEP: i32 = 1;
const NMR_PNS_BITS: i32 = 9;
const NMR_PNS_HOLE_FRAC: f32 = 0.5;
const NMR_PNS_HOLE_SPREAD: f32 = 0.5;
const NMR_PNS_HOLE_LAM: f32 = 20.0;
const NMR_RC_K_CBR: f32 = 0.5;
const NMR_RC_ITERS: usize = 8;
const NMR_RC_CORR: f32 = 1.5;
const NMR_RC_CAPK: f32 = 3.0;
const NMR_CBR_BUF: i32 = 1536;
const NMR_SLEW: f32 = 1.6;
const NMR_SLEW_RUN: f32 = 1.15;
const NMR_RC_CITERS: usize = 3;
const NMR_TRANS_PM: f32 = 2.0;
const NMR_ZERO_STICKY: f32 = 0.5;
const NMR_GROUP_KEEP: f32 = 0.25;
const NMR_HF_TAPER: f32 = 0.08;
const NMR_HF_TAPER_KNEE: f32 = 8000.0;
const NMR_BURST_GAP: i32 = 10;
const NMR_BURST_GAIN: f32 = 8.0;
const NMR_SHORT_BOOST: f32 = 2.0;
const NMR_RC_FITERS: usize = 4;
const NMR_RC_TRACK: f32 = 0.1;
const NMR_PNS_NDGATE: f32 = 4.0;
const NMR_PNS_MAX_ET: f32 = 8.0;
const NMR_PNS_LAM: f32 = 100.0;
const NMR_PNS_ENTER: f32 = 0.7;
const NMR_PNS_STAY: f32 = 1.4;
const NMR_PNS_ON: u8 = 8;
const NMR_PNS_OFF: u8 = 4;

// stereo decision (aacenc.c)
const NMR_IS_IMG_GATE: f32 = 8000.0;
const NMR_IS_LOW_LIMIT: f32 = 6100.0;
const NMR_MS_EQUIV: f32 = 0.5;
const NMR_MS_MASK: f32 = 0.0;
const NMR_DECORR_LO: f32 = 0.20;
const NMR_STICKY: f32 = 2.0;
const NMR_SDEC_EMA: f32 = 0.75;
const NMR_PNS_STEREO_DECORR: f32 = 0.6;
const NMR_MS_BALANCE: f32 = 0.25;
const NMR_IS_PERC_FREQ: f32 = 8000.0;
const NMR_IS_PERC_CORR: f32 = 0.85;
const NMR_IS_PERC_GATE: f32 = 50.0;

#[inline]
fn sfbits(d: i32) -> i32 {
    SCALEFACTOR_BITS[(d + SCALE_DIFF_ZERO).clamp(0, 2 * SCALE_MAX_DIFF) as usize] as i32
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

/// NMRSlot plus its curve bank (nd/nb[si]).
pub(crate) struct Slot {
    /// Index of the channel in its element (0/1).
    ch: usize,
    cur_ch: usize,
    nbnd: usize,
    is8: bool,
    bidx: [usize; 128],
    bw: [usize; 128],
    bg: [usize; 128],
    bst: [usize; 128],
    blo: [i32; 128],
    bnc: [usize; 128],
    chosen: [usize; 128],
    act: [usize; 128],
    nact: usize,
    minsf: [i32; 128],
    maxvals: [f32; 128],
    thr: [f32; 128],
    thr_real: [f32; 128],
    tnsg: [f32; 128],
    pener: [f32; 128],
    pspread: [f32; 128],
    is_pns: [u8; 128],
    hftx: [u8; 128],
    nd: Vec<[f32; NMR_NCAND]>,
    nb: Vec<[i32; NMR_NCAND]>,
    bp: Vec<[u8; NMR_NCAND]>,
}

impl Slot {
    fn new() -> Slot {
        Slot {
            ch: 0,
            cur_ch: 0,
            nbnd: 0,
            is8: false,
            bidx: [0; 128],
            bw: [0; 128],
            bg: [0; 128],
            bst: [0; 128],
            blo: [0; 128],
            bnc: [0; 128],
            chosen: [0; 128],
            act: [0; 128],
            nact: 0,
            minsf: [0; 128],
            maxvals: [0.0; 128],
            thr: [0.0; 128],
            thr_real: [0.0; 128],
            tnsg: [0.0; 128],
            pener: [0.0; 128],
            pspread: [0.0; 128],
            is_pns: [0; 128],
            hftx: [0; 128],
            nd: vec![[0.0; NMR_NCAND]; 128],
            nb: vec![[0; NMR_NCAND]; 128],
            bp: vec![[0; NMR_NCAND]; 128],
        }
    }
}

/// AACNMRCurves (CBR fields).
pub(crate) struct Nmr {
    slots: Vec<Slot>,
    pub pair: bool,
    rc_gl: bool,
    rc_fill_seeded: bool,
    pending: bool,
    zero_prev: [[u8; 128]; 16],
    zero_nw: [usize; 16],
    thr_prev: [[f32; 64]; 16],
    thr_prev_ok: [u8; 16],
    pns_prev: [[u8; 128]; 16],
    pns_run_on: [[u8; 128]; 16],
    pns_run_off: [[u8; 128]; 16],
    smode: [[u8; 128]; 16],
    smode_band: [[u8; 128]; 8],
    pub tns8_prev: [u8; 16],
    sinit: [u8; 16],
    sema_es: [[f32; 128]; 16],
    sema_em: [[f32; 128]; 16],
    sema_img: [[f32; 128]; 16],
    lam: [f32; 16],
    pub counted: [i32; 16],
    pub side_ema: f32,
    pub side_inited: bool,
    rc_frame_num: i64,
    lam_rc: f32,
    rc_fill: i32,
    rc_satrun: i32,
    rc_sat_frame: bool,
    frames_since_short: i32,
    pub prev_was_short: i32,
    win_frame_num: i64,
    run_burst: f32,
    lam_slew: f32,
    nd_ema: f32,
    press: f32,
    lam_short_ema: f32,
    lam_long_ema: f32,
    lam_floor: f32,
}

impl Nmr {
    pub(crate) fn new() -> Box<Nmr> {
        Box::new(Nmr {
            slots: vec![Slot::new(), Slot::new()],
            pair: false,
            rc_gl: false,
            rc_fill_seeded: false,
            pending: false,
            zero_prev: [[0; 128]; 16],
            zero_nw: [0; 16],
            thr_prev: [[0.0; 64]; 16],
            thr_prev_ok: [0; 16],
            pns_prev: [[0; 128]; 16],
            pns_run_on: [[0; 128]; 16],
            pns_run_off: [[0; 128]; 16],
            smode: [[0; 128]; 16],
            smode_band: [[0; 128]; 8],
            tns8_prev: [0; 16],
            sinit: [0; 16],
            sema_es: [[0.0; 128]; 16],
            sema_em: [[0.0; 128]; 16],
            sema_img: [[0.0; 128]; 16],
            lam: [0.0; 16],
            counted: [0; 16],
            side_ema: 0.0,
            side_inited: false,
            rc_frame_num: 0,
            lam_rc: 0.0,
            rc_fill: 0,
            rc_satrun: 0,
            rc_sat_frame: false,
            frames_since_short: 0,
            prev_was_short: 0,
            win_frame_num: 0,
            run_burst: 0.0,
            lam_slew: 0.0,
            nd_ema: 0.0,
            press: 0.0,
            lam_short_ema: 0.0,
            lam_long_ema: 0.0,
            lam_floor: 0.0,
        })
    }
}

/// nmr_trellis_step_c
#[allow(clippy::too_many_arguments)]
fn trellis_step(
    dp: &mut [f32; NMR_NCAND],
    bp: &mut [u8; NMR_NCAND],
    dpp: &[f32; NMR_NCAND],
    node: &[f32; NMR_NCAND],
    lamsf: &[f32],
    n_cur: usize,
    n_prev: usize,
    base: i32,
    step: i32,
    mdiff: i32,
) {
    let fdiv = |a: i32, b: i32| if a > 0 { a / b } else { (a - b + 1) / b };
    let dlo = fdiv(mdiff - base, step);
    let dhi = fdiv(mdiff + base, step);
    for o in 0..n_cur as i32 {
        let op_end = (n_prev as i32).min(o + dhi + 1);
        let edge = base + o * step + mdiff;
        let mut best = -1i32;
        let mut bestc = f32::MAX;
        let mut op = 0.max(o - dlo);
        while op < op_end {
            let c = dpp[op as usize] + lamsf[(edge - op * step) as usize];
            if c < bestc {
                bestc = c;
                best = op;
            }
            op += 1;
        }
        bp[o as usize] = if best < 0 { 0 } else { best as u8 };
        dp[o as usize] = if best < 0 { f32::MAX } else { node[o as usize] + bestc };
    }
}

/// nmr_solve: Viterbi over t.act at lambdas bisected between lo_l and hi_l so the coded size
/// meets destbits; fills t.chosen. Returns the last lambda.
fn solve(t: &mut Slot, step: i32, destbits: i32, mut lo_l: f32, mut hi_l: f32, iters: usize) -> f32 {
    let mut dp = [0.0f32; NMR_NCAND];
    let mut dpp;
    let mut node = [0.0f32; NMR_NCAND];
    let mut lamsf = [0.0f32; 2 * SCALE_MAX_DIFF as usize + 1];
    let mut lam = 1.0f32;
    let nact = t.nact;
    if nact == 0 {
        return lam;
    }
    for it in 0..iters {
        lam = (lo_l * hi_l).sqrt();
        for (i, l) in lamsf.iter_mut().enumerate() {
            *l = lam * SCALEFACTOR_BITS[i] as f32;
        }
        let b0 = t.act[0];
        for o in 0..t.bnc[b0] {
            dp[o] = t.nd[b0][o] + lam * t.nb[b0][o] as f32;
        }
        for k in 1..nact {
            let b = t.act[k];
            let pb = t.act[k - 1];
            dpp = dp;
            for o in 0..t.bnc[b] {
                node[o] = t.nd[b][o] + lam * t.nb[b][o] as f32;
            }
            trellis_step(&mut dp, &mut t.bp[k], &dpp, &node, &lamsf, t.bnc[b], t.bnc[pb], t.blo[b] - t.blo[pb], step, SCALE_MAX_DIFF);
        }
        let b = t.act[nact - 1];
        let mut beo = 0;
        let mut bec = f32::MAX;
        for o in 0..t.bnc[b] {
            if dp[o] < bec {
                bec = dp[o];
                beo = o;
            }
        }
        t.chosen[b] = beo;
        for k in (1..nact).rev() {
            t.chosen[t.act[k - 1]] = t.bp[k][t.chosen[t.act[k]]] as usize;
        }
        if it == iters - 1 {
            break;
        }
        let total = slot_bits(t, step);
        if total > destbits {
            lo_l = lam;
        } else {
            hi_l = lam;
        }
    }
    lam
}

/// nmr_band_curve: (dist/threshold, bits) for sf = lo + o*step until the band would drop.
#[allow(clippy::too_many_arguments)]
fn band_curve(
    cache: &mut QuantCache,
    scoefs: &[f32; 1024],
    sce: &Sce,
    w: usize,
    g: usize,
    start: usize,
    lo: i32,
    step: i32,
    maxn: usize,
    invthr: f32,
    maxval: f32,
    nd_row: &mut [f32; NMR_NCAND],
    nb_row: &mut [i32; NMR_NCAND],
) -> usize {
    let mut ncand = 0;
    let size = sce.ics.swb_sizes[g] as usize;
    let mut o = 0;
    while o < maxn && lo + o as i32 * step <= SCALE_MAX_POS {
        let sf = lo + o as i32 * step;
        let cb = find_min_book(maxval, sf);
        if cb <= 0 {
            break;
        }
        let mut btot = 0;
        let mut dist = 0.0f32;
        for w2 in 0..sce.ics.group_len[w] as usize {
            let off = start + w2 * 128;
            let (rd, bb, _) =
                cache.cost(w + w2, g, &sce.coeffs[off..off + size], &scoefs[off..off + size], size, sf, cb, 1.0, f32::INFINITY, false);
            dist += rd;
            btot += bb;
        }
        nd_row[ncand] = (dist - btot as f32) * invthr;
        nb_row[ncand] = btot;
        ncand += 1;
        o += 1;
    }
    ncand
}

/// nmr_bail_channel
fn bail_channel(sce: &mut Sce) {
    for i in 0..128 {
        if sce.band_type[i] == INTENSITY_BT || sce.band_type[i] == INTENSITY_BT2 {
            continue;
        }
        sce.zeroes[i] = 1;
        sce.band_type[i] = 0;
    }
}

/// nmr_setup_channel: threshold shaping, allocation law, zero decisions and the coarse
/// candidate curves. Returns the coded-band count.
fn setup_channel(s: &mut Ctx, sce: &mut Sce, t: &mut Slot) -> usize {
    let cstep = NMR_COARSE;
    let cur = s.cur_channel;
    let ci = cur & 15;
    let mut allz = false;
    let mut nbnd = 0;
    let nw = sce.ics.num_windows;

    if s.nmr.zero_nw[ci] != nw {
        s.nmr.zero_prev[ci] = [1; 128];
        s.nmr.zero_nw[ci] = nw;
    }
    t.cur_ch = cur;
    t.is8 = sce.ics.window_sequence[0] == EIGHT_SHORT_SEQUENCE;
    t.nbnd = 0;
    t.nact = 0;

    let cutoff = (s.bandwidth * 2 * (1024 / nw as i32) / s.sample_rate) as usize;

    if sce.ics.window_sequence[0] == EIGHT_SHORT_SEQUENCE {
        let bands = &mut s.psy.ch[cur].psy_bands;
        let (pm_p1, pm_p2, pm_p3) = (0.1f32, 2.0f32, 4.0f32);
        for g in 0..sce.ics.num_swb {
            let mut t1 = f32::MAX;
            let mut t2 = f32::MAX;
            for w in 0..nw {
                let b = &mut bands[w * 16 + g];
                let th = b.threshold;
                let c = fmin(th, fmin(t1 * pm_p2, t2 * pm_p3));
                b.threshold = fmax(c, th * pm_p1);
                t2 = t1;
                t1 = th;
            }
        }
        for w in 0..nw {
            let mut sum = 0.0f32;
            let mut esum = 0.0f32;
            let mut n = 0;
            for g in 0..sce.ics.num_swb {
                let b = &bands[w * 16 + g];
                if b.energy > b.threshold && b.threshold > 0.0 {
                    sum += b.threshold;
                    esum += b.energy;
                    n += 1;
                }
            }
            if n > 0 {
                let mean = fmin(sum / n as f32, (esum / n as f32) * (-12.0f32 * std::f32::consts::LN_10 / 10.0).exp());
                for g in 0..sce.ics.num_swb {
                    let b = &mut bands[w * 16 + g];
                    if b.energy > b.threshold && b.threshold > 0.0 {
                        b.threshold = fmin(mean, b.threshold * 1e9);
                    }
                }
            }
        }
    }

    let mut a_ae = 0.50f32;
    let mut a_at = 0.18f32;
    if nw == 8 {
        a_ae += (0.35 - a_ae) * s.nmr.press;
        a_at += (0.3 - a_at) * s.nmr.press;
    }
    let mut w = 0;
    while w < nw {
        let gl = sce.ics.group_len[w] as usize;
        let mut start = 0usize;
        for g in 0..sce.ics.num_swb {
            let bi = w * 16 + g;
            let mut uplim = 0.0f32;
            let mut ener = 0.0f32;
            let mut spread = 2.0f32;
            let mut nz = false;
            if sce.band_type[bi] == INTENSITY_BT || sce.band_type[bi] == INTENSITY_BT2 {
                for w2 in 0..gl {
                    sce.zeroes[(w + w2) * 16 + g] = 0;
                }
                start += sce.ics.swb_sizes[g] as usize;
                continue;
            }
            let mut zthr_mul = if s.nmr.zero_prev[ci][bi] != 0 { 1.0 } else { NMR_ZERO_STICKY };
            if (t.cur_ch & 1) != 0 && s.nmr.pair && s.nmr.smode_band[(t.cur_ch >> 1) & 7][bi] == 1 {
                let mb_energy = s.psy.ch[cur - 1].psy_bands[bi].energy;
                let mut eside = 0.0f32;
                for w2 in 0..gl {
                    eside += s.psy.ch[cur].psy_bands[(w + w2) * 16 + g].energy;
                }
                let ratio = eside / fmax(mb_energy * gl as f32, 1e-9);
                zthr_mul *= 0.25 + 0.75 * clipf(ratio / 0.3, 0.0, 1.0);
            }
            let hftdb = {
                let bfreq = start as f32 * (s.sample_rate as f32 * if nw == 8 { 4.0 } else { 0.5 }) / 1024.0;
                let k = fmax(0.0, bfreq - NMR_HF_TAPER_KNEE) / 1000.0;
                NMR_HF_TAPER * k * k
            };
            t.hftx[bi] = 0;
            let bands = &s.psy.ch[cur].psy_bands;
            for w2 in 0..gl {
                let band = &bands[(w + w2) * 16 + g];
                ener += band.energy;
                spread = fmin(spread, band.spread);
                if start >= cutoff || band.energy <= band.threshold * zthr_mul || band.threshold == 0.0 {
                    sce.zeroes[(w + w2) * 16 + g] = 1;
                    continue;
                }
                uplim += band.threshold;
                nz = true;
            }
            if nz && gl > 1 {
                for w2 in 0..gl {
                    let band = &bands[(w + w2) * 16 + g];
                    if sce.zeroes[(w + w2) * 16 + g] != 0
                        && start < cutoff
                        && band.threshold > 0.0
                        && band.energy > band.threshold * zthr_mul * NMR_GROUP_KEEP
                    {
                        sce.zeroes[(w + w2) * 16 + g] = 0;
                        uplim += band.threshold;
                    }
                }
            }
            s.nmr.zero_prev[ci][bi] = (!nz) as u8;
            sce.zeroes[bi] = (!nz) as u8;
            t.thr_real[bi] = uplim;
            if nz && ener > 0.0 && uplim > 0.0 {
                uplim = (a_ae * ener.ln() + a_at * uplim.ln()).exp();
                if hftdb != 0.0 {
                    uplim *= 10.0f32.powf(hftdb * 0.1);
                    if hftdb > 2.0 {
                        t.hftx[bi] = 1;
                    }
                }
            }
            t.thr[bi] = uplim;
            t.pener[bi] = ener;
            t.pspread[bi] = spread;
            allz |= nz;
            start += sce.ics.swb_sizes[g] as usize;
        }
        w += gl;
    }
    if !allz {
        return 0;
    }

    let tci = t.cur_ch & 15;
    if nw == 1 {
        if sce.ics.window_sequence[0] == LONG_START_SEQUENCE && s.nmr.thr_prev_ok[tci] != 0 {
            for g in 0..sce.ics.num_swb.min(64) {
                if t.thr[g] > 0.0 && s.nmr.thr_prev[tci][g] > 0.0 {
                    t.thr[g] = fmin(t.thr[g], s.nmr.thr_prev[tci][g] * NMR_TRANS_PM);
                }
            }
        }
        for g in 0..sce.ics.num_swb.min(64) {
            s.nmr.thr_prev[tci][g] = t.thr[g];
        }
        s.nmr.thr_prev_ok[tci] = 1;
    } else {
        s.nmr.thr_prev_ok[tci] = 0;
    }

    abs_pow34(&mut s.scoefs[..], &sce.coeffs);
    s.cache.init();

    t.tnsg = [1.0; 128];
    if nw == 8 && sce.tns.present {
        let mmm2 = sce.ics.tns_max_bands.min(if sce.ics.max_sfb != 0 { sce.ics.max_sfb } else { sce.ics.num_swb });
        let bands = &s.psy.ch[cur].psy_bands;
        for w in 0..8 {
            let mut bottom2 = sce.ics.num_swb as i32;
            for filt in 0..sce.tns.n_filt[w] as usize {
                let top2 = bottom2;
                bottom2 = 0.max(top2 - sce.tns.length[w][filt]);
                if sce.tns.order[w][filt] == 0 {
                    continue;
                }
                for g in (bottom2 as usize).min(mmm2)..(top2 as usize).min(mmm2) {
                    let s0 = sce.ics.swb_offset[g] as usize + w * 128;
                    let s1 = sce.ics.swb_offset[g + 1] as usize + w * 128;
                    let mut eres = 0.0f32;
                    for k in s0..s1 {
                        eres += sce.coeffs[k] * sce.coeffs[k];
                    }
                    t.tnsg[w * 16 + g] = clipf(bands[w * 16 + g].energy / fmax(eres, 1e-12), 1.0, 64.0);
                }
            }
        }
    }

    let mut w = 0;
    while w < nw {
        let gl = sce.ics.group_len[w] as usize;
        let mut start = w * 128;
        for g in 0..sce.ics.num_swb {
            let size = sce.ics.swb_sizes[g] as usize;
            t.maxvals[w * 16 + g] = find_max_val(gl, size, &s.scoefs[start..]);
            t.minsf[w * 16 + g] = if t.maxvals[w * 16 + g] > 0.0 { coef2minsf(t.maxvals[w * 16 + g]) } else { 0 };
            start += size;
        }
        w += gl;
    }

    let mut w = 0;
    while w < nw {
        let gl = sce.ics.group_len[w] as usize;
        let mut start = w * 128;
        for g in 0..sce.ics.num_swb {
            let bi = w * 16 + g;
            if sce.zeroes[bi] == 0 && t.maxvals[bi] > 0.0 && nbnd < 128 {
                let lo = t.minsf[bi].clamp(0, SCALE_MAX_POS);
                let invthr = 1.0 / fmax(t.thr[bi], 1e-9);
                let ncand = band_curve(
                    &mut s.cache,
                    &s.scoefs,
                    sce,
                    w,
                    g,
                    start,
                    lo,
                    cstep,
                    NMR_NCAND,
                    invthr,
                    t.maxvals[bi],
                    &mut t.nd[nbnd],
                    &mut t.nb[nbnd],
                );
                if t.tnsg[bi] > 1.0 {
                    for o in 0..ncand {
                        t.nd[nbnd][o] *= t.tnsg[bi];
                    }
                }
                if ncand == 0 {
                    for w2 in 0..gl {
                        sce.zeroes[(w + w2) * 16 + g] = 1;
                    }
                } else {
                    t.bidx[nbnd] = bi;
                    t.bw[nbnd] = w;
                    t.bg[nbnd] = g;
                    t.bst[nbnd] = start;
                    t.blo[nbnd] = lo;
                    t.bnc[nbnd] = ncand;
                    nbnd += 1;
                }
            }
            start += sce.ics.swb_sizes[g] as usize;
        }
        w += gl;
    }
    t.nbnd = nbnd;
    for b in 0..nbnd {
        t.act[b] = b;
        t.is_pns[b] = 0;
    }
    t.nact = nbnd;
    nbnd
}

/// nmr_slot_bits
fn slot_bits(t: &Slot, step: i32) -> i32 {
    let mut tot = 0;
    for k in 0..t.nact {
        tot += t.nb[t.act[k]][t.chosen[t.act[k]]];
    }
    for k in 1..t.nact {
        let a = t.act[k];
        let p = t.act[k - 1];
        tot += sfbits((t.blo[a] + t.chosen[a] as i32 * step) - (t.blo[p] + t.chosen[p] as i32 * step));
    }
    tot
}

/// nmr_eval_slots: every slot's trellis at one lambda; returns the pooled bits.
fn eval_slots(slots: &mut [Slot], idx: &[usize], step: i32, lam: f32) -> i32 {
    let mut total = 0;
    for &k in idx {
        let t = &mut slots[k];
        if t.nact == 0 {
            continue;
        }
        solve(t, step, 0, lam, lam, 1);
        total += slot_bits(t, step);
    }
    total
}

/// nmr_solve_slots: one shared lambda for the pooled budget.
fn solve_slots(slots: &mut [Slot], idx: &[usize], step: i32, destbits: i32, mut lo_l: f32, mut hi_l: f32, iters: usize) -> f32 {
    let mut lam = 1.0f32;
    for it in 0..iters {
        lam = (lo_l * hi_l).sqrt();
        let total = eval_slots(slots, idx, step, lam);
        if it == iters - 1 {
            break;
        }
        if total > destbits {
            lo_l = lam;
        } else {
            hi_l = lam;
        }
    }
    lam
}

fn total_bits(slots: &[Slot], idx: &[usize], step: i32) -> i32 {
    idx.iter().map(|&k| slot_bits(&slots[k], step)).sum()
}

/// nmr_commit_channel: band types, scalefactors and the delta-legality fixups.
fn commit_channel(counted: &mut [i32; 16], sce: &mut Sce, t: &Slot) {
    for b in 0..t.nbnd {
        let bi = t.bidx[b];
        if t.is_pns[b] != 0 {
            sce.band_type[bi] = NOISE_BT;
            sce.zeroes[bi] = 0;
            sce.pns_ener[bi] = t.pener[bi] * fmin(1.0, t.pspread[bi] * t.pspread[bi]);
        } else {
            sce.sf_idx[bi] = (t.blo[b] + t.chosen[b] as i32 * NMR_STEP).clamp(0, SCALE_MAX_POS);
        }
    }
    counted[t.cur_ch] = slot_bits(t, NMR_STEP);

    // ff_init_nextband_map
    let mut nextband = [0u8; 128];
    for (g, n) in nextband.iter_mut().enumerate() {
        *n = g as u8;
    }
    let mut prevband = 0usize;
    let mut w = 0;
    while w < sce.ics.num_windows {
        for g in 0..sce.ics.num_swb {
            if sce.zeroes[w * 16 + g] == 0 && sce.band_type[w * 16 + g] < RESERVED_BT {
                nextband[prevband] = (w * 16 + g) as u8;
                prevband = w * 16 + g;
            }
        }
        w += sce.ics.group_len[w] as usize;
    }
    nextband[prevband] = prevband as u8;

    let mut prev = -1i32;
    let mut w = 0;
    while w < sce.ics.num_windows {
        for g in 0..sce.ics.num_swb {
            let bi = w * 16 + g;
            let bt = sce.band_type[bi];
            if bt == NOISE_BT || bt == INTENSITY_BT || bt == INTENSITY_BT2 {
                continue;
            }
            if sce.zeroes[bi] != 0 {
                sce.band_type[bi] = 0;
                continue;
            }
            if prev != -1 {
                sce.sf_idx[bi] = sce.sf_idx[bi].clamp(prev - SCALE_MAX_DIFF, prev + SCALE_MAX_DIFF);
            }
            let cb = find_min_book(t.maxvals[bi], sce.sf_idx[bi]);
            sce.band_type[bi] = cb as u8;
            if cb <= 0 {
                let nsf = sce.sf_idx[nextband[bi] as usize];
                let can_remove = prev >= 0 && nsf >= prev - SCALE_MAX_DIFF && nsf <= prev + SCALE_MAX_DIFF;
                if !can_remove {
                    sce.band_type[bi] = 1;
                } else {
                    for w2 in 0..sce.ics.group_len[w] as usize {
                        sce.zeroes[(w + w2) * 16 + g] = 1;
                    }
                    sce.band_type[bi] = 0;
                    continue;
                }
            }
            if prev == -1 {
                sce.sf_idx[0] = sce.sf_idx[bi];
            }
            prev = sce.sf_idx[bi];
        }
        w += sce.ics.group_len[w] as usize;
    }
    if prev != -1 {
        let mut last = sce.sf_idx[0];
        let mut w = 0;
        while w < sce.ics.num_windows {
            for g in 0..sce.ics.num_swb {
                let bi = w * 16 + g;
                if sce.zeroes[bi] == 0 && sce.band_type[bi] != NOISE_BT && sce.band_type[bi] < RESERVED_BT {
                    last = sce.sf_idx[bi];
                } else if sce.band_type[bi] < RESERVED_BT && bi > 0 {
                    sce.sf_idx[bi] = last;
                }
            }
            w += sce.ics.group_len[w] as usize;
        }
    }
}

/// nmr_solve_group, CBR: one solo channel or a CPE pair under one shared lambda.
#[allow(clippy::too_many_arguments)]
fn solve_group(
    s: &mut Ctx,
    chs: &mut [Sce; 2],
    slots: &mut [Slot],
    idx: &[usize],
    lambda: f32,
    chans: i32,
    rc_eligible: bool,
    rc_global: bool,
    rc_rate_frame: i32,
    rc_bmax: i32,
) {
    let cstep = NMR_COARSE;
    let channels = s.channels as i32;
    let br = s.bit_rate as f64;
    let sr = s.sample_rate as f64;
    let mut destbits = (br * 1024.0 / sr / channels as f64 * (lambda / 120.0) as f64 * chans as f64) as i32;
    let mut is8_any = false;
    let mut lam: f32;
    let mut rc_off = 1.0f32;
    for &k in idx {
        is8_any |= slots[k].is8;
    }
    let alloc = s.psy.bitres.alloc;
    if alloc >= 0 {
        destbits = (alloc as f32 * (lambda / 120.0) * chans as f32) as i32;
    }
    if rc_global && alloc >= 0 {
        let rr = br * 1024.0 / sr;
        destbits = ((rr + (s.nmr.rc_fill as f64 / 2.0).clamp(-0.3 * rr, 0.3 * rr)) * chans as f64 / channels as f64) as i32;
    } else if rc_eligible && alloc >= 0 {
        destbits = ((br * 1024.0 / sr) * chans as f64 / channels as f64) as i32;
    }
    destbits = destbits.min(5800 * chans);
    if s.nmr.side_inited {
        destbits = (destbits - (s.nmr.side_ema * chans as f32 / channels as f32) as i32).clamp(64, 5800 * chans);
    }
    if s.nmr.run_burst > 1.0 {
        let extra = (destbits as f32 * (s.nmr.run_burst - 1.0)) as i32;
        let avail = 0.max(((s.nmr.rc_fill + rc_bmax / 2) as i64 * chans as i64 / channels as i64) as i32);
        destbits = (destbits + extra.min(avail)).clamp(64, 6800 * chans);
    }

    if rc_global {
        let r = (br * 1024.0 / sr) as f32;
        rc_off = (-NMR_RC_K_CBR * s.nmr.rc_fill as f32 / r).exp2();
        let cen = s.nmr.lam_rc * rc_off;
        let mut lo = cen / NMR_RC_CORR;
        if is8_any && s.nmr.run_burst > 1.0 {
            lo /= s.nmr.run_burst;
        }
        lam = solve_slots(slots, idx, cstep, destbits, lo, cen * NMR_RC_CORR, NMR_RC_CITERS);
        let mut tot = total_bits(slots, idx, cstep);
        let hardcap = ((5800.0f32 * fmin(1.0, lambda / 120.0)) as i32).clamp(256, 5800) * chans;
        let rc_cap = hardcap.min((s.nmr.rc_fill + rc_rate_frame + rc_bmax) * chans / channels);
        if tot > rc_cap {
            lam = solve_slots(slots, idx, cstep, rc_cap, lam, lam * NMR_RC_CAPK, NMR_CITERS);
            tot = total_bits(slots, idx, cstep);
            if tot > rc_cap && s.nmr.rc_fill <= -(rc_bmax * 9 / 10) {
                let ek = NMR_RC_CAPK * (1 + s.nmr.rc_satrun.min(8)) as f32;
                lam = solve_slots(slots, idx, cstep, rc_cap, lam, lam * ek, NMR_CITERS);
                s.nmr.rc_sat_frame = true;
                tot = total_bits(slots, idx, cstep);
            }
            if tot > hardcap {
                lam = solve_slots(slots, idx, cstep, hardcap, lam, 1e4, NMR_CITERS);
            }
        }
    } else {
        let mut lam0 = s.nmr.lam[slots[idx[0]].cur_ch];
        lam = 1.0;
        if lam0 > 0.0 {
            lam = solve_slots(slots, idx, cstep, destbits, lam0 / 32.0, lam0 * 32.0, NMR_CWARM);
            if lam < lam0 / 16.0 || lam > lam0 * 16.0 {
                lam0 = 0.0;
            }
        }
        if lam0 <= 0.0 {
            lam = solve_slots(slots, idx, cstep, destbits, 1e-9, 1e4, NMR_CITERS);
        }
    }

    // PASS 2: full-resolution curves around the coarse pick
    {
        let win = NMR_COARSE;
        for &k in idx {
            let t = &mut slots[k];
            if t.nact == 0 {
                continue;
            }
            let sce = &chs[t.ch];
            abs_pow34(&mut s.scoefs[..], &sce.coeffs);
            s.cache.init();
            for b in 0..t.nbnd {
                let bi = t.bidx[b];
                let center = t.blo[b] + t.chosen[b] as i32 * cstep;
                let flo = (center - win).clamp(t.minsf[bi].clamp(0, SCALE_MAX_POS), SCALE_MAX_POS);
                let maxn = NMR_NCAND.min((2 * win / NMR_STEP + 1) as usize);
                let invthr = 1.0 / fmax(t.thr[bi], 1e-9);
                let ncand = band_curve(
                    &mut s.cache,
                    &s.scoefs,
                    sce,
                    t.bw[b],
                    t.bg[b],
                    t.bst[b],
                    flo,
                    NMR_STEP,
                    maxn,
                    invthr,
                    t.maxvals[bi],
                    &mut t.nd[b],
                    &mut t.nb[b],
                );
                if t.tnsg[bi] > 1.0 {
                    for o in 0..ncand {
                        t.nd[b][o] *= t.tnsg[bi];
                    }
                }
                t.blo[b] = flo;
                t.bnc[b] = ncand.max(1);
            }
        }
        lam = if rc_global {
            solve_slots(slots, idx, NMR_STEP, destbits, lam / 2.0, lam * 2.0, NMR_RC_FITERS)
        } else {
            solve_slots(slots, idx, NMR_STEP, destbits, lam / 16.0, lam * 16.0, NMR_IFINE)
        };
    }

    let lam_dem = lam;

    if rc_global {
        let hardcap = ((5800.0f32 * fmin(1.0, lambda / 120.0)) as i32).clamp(256, 5800) * chans;
        let mut tot = total_bits(slots, idx, NMR_STEP);
        let rc_cap = hardcap.min((s.nmr.rc_fill + rc_rate_frame + rc_bmax) * chans / channels);
        if tot > rc_cap {
            lam = solve_slots(slots, idx, NMR_STEP, rc_cap, lam, 1e4, NMR_RC_ITERS);
        }
        {
            let headroom = rc_bmax - s.nmr.rc_fill.clamp(-rc_bmax, rc_bmax);
            let fbits = (rc_rate_frame - headroom) * chans / channels;
            if tot < fbits {
                lam = solve_slots(slots, idx, NMR_STEP, fbits, lam / 64.0, lam, NMR_RC_ITERS);
                tot = total_bits(slots, idx, NMR_STEP);
            }
        }
        let _ = tot;
        if s.nmr.lam_slew > 0.0 {
            let kup = if is8_any && s.nmr.prev_was_short != 0 { NMR_SLEW_RUN } else { NMR_SLEW };
            let kdn = if is8_any && s.nmr.run_burst > 1.0 {
                NMR_SLEW * s.nmr.run_burst
            } else if is8_any && s.nmr.prev_was_short != 0 {
                NMR_SLEW_RUN
            } else {
                NMR_SLEW
            };
            if lam > s.nmr.lam_slew * kup || lam < s.nmr.lam_slew / kdn {
                lam = clipf(lam, s.nmr.lam_slew / kdn, s.nmr.lam_slew * kup);
                let tot = eval_slots(slots, idx, NMR_STEP, lam);
                if tot > rc_cap {
                    lam = solve_slots(slots, idx, NMR_STEP, rc_cap, lam, 1e4, NMR_RC_ITERS);
                }
            }
        }
        s.nmr.lam_slew = lam;
    } else if rc_eligible {
        let headroom = rc_bmax - s.nmr.rc_fill.clamp(-rc_bmax, rc_bmax);
        let fbits = (rc_rate_frame - headroom) * chans / channels;
        let tot = total_bits(slots, idx, NMR_STEP);
        if tot < fbits {
            lam = solve_slots(slots, idx, NMR_STEP, fbits, lam / 64.0, lam, NMR_RC_ITERS);
        }
    }

    for &k in idx {
        s.nmr.lam[slots[k].cur_ch] = lam;
    }
    {
        let mut ndsum = 0.0f32;
        let mut ndn = 0;
        for &k in idx {
            let t = &slots[k];
            for b_ in 0..t.nact {
                let b = t.act[b_];
                let bi = t.bidx[b];
                if t.thr_real[bi] > 0.0 && t.thr[bi] > 0.0 && t.hftx[bi] == 0 {
                    ndsum += t.nd[b][t.chosen[b]] * t.thr[bi] / t.thr_real[bi];
                    ndn += 1;
                }
            }
        }
        if ndn >= 8 && !is8_any {
            let nd = ndsum / ndn as f32;
            s.nmr.nd_ema = if s.nmr.nd_ema > 0.0 { 0.95 * s.nmr.nd_ema + 0.05 * nd } else { nd };
        }
    }
    {
        let n = &mut *s.nmr;
        let ema = if is8_any { &mut n.lam_short_ema } else { &mut n.lam_long_ema };
        *ema = if *ema > 0.0 { 0.9 * *ema + 0.1 * lam } else { lam };
        n.lam_floor = if n.lam_floor > 0.0 { (n.lam_floor * 1.02).min(lam) } else { lam };
    }
    {
        let n = &mut *s.nmr;
        let scale = 1.0 + clipf(n.nd_ema / 50.0, 0.0, 8.0);
        let mut ramp = if n.lam_long_ema > 0.0 {
            clipf((n.lam_long_ema - 120.0 * scale) / (350.0 * scale - 120.0 * scale), 0.0, 1.0)
        } else {
            0.0
        };
        if n.nd_ema > 0.0 {
            ramp *= clipf((n.lam_long_ema * n.nd_ema - 60.0) / (120.0 - 60.0), 0.0, 1.0);
        }
        n.press = ramp;
    }
    if rc_global {
        let c = s.nmr.lam_rc * (lam_dem / rc_off / s.nmr.lam_rc).powf(NMR_RC_TRACK);
        s.nmr.lam_rc = clipf(c, 1e-6, 1e4);
    } else if rc_eligible {
        let nbnd_max = idx.iter().map(|&k| slots[k].nbnd).max().unwrap_or(0);
        if nbnd_max >= 8 {
            s.nmr.lam_rc = clipf(lam, 1e-4, 1e4);
            s.nmr.lam_slew = s.nmr.lam_rc;
        }
    }

    // PNS, per channel at the group's operating lambda
    {
        let mut pns_total = 0;
        for &k in idx {
            let t = &mut slots[k];
            let sce = &chs[t.ch];
            let tc = t.cur_ch & 15;
            let mut pns_count = 0;
            for b in 1..t.nbnd {
                let bi = t.bidx[b];
                let spread = t.pspread[bi];
                if sce.can_pns[bi] == 0 || sce.zeroes[bi] != 0 {
                    continue;
                }
                let was = s.nmr.pns_prev[tc][bi] != 0;
                let bias = if was { NMR_PNS_STAY } else { NMR_PNS_ENTER };
                let mut want = false;
                let mut force_exit = false;
                let ndc = t.nd[b][t.chosen[b]];
                if t.pener[bi] > NMR_PNS_MAX_ET * t.thr_real[bi] {
                    force_exit = true;
                } else if lam > NMR_PNS_HOLE_LAM
                    && ndc * t.thr[bi] / fmax(t.pener[bi], 1e-9) > NMR_PNS_HOLE_FRAC * if was { 0.7 } else { 1.0 }
                    && spread > NMR_PNS_HOLE_SPREAD
                {
                    want = true;
                } else if lam > NMR_PNS_LAM && ndc * t.thr[bi] > NMR_PNS_NDGATE * t.thr_real[bi] * if was { 0.5 } else { 1.0 } {
                    let nmr_pns = fmax(0.0, t.pener[bi] * (1.0 - spread * spread)) / fmax(t.thr[bi], 1e-9);
                    let cost_keep = ndc + lam * t.nb[b][t.chosen[b]] as f32;
                    let cost_pns = nmr_pns + lam * NMR_PNS_BITS as f32;
                    want = cost_pns < cost_keep * bias;
                }
                {
                    let near = t.pener[bi] < 2.0 * t.thr_real[bi];
                    let n = &mut *s.nmr;
                    let ron = &mut n.pns_run_on[tc][bi];
                    let roff = &mut n.pns_run_off[tc][bi];
                    if want {
                        *ron = ron.saturating_add(1);
                        *roff = 0;
                    } else {
                        *roff = roff.saturating_add(1);
                        *ron = 0;
                    }
                    want = if force_exit {
                        was && *roff < 2
                    } else if !was {
                        *ron >= if near { 2 } else { NMR_PNS_ON }
                    } else if near {
                        true
                    } else {
                        *roff < NMR_PNS_OFF
                    };
                }
                if want {
                    t.is_pns[b] = 1;
                    pns_count += 1;
                }
            }
            if pns_count != 0 {
                let mut n = 0;
                for b_ in 0..t.nact {
                    if t.is_pns[t.act[b_]] == 0 {
                        t.act[n] = t.act[b_];
                        n += 1;
                    }
                }
                t.nact = n;
            }
            pns_total += pns_count;
        }
        if pns_total != 0 {
            if rc_global {
                eval_slots(slots, idx, NMR_STEP, lam);
            } else {
                solve_slots(slots, idx, NMR_STEP, destbits - pns_total * NMR_PNS_BITS, 1e-9, 1e4, NMR_ITERS);
            }
        }
    }

    for &k in idx {
        let t = &slots[k];
        let mut now = [0u8; 128];
        for b in 0..t.nbnd {
            if t.is_pns[b] != 0 {
                now[t.bidx[b]] = 1;
            }
        }
        s.nmr.pns_prev[t.cur_ch & 15] = now;
    }
    for &k in idx {
        let t = &slots[k];
        commit_channel(&mut s.nmr.counted, &mut chs[t.ch], t);
    }
}

/// search_for_quantizers_nmr (CBR): channel `ch` of the element `chs`.
pub(crate) fn search_for_quantizers(s: &mut Ctx, chs: &mut [Sce; 2], ch: usize, lambda: f32) {
    let rc_eligible = s.bit_rate > 0;
    let channels = s.channels as i32;
    let rc_rate_frame = (s.bit_rate as f64 * 1024.0 / s.sample_rate as f64) as i32;
    let rc_bmax = (6144 * channels - rc_rate_frame).max(256).min(NMR_CBR_BUF * channels);
    let frame_num = s.frame_num;
    let cur = s.cur_channel;

    s.nmr.counted[cur] = 0;
    {
        let n = &mut *s.nmr;
        if rc_eligible && !n.rc_fill_seeded {
            n.rc_fill = rc_bmax;
            n.rc_fill_seeded = true;
        }
        if rc_eligible && frame_num != n.rc_frame_num {
            if n.rc_frame_num > 0 && n.lam_rc > 0.0 {
                n.rc_fill = (n.rc_fill + rc_rate_frame - s.last_frame_pb_count).clamp(-rc_bmax, rc_bmax);
            }
            n.rc_frame_num = frame_num;
            n.pending = false;
            n.rc_satrun = if n.rc_sat_frame { n.rc_satrun + 1 } else { 0 };
            n.rc_sat_frame = false;
            n.rc_gl = rc_eligible && n.lam_rc > 0.0;
        }
        if frame_num != n.win_frame_num {
            let is_short = chs[ch].ics.window_sequence[0] == EIGHT_SHORT_SEQUENCE;
            n.win_frame_num = frame_num;
            if is_short {
                if n.prev_was_short == 0 {
                    if n.frames_since_short >= NMR_BURST_GAP {
                        n.run_burst = NMR_BURST_GAIN;
                    } else {
                        let mut imb = 0.0f32;
                        if n.lam_long_ema > 0.0 && n.lam_short_ema > 0.0 {
                            imb = clipf(n.lam_short_ema / n.lam_long_ema - 1.0, 0.0, 1.0);
                        }
                        n.run_burst =
                            1.0 + (NMR_SHORT_BOOST - 1.0) * imb * n.frames_since_short as f32 / NMR_BURST_GAP as f32;
                    }
                }
                n.frames_since_short = 0;
            } else {
                n.run_burst = if n.prev_was_short != 0 { n.run_burst.sqrt() } else { 1.0 };
                n.frames_since_short += 1;
            }
            n.prev_was_short = is_short as i32;
        }
    }
    let rc_global = rc_eligible && s.nmr.rc_gl;
    let defer = s.nmr.pair && rc_global;
    let si = if defer && s.nmr.pending { 1 } else { 0 };

    let mut slots = std::mem::take(&mut s.nmr.slots);
    {
        let t = &mut slots[si];
        t.ch = ch;
        if setup_channel(s, &mut chs[ch], t) == 0 {
            bail_channel(&mut chs[ch]);
            t.nbnd = 0;
            t.nact = 0;
        }
    }
    if defer && !s.nmr.pending {
        s.nmr.pending = true;
        s.nmr.slots = slots;
        return;
    }
    let mut idx = [0usize; 2];
    let mut nsl = 0;
    let mut chans = 1;
    if defer {
        s.nmr.pending = false;
        chans = 2;
        if slots[0].nact != 0 {
            idx[nsl] = 0;
            nsl += 1;
        }
        if slots[1].nact != 0 {
            idx[nsl] = 1;
            nsl += 1;
        }
    } else if slots[si].nact != 0 {
        idx[nsl] = si;
        nsl += 1;
    }
    if nsl != 0 {
        solve_group(s, chs, &mut slots, &idx[..nsl], lambda, chans, rc_eligible, rc_global, rc_rate_frame, rc_bmax);
    }
    s.nmr.slots = slots;
}

/// nmr_apply_ms_band
#[allow(clippy::too_many_arguments)]
fn apply_ms_band(s: &mut Ctx, cpe: &mut ChannelElement, w: usize, g: usize, start: usize, len: usize, gl: usize) {
    let cur = s.cur_channel;
    cpe.ms_mask[w * 16 + g] = 1;
    let (c0, c1) = cpe.ch.split_at_mut(1);
    let (p0, p1) = s.psy.ch.split_at_mut(cur + 1);
    for w2 in 0..gl {
        let bi = (w + w2) * 16 + g;
        let off = start + (w + w2) * 128;
        let l = &mut c0[0].coeffs[off..off + len];
        let r = &mut c1[0].coeffs[off..off + len];
        let mut em = 0.0f32;
        let mut es = 0.0f32;
        for i in 0..len {
            let m = (l[i] + r[i]) * 0.5;
            r[i] = m - r[i];
            l[i] = m;
            em += l[i] * l[i];
            es += r[i] * r[i];
        }
        let b0 = &mut p0[cur].psy_bands[bi];
        let b1 = &mut p1[0].psy_bands[bi];
        b0.threshold = fmin(b0.threshold, b1.threshold) * 0.5;
        b1.threshold = b0.threshold;
        b0.energy = em;
        b1.energy = es;
    }
}

/// nmr_is_image_masked: returns (ok, ratio, scale, sr, p).
#[allow(clippy::too_many_arguments)]
fn is_image_masked(
    cpe: &ChannelElement,
    w: usize,
    start: usize,
    len: usize,
    gl: usize,
    ener0: f32,
    ener1: f32,
    dot: f32,
    minthr0: f32,
    minthr1: f32,
) -> (bool, f32, f32, f32, i32) {
    let p: i32 = if dot >= 0.0 { 1 } else { -1 };
    let pf = p as f32;
    let ener01 = ener0 + ener1 + 2.0 * pf * dot;
    if ener01 <= f32::MIN_POSITIVE {
        return (false, f32::MAX, 0.0, 0.0, p);
    }
    let scale = (ener0 / ener01).sqrt();
    let sr = (ener1 / ener0).sqrt();
    let mut img0 = 0.0f32;
    let mut img1 = 0.0f32;
    for w2 in 0..gl {
        let off = start + (w + w2) * 128;
        let l = &cpe.ch[0].coeffs[off..off + len];
        let r = &cpe.ch[1].coeffs[off..off + len];
        for i in 0..len {
            let c = (l[i] + pf * r[i]) * scale;
            let dl = l[i] - c;
            let dr = r[i] - pf * sr * c;
            img0 += dl * dl;
            img1 += dr * dr;
        }
    }
    let ratio = fmax(img0 / fmax(minthr0 * gl as f32, f32::MIN_POSITIVE), img1 / fmax(minthr1 * gl as f32, f32::MIN_POSITIVE));
    (true, ratio, scale, sr, p)
}

/// nmr_apply_is_band
#[allow(clippy::too_many_arguments)]
fn apply_is_band(
    s: &mut Ctx,
    cpe: &mut ChannelElement,
    w: usize,
    g: usize,
    start: usize,
    len: usize,
    gl: usize,
    scale: f32,
    sr: f32,
    p: i32,
    ener0: f32,
    ener1: f32,
) {
    let cur = s.cur_channel;
    let pf = p as f32;
    cpe.is_mask[w * 16 + g] = 1;
    cpe.ch[0].is_ener[w * 16 + g] = scale;
    cpe.ch[1].is_ener[w * 16 + g] = ener0 / ener1;
    cpe.ch[1].band_type[w * 16 + g] = if p > 0 { INTENSITY_BT } else { INTENSITY_BT2 };
    let (c0, c1) = cpe.ch.split_at_mut(1);
    let (p0, p1) = s.psy.ch.split_at_mut(cur + 1);
    for w2 in 0..gl {
        let bi = (w + w2) * 16 + g;
        let off = start + (w + w2) * 128;
        let l = &mut c0[0].coeffs[off..off + len];
        let r = &mut c1[0].coeffs[off..off + len];
        let mut ec = 0.0f32;
        for i in 0..len {
            l[i] = (l[i] + pf * r[i]) * scale;
            r[i] = 0.0;
            ec += l[i] * l[i];
        }
        let b0 = &mut p0[cur].psy_bands[bi];
        let b1 = &mut p1[0].psy_bands[bi];
        b0.threshold = fmin(b0.threshold, b1.threshold / fmax(sr * sr, 1e-9));
        b0.energy = ec;
        b1.energy = 0.0;
    }
}

/// nmr_decide_stereo: per-band L/R, M/S or intensity decision before quantization.
pub(crate) fn decide_stereo(s: &mut Ctx, cpe: &mut ChannelElement) {
    let cur = s.cur_channel;
    let nw = cpe.ch[0].ics.num_windows;
    let freq_mult = s.sample_rate as f32 / (1024.0 / nw as f32) / 2.0;
    let mut is_count = 0;
    let pi_bank = ((cur >> 1) & 7) * 2 + (nw == 8) as usize;
    if s.nmr.sinit[pi_bank] == 0 {
        s.nmr.smode[pi_bank] = [0; 128];
        s.nmr.sema_em[pi_bank] = [0.0; 128];
        s.nmr.sema_img[pi_bank] = [-1.0; 128];
        s.nmr.sinit[pi_bank] = 1;
    }
    let is_ramp = s.nmr.press * clipf((s.nmr.lam_floor - 40.0) / (120.0 - 40.0), 0.0, 1.0);
    let allow_is = s.options.intensity_stereo;
    let mid_side = s.options.mid_side;
    let pidx = (cur >> 1) & 15;
    let decoupled = s.psy.pair_decoupled[pidx] != 0;
    let mut njoint = 0;
    let mut nbands = 0;

    let mut w = 0;
    while w < nw {
        let gl = cpe.ch[0].ics.group_len[w] as usize;
        let mut start = 0usize;
        for g in 0..cpe.ch[0].ics.num_swb {
            let len = cpe.ch[0].ics.swb_sizes[g] as usize;
            let sidx = w * 16 + g;
            let mut ener0 = 0.0f32;
            let mut ener1 = 0.0f32;
            let mut dot = 0.0f32;
            let mut es_tot = 0.0f32;
            let mut em_tot = 0.0f32;
            let mut minthr0 = f32::MAX;
            let mut minthr1 = f32::MAX;
            cpe.is_mask[sidx] = 0;
            cpe.ms_mask[sidx] = 0;
            for w2 in 0..gl {
                let bi = (w + w2) * 16 + g;
                let off = start + (w + w2) * 128;
                let l = &cpe.ch[0].coeffs[off..off + len];
                let r = &cpe.ch[1].coeffs[off..off + len];
                let (mut el, mut er, mut em, mut es, mut d) = (0.0f32, 0.0f32, 0.0f32, 0.0f32, 0.0f32);
                for i in 0..len {
                    let m = (l[i] + r[i]) * 0.5;
                    let sv = m - r[i];
                    el += l[i] * l[i];
                    er += r[i] * r[i];
                    em += m * m;
                    es += sv * sv;
                    d += l[i] * r[i];
                }
                ener0 += el;
                ener1 += er;
                dot += d;
                es_tot += es;
                em_tot += em;
                minthr0 = fmin(minthr0, s.psy.ch[cur].psy_bands[bi].threshold);
                minthr1 = fmin(minthr1, s.psy.ch[cur + 1].psy_bands[bi].threshold);
            }
            let thr_g = fmin(minthr0, minthr1) * gl as f32;
            {
                let mut es_w = es_tot;
                let mut em_w = em_tot;
                let pe = s.nmr.sema_es[pi_bank][sidx];
                let pm = s.nmr.sema_em[pi_bank][sidx];
                if pm > 0.0 {
                    es_w = NMR_SDEC_EMA * pe + (1.0 - NMR_SDEC_EMA) * es_tot;
                    em_w = NMR_SDEC_EMA * pm + (1.0 - NMR_SDEC_EMA) * em_tot;
                }
                if cpe.ch[0].can_pns[sidx] != 0 && cpe.ch[1].can_pns[sidx] != 0 && es_w > NMR_PNS_STEREO_DECORR * em_w {
                    start += len;
                    continue;
                }
            }
            cpe.ch[0].can_pns[sidx] = 0;
            cpe.ch[1].can_pns[sidx] = 0;

            let prev = s.nmr.smode[pi_bank][sidx];
            let eqgate = NMR_MS_EQUIV * if prev == 1 { 1.5 } else { 1.0 };
            let mut imgate = NMR_IS_IMG_GATE * is_ramp * if prev == 2 { NMR_STICKY } else { 1.0 };
            let sfreq = start as f32 * freq_mult;
            if nw != 8 && ener0 > f32::MIN_POSITIVE && ener1 > f32::MIN_POSITIVE {
                let corr = dot / (ener0 * ener1).sqrt();
                if sfreq > NMR_IS_PERC_FREQ && corr.abs() > NMR_IS_PERC_CORR * if prev == 2 { 0.9 } else { 1.0 } {
                    imgate = fmax(imgate, NMR_IS_PERC_GATE * if prev == 2 { NMR_STICKY } else { 1.0 });
                }
            }
            let es_d;
            let em_d;
            {
                let ees = &mut s.nmr.sema_es[pi_bank][sidx];
                let eem = &mut s.nmr.sema_em[pi_bank][sidx];
                if *eem <= 0.0 {
                    *ees = es_tot;
                    *eem = em_tot;
                } else {
                    *ees = NMR_SDEC_EMA * *ees + (1.0 - NMR_SDEC_EMA) * es_tot;
                    *eem = NMR_SDEC_EMA * *eem + (1.0 - NMR_SDEC_EMA) * em_tot;
                }
                es_d = *ees;
                em_d = *eem;
            }
            let bal_ok = fmin(ener0, ener1) > NMR_MS_BALANCE * fmax(ener0, ener1);
            let ms_would =
                mid_side != 0 && (mid_side == 1 || ((es_d < eqgate * em_d || es_tot < NMR_MS_MASK * thr_g) && bal_ok));
            let ms_ok = ms_would && !decoupled;
            let mut img = (false, f32::MAX, 0.0f32, 0.0f32, 1i32);
            let is_cand = sfreq > NMR_IS_LOW_LIMIT && ener0 > f32::MIN_POSITIVE && ener1 > f32::MIN_POSITIVE && {
                img = is_image_masked(cpe, w, start, len, gl, ener0, ener1, dot, minthr0, minthr1);
                img.0
            };
            let (_, imgratio, scale, sr, p) = img;
            let mut is_ok = is_cand;
            if sfreq > NMR_IS_LOW_LIMIT {
                let eim = &mut s.nmr.sema_img[pi_bank][sidx];
                if is_cand {
                    if *eim < 0.0 {
                        *eim = imgratio;
                    } else {
                        *eim = NMR_SDEC_EMA * *eim + (1.0 - NMR_SDEC_EMA) * fmin(imgratio, 100.0 * NMR_IS_IMG_GATE);
                    }
                }
                is_ok = is_cand && *eim >= 0.0 && *eim < imgate;
            }
            njoint += (ms_would || is_ok) as i32;
            nbands += 1;
            {
                let m_ = if is_ok && allow_is {
                    2
                } else if ms_ok || (is_ok && mid_side != 0) {
                    1
                } else {
                    0
                };
                s.nmr.smode[pi_bank][sidx] = m_;
                s.nmr.smode_band[(cur >> 1) & 7][sidx] = m_;
            }
            if is_ok && allow_is {
                apply_is_band(s, cpe, w, g, start, len, gl, scale, sr, p, ener0, ener1);
                is_count += 1;
            } else if ms_ok || (is_ok && mid_side != 0) {
                apply_ms_band(s, cpe, w, g, start, len, gl);
            }
            start += len;
        }
        w += gl;
    }
    cpe.is_mode = is_count != 0;
    if nbands > 0 {
        let r = njoint as f32 / nbands as f32;
        let pj = &mut s.psy.pair_joint[pidx];
        *pj = if *pj > 0.0 { 0.95 * *pj + 0.05 * r } else { r };
        let dec = s.psy.pair_decoupled[pidx] != 0;
        s.psy.pair_decoupled[pidx] = (*pj < if dec { 1.3 * NMR_DECORR_LO } else { NMR_DECORR_LO }) as u8;
    }
}
