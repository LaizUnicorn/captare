//! Rust port of OpenJPEG 2.5.3 (BSD-2-Clause, Copyright (c) 2002-2014 Universite catholique de Louvain (UCL), Belgium; Copyright (c) 2002-2014 Professor Benoit Macq; and the other OpenJPEG authors), see NOTICE.
//! Inverse discrete wavelet transforms (dwt.c): reversible 5/3 and irreversible 9/7, whole tile.
//!
//! OpenJPEG's x86-64 build runs SSE2 code: the 5/3 vertical pass works on 8 columns at a time
//! with slightly different (but here reproduced) boundary formulas, and the 9/7 transform works
//! on 8 lanes of `f32`. All integer arithmetic wraps like the C code does in practice.

use anyhow::{bail, Result};

use super::tcd::Resolution;

/// Columns processed together by OpenJPEG's SSE2 5/3 vertical pass (`PARALLEL_COLS_53`).
const COLS_53: usize = 8;

fn res_w(r: &Resolution) -> usize {
    (r.x1 - r.x0) as u32 as usize
}

fn res_h(r: &Resolution) -> usize {
    (r.y1 - r.y0) as u32 as usize
}

/// `opj_dwt_max_resolution`.
fn max_resolution(res: &[Resolution], numres: usize) -> usize {
    let mut mr = 0;
    for r in res.iter().take(numres).skip(1) {
        mr = mr.max(res_w(r)).max(res_h(r));
    }
    mr
}

/// Checks that `numres` levels fit the resolution list and the data buffer.
fn check_levels(res: &[Resolution], numres: usize, w: usize, data_len: usize) -> Result<()> {
    if numres > res.len() || numres == 0 {
        bail!("JPEG 2000: wavelet levels exceed the resolutions of the tile component");
    }
    for r in &res[..numres] {
        let rw = res_w(r);
        let rh = res_h(r);
        if rw > w || (rh > 0 && (rh - 1) * w + rw > data_len) {
            bail!("JPEG 2000: resolution larger than the tile component");
        }
    }
    Ok(())
}

#[inline(always)]
fn add(a: i32, b: i32) -> i32 {
    a.wrapping_add(b)
}

#[inline(always)]
fn sub(a: i32, b: i32) -> i32 {
    a.wrapping_sub(b)
}

/// `opj_dwt_decode_tile`: inverse 5/3 transform of a whole tile component.
pub(super) fn decode_53(
    res: &[Resolution],
    min_num_res: usize,
    data: &mut [i32],
    numres: u32,
) -> Result<()> {
    let numres = numres as usize;
    if min_num_res == 0 || min_num_res > res.len() {
        bail!("JPEG 2000: invalid resolution count");
    }
    let w = res_w(&res[min_num_res - 1]);
    if numres == 1 || w == 0 {
        return Ok(());
    }
    check_levels(res, numres, w, data.len())?;
    let mut tmp = vec![0i32; max_resolution(res, numres) * COLS_53 + COLS_53];
    let mut rw = res_w(&res[0]);
    let mut rh = res_h(&res[0]);
    for r in &res[1..numres] {
        let sn_h = rw;
        let sn_v = rh;
        rw = res_w(r);
        rh = res_h(r);
        let cas_h = r.x0 % 2;
        for j in 0..rh {
            let row = &mut data[j * w..j * w + rw];
            idwt53_h(&mut tmp, row, sn_h, cas_h);
        }
        let cas_v = r.y0 % 2;
        let mut j = 0;
        while j + COLS_53 <= rw {
            idwt53_v(&mut tmp, data, j, w, sn_v, rh, cas_v, COLS_53);
            j += COLS_53;
        }
        if j < rw {
            idwt53_v(&mut tmp, data, j, w, sn_v, rh, cas_v, rw - j);
        }
    }
    Ok(())
}

/// `opj_idwt53_h`: one row of `len` samples, `sn` low-pass ones first.
fn idwt53_h(tmp: &mut [i32], row: &mut [i32], sn: usize, cas: i32) {
    let len = row.len();
    if cas == 0 {
        if len > 1 {
            idwt53_h_cas0(tmp, sn, row);
        }
    } else if len == 1 {
        row[0] /= 2;
    } else if len == 2 {
        let in_even = row[sn];
        let in_odd = row[0];
        let out1 = sub(in_odd, add(in_even, 1) >> 1);
        let out0 = add(in_even, out1);
        row[0] = out0;
        row[1] = out1;
    } else if len > 2 {
        idwt53_h_cas1(tmp, sn, row);
    }
}

fn idwt53_h_cas0(tmp: &mut [i32], sn: usize, row: &mut [i32]) {
    let len = row.len();
    let even = |k: usize| row[k];
    let odd = |k: usize| row[sn + k];
    let mut s1n = even(0);
    let mut d1n = odd(0);
    let mut s0n = sub(s1n, add(d1n, 1) >> 1);
    let mut i = 0usize;
    let mut j = 1usize;
    while (i as isize) < len as isize - 3 {
        let d1c = d1n;
        let s0c = s0n;
        s1n = even(j);
        d1n = odd(j);
        s0n = sub(s1n, add(add(d1c, d1n), 2) >> 2);
        tmp[i] = s0c;
        tmp[i + 1] = add(d1c, add(s0c, s0n) >> 1);
        i += 2;
        j += 1;
    }
    tmp[i] = s0n;
    if len & 1 != 0 {
        tmp[len - 1] = sub(even((len - 1) / 2), add(d1n, 1) >> 1);
        tmp[len - 2] = add(d1n, add(s0n, tmp[len - 1]) >> 1);
    } else {
        tmp[len - 1] = add(d1n, s0n);
    }
    row.copy_from_slice(&tmp[..len]);
}

fn idwt53_h_cas1(tmp: &mut [i32], sn: usize, row: &mut [i32]) {
    let len = row.len();
    let even = |k: usize| row[sn + k];
    let odd = |k: usize| row[k];
    let mut s1 = even(1);
    let mut dc = sub(odd(0), add(add(even(0), s1), 2) >> 2);
    tmp[0] = add(even(0), dc);
    let lim = len as isize - 2 - if len & 1 == 0 { 1 } else { 0 };
    let mut i = 1usize;
    let mut j = 1usize;
    while (i as isize) < lim {
        let s2 = even(j + 1);
        let dn = sub(odd(j), add(add(s1, s2), 2) >> 2);
        tmp[i] = dc;
        tmp[i + 1] = add(s1, add(dn, dc) >> 1);
        dc = dn;
        s1 = s2;
        i += 2;
        j += 1;
    }
    tmp[i] = dc;
    if len & 1 == 0 {
        let dn = sub(odd(len / 2 - 1), add(s1, 1) >> 1);
        tmp[len - 2] = add(s1, add(dn, dc) >> 1);
        tmp[len - 1] = dn;
    } else {
        tmp[len - 1] = add(s1, dc);
    }
    row.copy_from_slice(&tmp[..len]);
}

/// `opj_idwt53_v`: `nb_cols` columns starting at column `col`, `len` rows, `sn` low-pass rows.
#[allow(clippy::too_many_arguments)]
fn idwt53_v(
    tmp: &mut [i32],
    data: &mut [i32],
    col: usize,
    stride: usize,
    sn: usize,
    len: usize,
    cas: i32,
    nb_cols: usize,
) {
    if cas == 0 {
        if len > 1 && nb_cols == COLS_53 {
            idwt53_v_cas0_mcols(tmp, data, col, stride, sn, len);
            return;
        }
        if len > 1 {
            for c in 0..nb_cols {
                idwt3_v_cas0(tmp, data, col + c, stride, sn, len);
            }
        }
    } else {
        if len == 1 {
            for c in 0..nb_cols {
                data[col + c] /= 2;
            }
            return;
        }
        if len == 2 {
            for c in 0..nb_cols {
                let base = col + c;
                let in_even = data[base + sn * stride];
                let in_odd = data[base];
                let out1 = sub(in_odd, add(in_even, 1) >> 1);
                let out0 = add(in_even, out1);
                data[base] = out0;
                data[base + stride] = out1;
            }
            return;
        }
        if len > 2 && nb_cols == COLS_53 {
            idwt53_v_cas1_mcols(tmp, data, col, stride, sn, len);
            return;
        }
        if len > 2 {
            for c in 0..nb_cols {
                idwt3_v_cas1(tmp, data, col + c, stride, sn, len);
            }
        }
    }
}

type Lanes = [i32; COLS_53];

#[inline(always)]
fn load(data: &[i32], at: usize) -> Lanes {
    let mut v = [0i32; COLS_53];
    v.copy_from_slice(&data[at..at + COLS_53]);
    v
}

#[inline(always)]
fn lanes(f: impl Fn(usize) -> i32) -> Lanes {
    let mut v = [0i32; COLS_53];
    for (k, x) in v.iter_mut().enumerate() {
        *x = f(k);
    }
    v
}

#[inline(always)]
fn store(tmp: &mut [i32], row: usize, v: Lanes) {
    tmp[row * COLS_53..row * COLS_53 + COLS_53].copy_from_slice(&v);
}

fn final_copy(tmp: &[i32], data: &mut [i32], col: usize, stride: usize, len: usize) {
    for i in 0..len {
        data[col + i * stride..col + i * stride + COLS_53]
            .copy_from_slice(&tmp[i * COLS_53..i * COLS_53 + COLS_53]);
    }
}

/// `opj_idwt53_v_cas0_mcols_SSE2_OR_AVX2` with SSE2 (8 columns).
fn idwt53_v_cas0_mcols(
    tmp: &mut [i32],
    data: &mut [i32],
    col: usize,
    stride: usize,
    sn: usize,
    len: usize,
) {
    let even = col;
    let odd = col + sn * stride;
    let mut s1n = load(data, even);
    let mut d1n = load(data, odd);
    let mut s0n = lanes(|k| sub(s1n[k], add(add(d1n[k], d1n[k]), 2) >> 2));
    let mut i = 0usize;
    let mut j = 1usize;
    while (i as isize) < len as isize - 3 {
        let d1c = d1n;
        let s0c = s0n;
        s1n = load(data, even + j * stride);
        d1n = load(data, odd + j * stride);
        s0n = lanes(|k| sub(s1n[k], add(add(d1c[k], d1n[k]), 2) >> 2));
        store(tmp, i, s0c);
        store(tmp, i + 1, lanes(|k| add(d1c[k], add(s0c[k], s0n[k]) >> 1)));
        i += 2;
        j += 1;
    }
    store(tmp, i, s0n);
    if len & 1 != 0 {
        let s1n = load(data, even + ((len - 1) / 2) * stride);
        let last = lanes(|k| sub(s1n[k], add(add(d1n[k], d1n[k]), 2) >> 2));
        store(tmp, len - 1, last);
        store(tmp, len - 2, lanes(|k| add(d1n[k], add(s0n[k], last[k]) >> 1)));
    } else {
        store(tmp, len - 1, lanes(|k| add(d1n[k], s0n[k])));
    }
    final_copy(tmp, data, col, stride, len);
}

/// `opj_idwt53_v_cas1_mcols_SSE2_OR_AVX2` with SSE2 (8 columns).
fn idwt53_v_cas1_mcols(
    tmp: &mut [i32],
    data: &mut [i32],
    col: usize,
    stride: usize,
    sn: usize,
    len: usize,
) {
    let even = col + sn * stride;
    let odd = col;
    let mut s1 = load(data, even + stride);
    let e0 = load(data, even);
    let o0 = load(data, odd);
    let mut dc = lanes(|k| sub(o0[k], add(add(e0[k], s1[k]), 2) >> 2));
    store(tmp, 0, lanes(|k| add(e0[k], dc[k])));
    let lim = len as isize - 2 - if len & 1 == 0 { 1 } else { 0 };
    let mut i = 1usize;
    let mut j = 1usize;
    while (i as isize) < lim {
        let s2 = load(data, even + (j + 1) * stride);
        let oj = load(data, odd + j * stride);
        let dn = lanes(|k| sub(oj[k], add(add(s1[k], s2[k]), 2) >> 2));
        store(tmp, i, dc);
        store(tmp, i + 1, lanes(|k| add(s1[k], add(dn[k], dc[k]) >> 1)));
        dc = dn;
        s1 = s2;
        i += 2;
        j += 1;
    }
    store(tmp, i, dc);
    if len & 1 == 0 {
        let ol = load(data, odd + (len / 2 - 1) * stride);
        let dn = lanes(|k| sub(ol[k], add(add(s1[k], s1[k]), 2) >> 2));
        store(tmp, len - 2, lanes(|k| add(s1[k], add(dn[k], dc[k]) >> 1)));
        store(tmp, len - 1, dn);
    } else {
        store(tmp, len - 1, lanes(|k| add(s1[k], dc[k])));
    }
    final_copy(tmp, data, col, stride, len);
}

/// `opj_idwt3_v_cas0`: one column.
fn idwt3_v_cas0(
    tmp: &mut [i32],
    data: &mut [i32],
    col: usize,
    stride: usize,
    sn: usize,
    len: usize,
) {
    let mut s1n = data[col];
    let mut d1n = data[col + sn * stride];
    let mut s0n = sub(s1n, add(d1n, 1) >> 1);
    let mut i = 0usize;
    let mut j = 0usize;
    while (i as isize) < len as isize - 3 {
        let d1c = d1n;
        let s0c = s0n;
        s1n = data[col + (j + 1) * stride];
        d1n = data[col + (sn + j + 1) * stride];
        s0n = sub(s1n, add(add(d1c, d1n), 2) >> 2);
        tmp[i] = s0c;
        tmp[i + 1] = add(d1c, add(s0c, s0n) >> 1);
        i += 2;
        j += 1;
    }
    tmp[i] = s0n;
    if len & 1 != 0 {
        tmp[len - 1] = sub(data[col + ((len - 1) / 2) * stride], add(d1n, 1) >> 1);
        tmp[len - 2] = add(d1n, add(s0n, tmp[len - 1]) >> 1);
    } else {
        tmp[len - 1] = add(d1n, s0n);
    }
    for (k, v) in tmp.iter().take(len).enumerate() {
        data[col + k * stride] = *v;
    }
}

/// `opj_idwt3_v_cas1`: one column.
fn idwt3_v_cas1(
    tmp: &mut [i32],
    data: &mut [i32],
    col: usize,
    stride: usize,
    sn: usize,
    len: usize,
) {
    let even = col + sn * stride;
    let odd = col;
    let mut s1 = data[even + stride];
    let mut dc = sub(data[odd], add(add(data[even], s1), 2) >> 2);
    tmp[0] = add(data[even], dc);
    let lim = len as isize - 2 - if len & 1 == 0 { 1 } else { 0 };
    let mut i = 1usize;
    let mut j = 1usize;
    while (i as isize) < lim {
        let s2 = data[even + (j + 1) * stride];
        let dn = sub(data[odd + j * stride], add(add(s1, s2), 2) >> 2);
        tmp[i] = dc;
        tmp[i + 1] = add(s1, add(dn, dc) >> 1);
        dc = dn;
        s1 = s2;
        i += 2;
        j += 1;
    }
    tmp[i] = dc;
    if len & 1 == 0 {
        let dn = sub(data[odd + (len / 2 - 1) * stride], add(s1, 1) >> 1);
        tmp[len - 2] = add(s1, add(dn, dc) >> 1);
        tmp[len - 1] = dn;
    } else {
        tmp[len - 1] = add(s1, dc);
    }
    for (k, v) in tmp.iter().take(len).enumerate() {
        data[col + k * stride] = *v;
    }
}

// The literals are OpenJPEG's, rounded to f32 exactly as the C compiler does.
#[allow(clippy::excessive_precision)]
const ALPHA: f32 = -1.586134342;
#[allow(clippy::excessive_precision)]
const BETA: f32 = -0.052980118;
#[allow(clippy::excessive_precision)]
const GAMMA: f32 = 0.882911075;
#[allow(clippy::excessive_precision)]
const DELTA: f32 = 0.443506852;
#[allow(clippy::excessive_precision)]
const K: f32 = 1.230174105;
#[allow(clippy::excessive_precision)]
const TWO_INV_K: f32 = 1.625732422;

/// Lanes of the 9/7 transform (`opj_v8_t`).
const NB_ELTS_V8: usize = 8;
type V8 = [f32; NB_ELTS_V8];

/// One 9/7 line set: `sn` low-pass and `dn` high-pass samples, `cas` the parity of the start.
struct V8Dwt {
    wavelet: Vec<V8>,
    sn: i32,
    dn: i32,
    cas: i32,
}

/// `opj_dwt_decode_tile_97`: inverse 9/7 transform of a whole tile component (samples are the
/// bit patterns of `f32` values).
pub(super) fn decode_97(
    res: &[Resolution],
    min_num_res: usize,
    data: &mut [i32],
    numres: u32,
) -> Result<()> {
    let numres = numres as usize;
    if numres == 1 {
        return Ok(());
    }
    if min_num_res == 0 || min_num_res > res.len() {
        bail!("JPEG 2000: invalid resolution count");
    }
    let w = res_w(&res[min_num_res - 1]);
    check_levels(res, numres, w, data.len())?;
    let mut dwt = V8Dwt {
        wavelet: vec![[0f32; NB_ELTS_V8]; max_resolution(res, numres) + 2],
        sn: 0,
        dn: 0,
        cas: 0,
    };
    let mut rw = res_w(&res[0]);
    let mut rh = res_h(&res[0]);
    for r in &res[1..numres] {
        let sn_h = rw;
        let sn_v = rh;
        rw = res_w(r);
        rh = res_h(r);
        dwt.sn = sn_h as i32;
        dwt.dn = (rw - sn_h) as i32;
        dwt.cas = r.x0 % 2;
        let mut j = 0usize;
        let mut aj = 0usize;
        while j + (NB_ELTS_V8 - 1) < rh {
            interleave_h(&mut dwt, data, aj, w, NB_ELTS_V8);
            v8dwt_decode(&mut dwt);
            for k in 0..rw {
                for l in 0..NB_ELTS_V8 {
                    data[aj + k + w * l] = dwt.wavelet[k][l].to_bits() as i32;
                }
            }
            aj += w * NB_ELTS_V8;
            j += NB_ELTS_V8;
        }
        if j < rh {
            let nb = rh - j;
            interleave_h(&mut dwt, data, aj, w, nb);
            v8dwt_decode(&mut dwt);
            for k in 0..rw {
                for l in 0..nb {
                    data[aj + k + w * l] = dwt.wavelet[k][l].to_bits() as i32;
                }
            }
        }
        dwt.sn = sn_v as i32;
        dwt.dn = (rh - sn_v) as i32;
        dwt.cas = r.y0 % 2;
        let mut aj = 0usize;
        let mut j = rw;
        while j > NB_ELTS_V8 - 1 {
            interleave_v(&mut dwt, data, aj, w, NB_ELTS_V8);
            v8dwt_decode(&mut dwt);
            for k in 0..rh {
                for l in 0..NB_ELTS_V8 {
                    data[aj + k * w + l] = dwt.wavelet[k][l].to_bits() as i32;
                }
            }
            aj += NB_ELTS_V8;
            j -= NB_ELTS_V8;
        }
        let rest = rw & (NB_ELTS_V8 - 1);
        if rest != 0 {
            interleave_v(&mut dwt, data, aj, w, rest);
            v8dwt_decode(&mut dwt);
            for k in 0..rh {
                for l in 0..rest {
                    data[aj + k * w + l] = dwt.wavelet[k][l].to_bits() as i32;
                }
            }
        }
    }
    Ok(())
}

/// `opj_v8dwt_interleave_h`: `nb` rows starting at `a`.
fn interleave_h(dwt: &mut V8Dwt, data: &[i32], a: usize, width: usize, nb: usize) {
    let sn = dwt.sn as usize;
    let dn = dwt.dn as usize;
    let cas = dwt.cas as usize;
    for i in 0..sn {
        let dst = &mut dwt.wavelet[cas + 2 * i];
        for (l, d) in dst.iter_mut().enumerate().take(nb) {
            *d = f32::from_bits(data[a + i + width * l] as u32);
        }
    }
    let a = a + sn;
    for i in 0..dn {
        let dst = &mut dwt.wavelet[1 - cas + 2 * i];
        for (l, d) in dst.iter_mut().enumerate().take(nb) {
            *d = f32::from_bits(data[a + i + width * l] as u32);
        }
    }
}

/// `opj_v8dwt_interleave_v`: `nb` columns starting at `a`.
fn interleave_v(dwt: &mut V8Dwt, data: &[i32], a: usize, width: usize, nb: usize) {
    let sn = dwt.sn as usize;
    let dn = dwt.dn as usize;
    let cas = dwt.cas as usize;
    for i in 0..sn {
        let dst = &mut dwt.wavelet[cas + 2 * i];
        let src = a + i * width;
        for (l, d) in dst.iter_mut().enumerate().take(nb) {
            *d = f32::from_bits(data[src + l] as u32);
        }
    }
    let a = a + sn * width;
    for i in 0..dn {
        let dst = &mut dwt.wavelet[1 - cas + 2 * i];
        let src = a + i * width;
        for (l, d) in dst.iter_mut().enumerate().take(nb) {
            *d = f32::from_bits(data[src + l] as u32);
        }
    }
}

/// `opj_v8dwt_decode`.
fn v8dwt_decode(dwt: &mut V8Dwt) {
    let (a, b): (i32, i32);
    if dwt.cas == 0 {
        if !(dwt.dn > 0 || dwt.sn > 1) {
            return;
        }
        a = 0;
        b = 1;
    } else {
        if !(dwt.sn > 0 || dwt.dn > 1) {
            return;
        }
        a = 1;
        b = 0;
    }
    let sn = dwt.sn;
    let dn = dwt.dn;
    let w = &mut dwt.wavelet;
    step1(w, a as usize, sn as u32, K);
    step1(w, b as usize, dn as u32, TWO_INV_K);
    step2(w, b as usize, (a + 1) as usize, sn as u32, sn.min(dn - a) as u32, -DELTA);
    step2(w, a as usize, (b + 1) as usize, dn as u32, dn.min(sn - b) as u32, -GAMMA);
    step2(w, b as usize, (a + 1) as usize, sn as u32, sn.min(dn - a) as u32, -BETA);
    step2(w, a as usize, (b + 1) as usize, dn as u32, dn.min(sn - b) as u32, -ALPHA);
}

/// `opj_v8dwt_decode_step1_sse`: every second element from `off`, `end` of them, times `c`.
fn step1(w: &mut [V8], off: usize, end: u32, c: f32) {
    for i in 0..end as usize {
        if let Some(v) = w.get_mut(off + 2 * i) {
            for x in v.iter_mut() {
                *x *= c;
            }
        }
    }
}

#[inline(always)]
fn lift(w: &mut [V8], dst: usize, p: usize, q: usize, c: f32) {
    if dst >= w.len() || p >= w.len() || q >= w.len() {
        return;
    }
    let pv = w[p];
    let qv = w[q];
    let d = &mut w[dst];
    for k in 0..NB_ELTS_V8 {
        d[k] += (pv[k] + qv[k]) * c;
    }
}

/// `opj_v8dwt_decode_step2_sse` with `start == 0`.
fn step2(w: &mut [V8], l: usize, wi: usize, end: u32, m: u32, c: f32) {
    let imax = end.min(m);
    let mut idx = wi;
    if imax >= 1 {
        lift(w, idx - 1, l, idx, c);
        idx += 2;
        for _ in 1..imax {
            lift(w, idx - 1, idx - 2, idx, c);
            idx += 2;
        }
    }
    if m < end && idx >= 2 && idx - 1 < w.len() {
        let c2 = c + c;
        let p = w[idx - 2];
        let d = &mut w[idx - 1];
        for k in 0..NB_ELTS_V8 {
            d[k] += c2 * p[k];
        }
    }
}
