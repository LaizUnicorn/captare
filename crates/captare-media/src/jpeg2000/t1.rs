//! Rust port of OpenJPEG 2.5.3 (BSD-2-Clause, Copyright (c) 2002-2014 Universite catholique de Louvain (UCL), Belgium; Copyright (c) 2002-2014 Professor Benoit Macq; and the other OpenJPEG authors), see NOTICE.
//! Tier-1 decoding (t1.c, mqc.c, mqc_inl.h): the MQ and raw bit decoders, the three coding
//! passes and the write-back of decoded code blocks into the tile component.

use anyhow::{bail, Result};

use super::codestream::{Tccp, CBLKSTY_LAZY, CBLKSTY_RESET, CBLKSTY_SEGSYM, CBLKSTY_VSC};
use super::t1_luts::{LUT_CTXNO_SC, LUT_CTXNO_ZC, LUT_SPB};
use super::tcd::{is_subband_area_of_interest, Cblk, TileComp};

/// MQ coder states: (Qe, MPS, index of next state after MPS, after LPS) (`mqc_states`).
static MQC_STATES: [(u32, u32, u8, u8); 94] = [
    (0x5601, 0, 2, 3),
    (0x5601, 1, 3, 2),
    (0x3401, 0, 4, 12),
    (0x3401, 1, 5, 13),
    (0x1801, 0, 6, 18),
    (0x1801, 1, 7, 19),
    (0x0ac1, 0, 8, 24),
    (0x0ac1, 1, 9, 25),
    (0x0521, 0, 10, 58),
    (0x0521, 1, 11, 59),
    (0x0221, 0, 76, 66),
    (0x0221, 1, 77, 67),
    (0x5601, 0, 14, 13),
    (0x5601, 1, 15, 12),
    (0x5401, 0, 16, 28),
    (0x5401, 1, 17, 29),
    (0x4801, 0, 18, 28),
    (0x4801, 1, 19, 29),
    (0x3801, 0, 20, 28),
    (0x3801, 1, 21, 29),
    (0x3001, 0, 22, 34),
    (0x3001, 1, 23, 35),
    (0x2401, 0, 24, 36),
    (0x2401, 1, 25, 37),
    (0x1c01, 0, 26, 40),
    (0x1c01, 1, 27, 41),
    (0x1601, 0, 58, 42),
    (0x1601, 1, 59, 43),
    (0x5601, 0, 30, 29),
    (0x5601, 1, 31, 28),
    (0x5401, 0, 32, 28),
    (0x5401, 1, 33, 29),
    (0x5101, 0, 34, 30),
    (0x5101, 1, 35, 31),
    (0x4801, 0, 36, 32),
    (0x4801, 1, 37, 33),
    (0x3801, 0, 38, 34),
    (0x3801, 1, 39, 35),
    (0x3401, 0, 40, 36),
    (0x3401, 1, 41, 37),
    (0x3001, 0, 42, 38),
    (0x3001, 1, 43, 39),
    (0x2801, 0, 44, 38),
    (0x2801, 1, 45, 39),
    (0x2401, 0, 46, 40),
    (0x2401, 1, 47, 41),
    (0x2201, 0, 48, 42),
    (0x2201, 1, 49, 43),
    (0x1c01, 0, 50, 44),
    (0x1c01, 1, 51, 45),
    (0x1801, 0, 52, 46),
    (0x1801, 1, 53, 47),
    (0x1601, 0, 54, 48),
    (0x1601, 1, 55, 49),
    (0x1401, 0, 56, 50),
    (0x1401, 1, 57, 51),
    (0x1201, 0, 58, 52),
    (0x1201, 1, 59, 53),
    (0x1101, 0, 60, 54),
    (0x1101, 1, 61, 55),
    (0x0ac1, 0, 62, 56),
    (0x0ac1, 1, 63, 57),
    (0x09c1, 0, 64, 58),
    (0x09c1, 1, 65, 59),
    (0x08a1, 0, 66, 60),
    (0x08a1, 1, 67, 61),
    (0x0521, 0, 68, 62),
    (0x0521, 1, 69, 63),
    (0x0441, 0, 70, 64),
    (0x0441, 1, 71, 65),
    (0x02a1, 0, 72, 66),
    (0x02a1, 1, 73, 67),
    (0x0221, 0, 74, 68),
    (0x0221, 1, 75, 69),
    (0x0141, 0, 76, 70),
    (0x0141, 1, 77, 71),
    (0x0111, 0, 78, 72),
    (0x0111, 1, 79, 73),
    (0x0085, 0, 80, 74),
    (0x0085, 1, 81, 75),
    (0x0049, 0, 82, 76),
    (0x0049, 1, 83, 77),
    (0x0025, 0, 84, 78),
    (0x0025, 1, 85, 79),
    (0x0015, 0, 86, 80),
    (0x0015, 1, 87, 81),
    (0x0009, 0, 88, 82),
    (0x0009, 1, 89, 83),
    (0x0005, 0, 90, 84),
    (0x0005, 1, 91, 85),
    (0x0001, 0, 90, 86),
    (0x0001, 1, 91, 87),
    (0x5601, 0, 92, 92),
    (0x5601, 1, 93, 93),
];

const SIGMA_0: u32 = 1 << 0;
const SIGMA_1: u32 = 1 << 1;
const SIGMA_2: u32 = 1 << 2;
const SIGMA_3: u32 = 1 << 3;
const SIGMA_4: u32 = 1 << 4;
const SIGMA_5: u32 = 1 << 5;
const SIGMA_7: u32 = 1 << 7;
const SIGMA_15: u32 = 1 << 15;
const SIGMA_16: u32 = 1 << 16;
const SIGMA_17: u32 = 1 << 17;
const CHI_0_I: u32 = 18;
const CHI_1_I: u32 = 19;
const CHI_2_I: u32 = 22;
const CHI_5_I: u32 = 31;
const MU_0: u32 = 1 << 20;
const PI_0: u32 = 1 << 21;
const PI_1: u32 = 1 << 24;
const PI_2: u32 = 1 << 27;
const PI_3: u32 = 1 << 30;
const PI_ALL: u32 = PI_0 | PI_1 | PI_2 | PI_3;
const NEIGHBOURS: u32 = SIGMA_0 | SIGMA_1 | SIGMA_2 | SIGMA_3 | SIGMA_5 | (1 << 6) | SIGMA_7 | (1 << 8);

const CTXNO_MAG: usize = 14;
const CTXNO_AGG: usize = 17;
const CTXNO_UNI: usize = 18;
const NUMCTXS: usize = 19;

/// MQ / raw decoder over one segment. Bytes at or past the segment end read as 0xFF, which is
/// what OpenJPEG's temporary 0xFFFF sentinel after each segment produces.
struct Mqc<'a> {
    data: &'a [u8],
    bp: usize,
    a: u32,
    c: u32,
    ct: u32,
    ctx: [u8; NUMCTXS],
}

impl<'a> Mqc<'a> {
    #[inline(always)]
    fn byte(&self, i: usize) -> u32 {
        match self.data.get(i) {
            Some(&b) => u32::from(b),
            None => 0xFF,
        }
    }

    /// `opj_mqc_init_dec`.
    fn init(&mut self, data: &'a [u8]) {
        self.data = data;
        self.bp = 0;
        self.c = if data.is_empty() { 0xFF << 16 } else { self.byte(0) << 16 };
        self.ct = 0;
        self.bytein();
        self.c <<= 7;
        self.ct = self.ct.wrapping_sub(7);
        self.a = 0x8000;
    }

    /// `opj_mqc_raw_init_dec`.
    fn raw_init(&mut self, data: &'a [u8]) {
        self.data = data;
        self.bp = 0;
        self.c = 0;
        self.ct = 0;
    }

    #[inline(always)]
    fn bytein(&mut self) {
        let l_c = self.byte(self.bp + 1);
        if self.byte(self.bp) == 0xFF {
            if l_c > 0x8F {
                self.c = self.c.wrapping_add(0xFF00);
                self.ct = 8;
            } else {
                self.bp += 1;
                self.c = self.c.wrapping_add(l_c << 9);
                self.ct = 7;
            }
        } else {
            self.bp += 1;
            self.c = self.c.wrapping_add(l_c << 8);
            self.ct = 8;
        }
    }

    #[inline(always)]
    fn renorm(&mut self) {
        loop {
            if self.ct == 0 {
                self.bytein();
            }
            self.a <<= 1;
            self.c <<= 1;
            self.ct = self.ct.wrapping_sub(1);
            if self.a >= 0x8000 {
                break;
            }
        }
    }

    /// `opj_mqc_decode`.
    #[inline(always)]
    fn decode(&mut self, cx: usize) -> u32 {
        let st = self.ctx[cx] as usize;
        let (qe, mps, nmps, nlps) = MQC_STATES[st];
        self.a = self.a.wrapping_sub(qe);
        let d;
        if (self.c >> 16) < qe {
            if self.a < qe {
                self.a = qe;
                d = mps;
                self.ctx[cx] = nmps;
            } else {
                self.a = qe;
                d = mps ^ 1;
                self.ctx[cx] = nlps;
            }
            self.renorm();
        } else {
            self.c = self.c.wrapping_sub(qe << 16);
            if self.a & 0x8000 == 0 {
                if self.a < qe {
                    d = mps ^ 1;
                    self.ctx[cx] = nlps;
                } else {
                    d = mps;
                    self.ctx[cx] = nmps;
                }
                self.renorm();
            } else {
                d = mps;
            }
        }
        d
    }

    /// `opj_mqc_raw_decode`.
    #[inline(always)]
    fn raw_decode(&mut self) -> u32 {
        if self.ct == 0 {
            if self.c == 0xFF {
                if self.byte(self.bp) > 0x8F {
                    self.c = 0xFF;
                    self.ct = 8;
                } else {
                    self.c = self.byte(self.bp);
                    self.bp += 1;
                    self.ct = 7;
                }
            } else {
                self.c = self.byte(self.bp);
                self.bp += 1;
                self.ct = 8;
            }
        }
        self.ct -= 1;
        (self.c >> self.ct) & 1
    }

    /// `opj_mqc_resetstates` + the three `opj_mqc_setstate` calls of the decoder.
    fn reset_states(&mut self) {
        self.ctx = [0; NUMCTXS];
        self.ctx[CTXNO_UNI] = 46 << 1;
        self.ctx[CTXNO_AGG] = 3 << 1;
        self.ctx[0] = 4 << 1;
    }
}

/// Tier-1 working state (`opj_t1_t`), reused across code blocks.
pub(super) struct T1 {
    data: Vec<i32>,
    flags: Vec<u32>,
    w: usize,
    h: usize,
    cblkbuf: Vec<u8>,
}

impl T1 {
    pub(super) fn new() -> Self {
        T1 { data: Vec::new(), flags: Vec::new(), w: 0, h: 0, cblkbuf: Vec::new() }
    }

    /// `opj_t1_allocate_buffers`.
    fn allocate_buffers(&mut self, w: usize, h: usize) {
        self.data.clear();
        self.data.resize(w * h, 0);
        let stride = w + 2;
        let flags_height = h.div_ceil(4);
        self.flags.clear();
        self.flags.resize((flags_height + 2) * stride, 0);
        for f in &mut self.flags[..stride] {
            *f = PI_ALL;
        }
        let last = (flags_height + 1) * stride;
        for f in &mut self.flags[last..last + stride] {
            *f = PI_ALL;
        }
        if !h.is_multiple_of(4) {
            let v = match h % 4 {
                1 => PI_1 | PI_2 | PI_3,
                2 => PI_2 | PI_3,
                _ => PI_3,
            };
            let row = flags_height * stride;
            for f in &mut self.flags[row..row + stride] {
                *f = v;
            }
        }
        self.w = w;
        self.h = h;
    }

    #[inline(always)]
    fn sc_index(&self, f: u32, fi: usize, ci: u32) -> usize {
        let pf = self.flags[fi - 1];
        let nf = self.flags[fi + 1];
        let s = 3 * ci;
        let mut lu = (f >> s) & (SIGMA_1 | SIGMA_3 | SIGMA_5 | SIGMA_7);
        lu |= (pf >> (CHI_1_I + s)) & 1;
        lu |= (nf >> (CHI_1_I - 2 + s)) & (1 << 2);
        if ci == 0 {
            lu |= (f >> (CHI_0_I - 4)) & (1 << 4);
        } else {
            lu |= (f >> (CHI_1_I - 4 + (ci - 1) * 3)) & (1 << 4);
        }
        lu |= (f >> (CHI_2_I - 6 + s)) & (1 << 6);
        lu as usize
    }

    /// `opj_t1_update_flags`: `flags` is the (local copy of the) word at `fi`.
    #[inline(always)]
    fn update_flags(&mut self, flags: &mut u32, fi: usize, ci: u32, s: u32, vsc: bool) {
        let stride = self.w + 2;
        let sh = 3 * ci;
        self.flags[fi - 1] |= SIGMA_5 << sh;
        *flags |= ((s << CHI_1_I) | SIGMA_4) << sh;
        self.flags[fi + 1] |= SIGMA_3 << sh;
        if ci == 0 && !vsc {
            let north = fi - stride;
            self.flags[north] |= (s << CHI_5_I) | SIGMA_16;
            self.flags[north - 1] |= SIGMA_17;
            self.flags[north + 1] |= SIGMA_15;
        }
        if ci == 3 {
            let south = fi + stride;
            self.flags[south] |= (s << CHI_0_I) | SIGMA_1;
            self.flags[south - 1] |= SIGMA_2;
            self.flags[south + 1] |= SIGMA_0;
        }
    }

    /// Significance propagation step, MQ mode.
    #[allow(clippy::too_many_arguments)]
    #[inline(always)]
    fn sig_step_mqc(
        &mut self,
        mqc: &mut Mqc,
        zc: &[u8],
        flags: &mut u32,
        fi: usize,
        di: usize,
        ci: u32,
        oph: i32,
        vsc: bool,
    ) {
        let s = 3 * ci;
        if (*flags & ((SIGMA_4 | PI_0) << s)) == 0 && (*flags & (NEIGHBOURS << s)) != 0 {
            let ctx = zc[((*flags >> s) & NEIGHBOURS) as usize] as usize;
            if mqc.decode(ctx) != 0 {
                let lu = self.sc_index(*flags, fi, ci);
                let v = mqc.decode(LUT_CTXNO_SC[lu] as usize) ^ u32::from(LUT_SPB[lu]);
                self.data[di] = if v != 0 { -oph } else { oph };
                self.update_flags(flags, fi, ci, v, vsc);
            }
            *flags |= PI_0 << s;
        }
    }

    /// `opj_t1_dec_sigpass_mqc`.
    fn sigpass_mqc(&mut self, mqc: &mut Mqc, zc: &[u8], bpno: i32, vsc: bool) {
        let one = 1i32 << bpno;
        let half = one >> 1;
        let oph = one | half;
        let w = self.w;
        let h = self.h;
        let mut fi = w + 3;
        let mut di = 0usize;
        let mut k = 0usize;
        while k < (h & !3) {
            for _ in 0..w {
                let mut flags = self.flags[fi];
                if flags != 0 {
                    self.sig_step_mqc(mqc, zc, &mut flags, fi, di, 0, oph, vsc);
                    self.sig_step_mqc(mqc, zc, &mut flags, fi, di + w, 1, oph, false);
                    self.sig_step_mqc(mqc, zc, &mut flags, fi, di + 2 * w, 2, oph, false);
                    self.sig_step_mqc(mqc, zc, &mut flags, fi, di + 3 * w, 3, oph, false);
                    self.flags[fi] = flags;
                }
                fi += 1;
                di += 1;
            }
            k += 4;
            di += 3 * w;
            fi += 2;
        }
        if k < h {
            for _ in 0..w {
                for j in 0..(h - k) {
                    let mut flags = self.flags[fi];
                    self.sig_step_mqc(mqc, zc, &mut flags, fi, di + j * w, j as u32, oph, vsc);
                    self.flags[fi] = flags;
                }
                fi += 1;
                di += 1;
            }
        }
    }

    /// Significance propagation step, raw (bypass) mode; works on the flags in place.
    #[inline(always)]
    fn sig_step_raw(&mut self, mqc: &mut Mqc, fi: usize, di: usize, ci: u32, oph: i32, vsc: bool) {
        let s = 3 * ci;
        let flags = self.flags[fi];
        if (flags & ((SIGMA_4 | PI_0) << s)) == 0 && (flags & (NEIGHBOURS << s)) != 0 {
            if mqc.raw_decode() != 0 {
                let v = mqc.raw_decode();
                self.data[di] = if v != 0 { -oph } else { oph };
                let mut f = self.flags[fi];
                self.update_flags(&mut f, fi, ci, v, vsc);
                self.flags[fi] = f;
            }
            self.flags[fi] |= PI_0 << s;
        }
    }

    /// `opj_t1_dec_sigpass_raw`.
    fn sigpass_raw(&mut self, mqc: &mut Mqc, bpno: i32, vsc: bool) {
        let one = 1i32 << bpno;
        let half = one >> 1;
        let oph = one | half;
        let w = self.w;
        let h = self.h;
        let mut fi = w + 3;
        let mut di = 0usize;
        let mut k = 0usize;
        while k < (h & !3) {
            for _ in 0..w {
                if self.flags[fi] != 0 {
                    self.sig_step_raw(mqc, fi, di, 0, oph, vsc);
                    self.sig_step_raw(mqc, fi, di + w, 1, oph, false);
                    self.sig_step_raw(mqc, fi, di + 2 * w, 2, oph, false);
                    self.sig_step_raw(mqc, fi, di + 3 * w, 3, oph, false);
                }
                fi += 1;
                di += 1;
            }
            k += 4;
            fi += 2;
            di += 3 * w;
        }
        if k < h {
            for _ in 0..w {
                for j in 0..(h - k) {
                    self.sig_step_raw(mqc, fi, di + j * w, j as u32, oph, vsc);
                }
                fi += 1;
                di += 1;
            }
        }
    }

    /// Magnitude refinement step, MQ mode.
    #[inline(always)]
    fn ref_step_mqc(&mut self, mqc: &mut Mqc, flags: &mut u32, di: usize, ci: u32, poshalf: i32) {
        let s = 3 * ci;
        if (*flags & ((SIGMA_4 | PI_0) << s)) == (SIGMA_4 << s) {
            let f = *flags >> s;
            let tmp = if f & NEIGHBOURS != 0 { CTXNO_MAG + 1 } else { CTXNO_MAG };
            let ctx = if f & MU_0 != 0 { CTXNO_MAG + 2 } else { tmp };
            let v = mqc.decode(ctx);
            let d = self.data[di];
            self.data[di] = if (v ^ u32::from(d < 0)) != 0 {
                d.wrapping_add(poshalf)
            } else {
                d.wrapping_sub(poshalf)
            };
            *flags |= MU_0 << s;
        }
    }

    /// `opj_t1_dec_refpass_mqc`.
    fn refpass_mqc(&mut self, mqc: &mut Mqc, bpno: i32) {
        let one = 1i32 << bpno;
        let poshalf = one >> 1;
        let w = self.w;
        let h = self.h;
        let mut fi = w + 3;
        let mut di = 0usize;
        let mut k = 0usize;
        while k < (h & !3) {
            for _ in 0..w {
                let mut flags = self.flags[fi];
                if flags != 0 {
                    self.ref_step_mqc(mqc, &mut flags, di, 0, poshalf);
                    self.ref_step_mqc(mqc, &mut flags, di + w, 1, poshalf);
                    self.ref_step_mqc(mqc, &mut flags, di + 2 * w, 2, poshalf);
                    self.ref_step_mqc(mqc, &mut flags, di + 3 * w, 3, poshalf);
                    self.flags[fi] = flags;
                }
                fi += 1;
                di += 1;
            }
            k += 4;
            di += 3 * w;
            fi += 2;
        }
        if k < h {
            for _ in 0..w {
                for j in 0..(h - k) {
                    let mut flags = self.flags[fi];
                    self.ref_step_mqc(mqc, &mut flags, di + j * w, j as u32, poshalf);
                    self.flags[fi] = flags;
                }
                fi += 1;
                di += 1;
            }
        }
    }

    /// Magnitude refinement step, raw mode.
    #[inline(always)]
    fn ref_step_raw(&mut self, mqc: &mut Mqc, fi: usize, di: usize, ci: u32, poshalf: i32) {
        let s = 3 * ci;
        if (self.flags[fi] & ((SIGMA_4 | PI_0) << s)) == (SIGMA_4 << s) {
            let v = mqc.raw_decode();
            let d = self.data[di];
            self.data[di] = if (v ^ u32::from(d < 0)) != 0 {
                d.wrapping_add(poshalf)
            } else {
                d.wrapping_sub(poshalf)
            };
            self.flags[fi] |= MU_0 << s;
        }
    }

    /// `opj_t1_dec_refpass_raw`.
    fn refpass_raw(&mut self, mqc: &mut Mqc, bpno: i32) {
        let one = 1i32 << bpno;
        let poshalf = one >> 1;
        let w = self.w;
        let h = self.h;
        let mut fi = w + 3;
        let mut di = 0usize;
        let mut k = 0usize;
        while k < (h & !3) {
            for _ in 0..w {
                if self.flags[fi] != 0 {
                    self.ref_step_raw(mqc, fi, di, 0, poshalf);
                    self.ref_step_raw(mqc, fi, di + w, 1, poshalf);
                    self.ref_step_raw(mqc, fi, di + 2 * w, 2, poshalf);
                    self.ref_step_raw(mqc, fi, di + 3 * w, 3, poshalf);
                }
                fi += 1;
                di += 1;
            }
            k += 4;
            fi += 2;
            di += 3 * w;
        }
        if k < h {
            for _ in 0..w {
                for j in 0..(h - k) {
                    self.ref_step_raw(mqc, fi, di + j * w, j as u32, poshalf);
                }
                fi += 1;
                di += 1;
            }
        }
    }

    /// Cleanup step (`opj_t1_dec_clnpass_step_macro`).
    #[allow(clippy::too_many_arguments)]
    #[inline(always)]
    fn cln_step(
        &mut self,
        mqc: &mut Mqc,
        zc: &[u8],
        check_flags: bool,
        partial: bool,
        flags: &mut u32,
        fi: usize,
        di: usize,
        ci: u32,
        oph: i32,
        vsc: bool,
    ) {
        let s = 3 * ci;
        if !check_flags || (*flags & ((SIGMA_4 | PI_0) << s)) == 0 {
            if !partial {
                let ctx = zc[((*flags >> s) & NEIGHBOURS) as usize] as usize;
                if mqc.decode(ctx) == 0 {
                    return;
                }
            }
            let lu = self.sc_index(*flags, fi, ci);
            let v = mqc.decode(LUT_CTXNO_SC[lu] as usize) ^ u32::from(LUT_SPB[lu]);
            self.data[di] = if v != 0 { -oph } else { oph };
            self.update_flags(flags, fi, ci, v, vsc);
        }
    }

    /// `opj_t1_dec_clnpass` (with the segmentation symbol check).
    fn clnpass(&mut self, mqc: &mut Mqc, zc: &[u8], bpno: i32, vsc: bool, segsym: bool) {
        let one = 1i32 << bpno;
        let half = one >> 1;
        let oph = one | half;
        let w = self.w;
        let h = self.h;
        let mut fi = w + 3;
        let mut di = 0usize;
        let mut k = 0usize;
        while k < (h & !3) {
            for _ in 0..w {
                let mut flags = self.flags[fi];
                if flags == 0 {
                    if mqc.decode(CTXNO_AGG) == 0 {
                        fi += 1;
                        di += 1;
                        continue;
                    }
                    let r1 = mqc.decode(CTXNO_UNI);
                    let r2 = mqc.decode(CTXNO_UNI);
                    let runlen = (r1 << 1) | r2;
                    for ci in runlen..4 {
                        let d = di + ci as usize * w;
                        let v = vsc && ci == 0;
                        self.cln_step(mqc, zc, false, ci == runlen, &mut flags, fi, d, ci, oph, v);
                    }
                } else {
                    self.cln_step(mqc, zc, true, false, &mut flags, fi, di, 0, oph, vsc);
                    self.cln_step(mqc, zc, true, false, &mut flags, fi, di + w, 1, oph, false);
                    self.cln_step(mqc, zc, true, false, &mut flags, fi, di + 2 * w, 2, oph, false);
                    self.cln_step(mqc, zc, true, false, &mut flags, fi, di + 3 * w, 3, oph, false);
                }
                self.flags[fi] = flags & !PI_ALL;
                fi += 1;
                di += 1;
            }
            k += 4;
            di += 3 * w;
            fi += 2;
        }
        if k < h {
            for _ in 0..w {
                for j in 0..(h - k) {
                    let mut flags = self.flags[fi];
                    let d = di + j * w;
                    self.cln_step(mqc, zc, true, false, &mut flags, fi, d, j as u32, oph, vsc);
                    self.flags[fi] = flags;
                }
                self.flags[fi] &= !PI_ALL;
                fi += 1;
                di += 1;
            }
        }
        if segsym {
            for _ in 0..4 {
                mqc.decode(CTXNO_UNI);
            }
        }
    }

    /// `opj_t1_decode_cblk`. `false` stands for OpenJPEG's fatal failure.
    fn decode_cblk(
        &mut self,
        cblk: &Cblk,
        tile_data: &[u8],
        orient: u32,
        roishift: u32,
        cblksty: u32,
    ) -> bool {
        let w = (cblk.x1 - cblk.x0) as u32 as usize;
        let h = (cblk.y1 - cblk.y0) as u32 as usize;
        self.allocate_buffers(w, h);
        let mut bpno_plus_one = roishift.wrapping_add(cblk.numbps) as i32;
        if bpno_plus_one >= 31 {
            return false;
        }
        let zc = &LUT_CTXNO_ZC[(orient as usize) << 9..((orient as usize) << 9) + 512];
        let mut mqc = Mqc { data: &[], bp: 0, a: 0, c: 0, ct: 0, ctx: [0; NUMCTXS] };
        mqc.reset_states();
        if cblk.corrupted {
            return true;
        }
        let mut cblkbuf = std::mem::take(&mut self.cblkbuf);
        let cblkdata: &[u8] = if cblk.chunks.len() > 1 {
            cblkbuf.clear();
            for &(off, len) in &cblk.chunks {
                match tile_data.get(off..off + len as usize) {
                    Some(s) => cblkbuf.extend_from_slice(s),
                    None => {
                        self.cblkbuf = cblkbuf;
                        return false;
                    }
                }
            }
            &cblkbuf
        } else if cblk.chunks.len() == 1 {
            let (off, len) = cblk.chunks[0];
            match tile_data.get(off..off + len as usize) {
                Some(s) => s,
                None => {
                    self.cblkbuf = cblkbuf;
                    return false;
                }
            }
        } else {
            self.cblkbuf = cblkbuf;
            return true;
        };
        let lazy = cblksty & CBLKSTY_LAZY != 0;
        let reset = cblksty & CBLKSTY_RESET != 0;
        let vsc = cblksty & CBLKSTY_VSC != 0;
        let segsym = cblksty & CBLKSTY_SEGSYM != 0;
        let mut passtype = 2u32;
        let mut index = 0usize;
        for seg in cblk.segs.iter().take(cblk.real_num_segs as usize) {
            let raw = bpno_plus_one <= (cblk.numbps as i32).wrapping_sub(4) && passtype < 2 && lazy;
            let start = index.min(cblkdata.len());
            let end = index.saturating_add(seg.len as usize).min(cblkdata.len());
            let segdata = &cblkdata[start..end];
            if raw {
                mqc.raw_init(segdata);
            } else {
                mqc.init(segdata);
            }
            index = index.saturating_add(seg.len as usize);
            let mut passno = 0u32;
            while passno < seg.real_num_passes && bpno_plus_one >= 1 {
                match passtype {
                    0 => {
                        if raw {
                            self.sigpass_raw(&mut mqc, bpno_plus_one, vsc);
                        } else {
                            self.sigpass_mqc(&mut mqc, zc, bpno_plus_one, vsc);
                        }
                    }
                    1 => {
                        if raw {
                            self.refpass_raw(&mut mqc, bpno_plus_one);
                        } else {
                            self.refpass_mqc(&mut mqc, bpno_plus_one);
                        }
                    }
                    _ => self.clnpass(&mut mqc, zc, bpno_plus_one, vsc, segsym),
                }
                if reset && !raw {
                    mqc.reset_states();
                }
                passtype += 1;
                if passtype == 3 {
                    passtype = 0;
                    bpno_plus_one -= 1;
                }
                passno += 1;
            }
        }
        self.cblkbuf = cblkbuf;
        true
    }
}

/// `opj_t1_decode_cblks` with whole-tile decoding: decodes every code block of a tile component
/// and writes the coefficients into its data (dequantised `f32` bit patterns for the 9/7 path).
pub(super) fn decode_cblks(
    t1: &mut T1,
    tilec: &mut TileComp,
    tccp: &Tccp,
    tile_data: &[u8],
    img: (u32, u32, u32, u32),
    dxdy: (u32, u32),
) -> Result<()> {
    if cblksty_is_ht(tccp.cblksty) {
        bail!("JPEG 2000: HTJ2K (high-throughput) code blocks are not supported");
    }
    let min = tilec.minimum_num_resolutions as usize;
    if min == 0 || min > tilec.resolutions.len() {
        bail!("JPEG 2000: invalid resolution count");
    }
    let full = &tilec.resolutions[min - 1];
    let tile_w = (full.x1 - full.x0) as u32 as usize;
    let tile_h = (full.y1 - full.y0) as u32 as usize;
    let roishift = tccp.roishift;
    let interest = |tilec: &TileComp, resno: usize, bandno: u32, x0: i32, y0: i32, x1: i32, y1: i32| {
        is_subband_area_of_interest(
            tilec,
            tccp.qmfbid,
            img,
            dxdy,
            resno as u32,
            bandno,
            (x0 as u32, y0 as u32, x1 as u32, y1 as u32),
        )
    };
    let mut skip_prec: Vec<Vec<Vec<bool>>> = Vec::new();
    let mut skip_cblk: Vec<Vec<Vec<Vec<bool>>>> = Vec::new();
    for resno in 0..min {
        let res = &tilec.resolutions[resno];
        let nprec = res.pw as usize * res.ph as usize;
        let mut rp = Vec::new();
        let mut rc = Vec::new();
        for band in &res.bands {
            let mut bp = Vec::new();
            let mut bc = Vec::new();
            for prec in band.precincts.iter().take(nprec) {
                bp.push(!interest(tilec, resno, band.bandno, prec.x0, prec.y0, prec.x1, prec.y1));
                bc.push(
                    prec.cblks
                        .iter()
                        .map(|c| !interest(tilec, resno, band.bandno, c.x0, c.y0, c.x1, c.y1))
                        .collect::<Vec<bool>>(),
                );
            }
            rp.push(bp);
            rc.push(bc);
        }
        skip_prec.push(rp);
        skip_cblk.push(rc);
    }
    let TileComp { resolutions, data, .. } = tilec;
    for resno in 0..min {
        let (prev_w, prev_h) = if resno > 0 {
            let p = &resolutions[resno - 1];
            ((p.x1 - p.x0) as i64, (p.y1 - p.y0) as i64)
        } else {
            (0, 0)
        };
        let res = &resolutions[resno];
        let nprec = res.pw as usize * res.ph as usize;
        for (bi, band) in res.bands.iter().enumerate() {
            for (pi, prec) in band.precincts.iter().take(nprec).enumerate() {
                if skip_prec[resno][bi][pi] {
                    continue;
                }
                for (ci, cblk) in prec.cblks.iter().enumerate() {
                    if skip_cblk[resno][bi][pi][ci] {
                        continue;
                    }
                    if !t1.decode_cblk(cblk, tile_data, band.bandno, roishift as u32, tccp.cblksty)
                    {
                        bail!(
                            "JPEG 2000: code block of {} bit planes is too deep to decode",
                            roishift as u32 as u64 + cblk.numbps as u64
                        );
                    }
                    let mut x = cblk.x0 as i64 - band.x0 as i64;
                    let mut y = cblk.y0 as i64 - band.y0 as i64;
                    if band.bandno & 1 != 0 {
                        x += prev_w;
                    }
                    if band.bandno & 2 != 0 {
                        y += prev_h;
                    }
                    let cw = t1.w;
                    let ch = t1.h;
                    if cw == 0 || ch == 0 {
                        continue;
                    }
                    if x < 0
                        || y < 0
                        || x as usize + cw > tile_w
                        || y as usize + ch > tile_h
                        || data.len() < tile_w * tile_h
                    {
                        bail!("JPEG 2000: code block outside its tile component");
                    }
                    let datap = &mut t1.data;
                    if roishift != 0 {
                        if roishift >= 31 {
                            datap.iter_mut().for_each(|v| *v = 0);
                        } else {
                            let thresh = 1i32 << roishift;
                            for v in datap.iter_mut() {
                                let val = *v;
                                let mut mag = val.wrapping_abs();
                                if mag >= thresh {
                                    mag >>= roishift;
                                    *v = if val < 0 { -mag } else { mag };
                                }
                            }
                        }
                    }
                    let (x, y) = (x as usize, y as usize);
                    if tccp.qmfbid == 1 {
                        for j in 0..ch {
                            let out = &mut data[(y + j) * tile_w + x..(y + j) * tile_w + x + cw];
                            for (o, i) in out.iter_mut().zip(&datap[j * cw..j * cw + cw]) {
                                *o = *i / 2;
                            }
                        }
                    } else {
                        let stepsize = 0.5f32 * band.stepsize;
                        for j in 0..ch {
                            let out = &mut data[(y + j) * tile_w + x..(y + j) * tile_w + x + cw];
                            for (o, i) in out.iter_mut().zip(&datap[j * cw..j * cw + cw]) {
                                *o = (*i as f32 * stepsize).to_bits() as i32;
                            }
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

/// Whether a code-block style asks for HTJ2K (Part 15) code blocks.
pub(super) fn cblksty_is_ht(cblksty: u32) -> bool {
    cblksty & 0x40 != 0
}
