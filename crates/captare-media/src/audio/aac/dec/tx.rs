//! Float MDCTs exactly as libavutil/tx builds and runs them when no CPU flags are set
//! (`av_tx_init(.., AV_TX_FLOAT_MDCT, inv, len, &scale, 0)` with `-cpuflags 0`): for powers
//! of two the `mdct_inv_float_c` / `mdct_fwd_float_c` codelets on top of the split-radix
//! `fftN_ns_float_c` codelets (N = len / 2); for the inverse of 15 * 2^k * 2 (960 and 120 for
//! AAC's 960-sample frames) the `mdct_pfa_15xM_inv_float_c` codelet, a prime-factor
//! transform of a 15-point FFT (3 x 5) and the `fftM_ns_float_c` codelet (M = 32 for 960,
//! 4 for 120). Same twiddle tables, maps and order of operations, so the output is
//! bit-identical.
//!
//! One exception: the sign of a zero. FFmpeg's configure compiles everything with
//! `-fno-signed-zeros`, and GCC uses it in these codelets to emit `x - (a - b)` as
//! `x + (b - a)`, which differs exactly when a == b and x == -0 (source: -0, binary: +0).
//! The case AAC meets: the `BUTTERFLIES` macro's `BF(t3, t5, t5, t1)` then
//! `BF(a3.im, a1.im, i1, t3)`, i.e. `a3.im = i1 - (t5 - t1)`, compiled as
//! `i1 + (t1 - t5)` in the split-radix combine. An IMDCT128 of a short window whose
//! coefficients are all -0 (zero codebook values times a negative scalefactor) feeds the
//! sub-FFT (+0, -0) at every point; the fft32 and fft16 parts agree with the source, then the
//! first `TRANSFORM(z[0], z[16], z[32], z[48], 1, 0)` of fft64's combine has i1 = z[16].im =
//! -0 and t1 = t5 = +0, so z[48].im is -0 in IEEE arithmetic and +0 in FFmpeg's binary;
//! the post-twiddle turns it into output sample 96, and the window overlap
//! (`s0 * wj - s1 * wi` with s0 = that sample, s1 = +0) carries the sign to the decoder's
//! output. Proven on FFmpeg n9.1's own source (release/9.1, built with GCC 12):
//! - the build as configured reproduces the reference ffmpeg bit for bit;
//! - the same build with `-fno-signed-zeros` removed matches this port bit for bit, -0
//!   included, on every test file;
//! - swapping only libavutil/tx_float.o between the two builds swaps the result (so no
//!   other stage: dequantisation, IS/PNS, float_dsp windowing or the fltp->flt output
//!   conversion is involved);
//! - its FFT codelets run alone on (+0, -0) input differ first in fft64 (fft16 and fft32
//!   agree), and a C transcription with only that BUTTERFLIES rewrite reproduces the
//!   as-built output (128 and 1024).
//!
//! This file keeps the IEEE results of the source order; the decoder turns -0 into +0 as it
//! returns samples (FFmpeg's output held no -0 in any of 365 test files).
//!
//! Follows FFmpeg n9.1 libavutil/tx.c (split_radix_permutation, ff_tx_gen_ptwo_revtab) and
//! libavutil/tx_template.c (ff_tx_init_tab_N, ff_tx_fft2/4/8/16_ns, DECL_SR_CODELET,
//! ff_tx_fft_sr_combine, ff_tx_mdct_init, ff_tx_mdct_gen_exp, ff_tx_mdct_inv, ff_tx_mdct_fwd)
//! and for the 15xM inverse libavutil/tx.c (mulinv, ff_tx_gen_compound_mapping) and
//! tx_template.c (ff_tx_init_tab_53, fft3, DECL_FFT5 fft5_m1/m2/m3, fft15,
//! ff_tx_mdct_pfa_init, DECL_COMP_IMDCT(15)) with tx_priv.h (SMUL,
//! TX_EMBED_INPUT_PFA_MAP). Rust port of FFmpeg (LGPL-2.1-or-later), see NOTICE.

use std::f64::consts::{FRAC_PI_2, PI};
use std::sync::OnceLock;

/// `TXComplex` for float transforms.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Complex {
    pub re: f32,
    pub im: f32,
}

/// The largest split-radix codelet (`ff_tx_fft131072_ns`).
const MAX_FFT: usize = 131072;

/// `ff_tx_tab_N` for N = 8 << i: `cos(i * 2 pi / N)` for i < N/4, then a 0.
static SR_TABS: [OnceLock<Box<[f32]>>; 15] = [const { OnceLock::new() }; 15];

/// `ff_tx_init_tab_N`.
fn sr_tab(len: usize) -> &'static [f32] {
    let i = len.trailing_zeros() as usize - 3;
    SR_TABS[i].get_or_init(|| {
        let freq = 2.0 * PI / len as f64;
        let mut t = Vec::with_capacity(len / 4 + 1);
        for i in 0..len / 4 {
            t.push((i as f64 * freq).cos() as f32);
        }
        t.push(0.0);
        t.into_boxed_slice()
    })
}

/// `split_radix_permutation` (libavutil/tx.c).
fn split_radix_permutation(i: usize, len: usize, inv: bool) -> isize {
    let len = len >> 1;
    if len <= 1 {
        return (i & 1) as isize;
    }
    if i & len == 0 {
        return split_radix_permutation(i, len, inv) * 2;
    }
    let len = len >> 1;
    split_radix_permutation(i, len, inv) * 4 + 1 - 2 * (((i & len) == 0) ^ inv) as isize
}

/// `ff_tx_gen_ptwo_revtab`: the input permutation of an in-place split-radix FFT of `len`
/// points; `scatter` is `FF_TX_MAP_SCATTER` (else gather).
fn ptwo_revtab(len: usize, inv: bool, scatter: bool) -> Vec<usize> {
    let mut map = vec![0usize; len];
    for i in 0..len {
        let p = (-split_radix_permutation(i, len, inv) as usize) & (len - 1);
        if scatter {
            map[p] = i;
        } else {
            map[i] = p;
        }
    }
    map
}

/// `BF(x, y, a, b)`: x = a - b, y = a + b.
#[inline(always)]
fn bf(a: f32, b: f32) -> (f32, f32) {
    (a - b, a + b)
}

/// `CMUL(dre, dim, are, aim, bre, bim)`.
#[inline(always)]
fn cmul(are: f32, aim: f32, bre: f32, bim: f32) -> (f32, f32) {
    (are * bre - aim * bim, are * bim + aim * bre)
}

/// The temporaries `BUTTERFLIES` / `TRANSFORM` share with their callers.
struct T {
    t1: f32,
    t2: f32,
    t5: f32,
    t6: f32,
}

/// `BUTTERFLIES(a0, a1, a2, a3)` on z[a0], z[a1], z[a2], z[a3].
#[inline(always)]
fn butterflies(z: &mut [Complex], a0: usize, a1: usize, a2: usize, a3: usize, t: &mut T) {
    let r0 = z[a0].re;
    let i0 = z[a0].im;
    let r1 = z[a1].re;
    let i1 = z[a1].im;
    let (t3, t5) = bf(t.t5, t.t1);
    t.t5 = t5;
    (z[a2].re, z[a0].re) = bf(r0, t.t5);
    (z[a3].im, z[a1].im) = bf(i1, t3);
    let (t4, t6) = bf(t.t2, t.t6);
    t.t6 = t6;
    (z[a3].re, z[a1].re) = bf(r1, t4);
    (z[a2].im, z[a0].im) = bf(i0, t.t6);
}

/// `TRANSFORM(a0, a1, a2, a3, wre, wim)`.
#[inline(always)]
fn transform(z: &mut [Complex], a0: usize, a1: usize, a2: usize, a3: usize, wre: f32, wim: f32) {
    let (t1, t2) = cmul(z[a2].re, z[a2].im, wre, -wim);
    let (t5, t6) = cmul(z[a3].re, z[a3].im, wre, wim);
    let mut t = T { t1, t2, t5, t6 };
    butterflies(z, a0, a1, a2, a3, &mut t);
}

/// `ff_tx_fft2_ns` (in place).
fn fft2(z: &mut [Complex]) {
    let (tre, d0re) = bf(z[0].re, z[1].re);
    let (tim, d0im) = bf(z[0].im, z[1].im);
    z[0].re = d0re;
    z[0].im = d0im;
    z[1] = Complex { re: tre, im: tim };
}

/// `ff_tx_fft4_ns` (in place).
fn fft4(z: &mut [Complex]) {
    let s = [z[0], z[1], z[2], z[3]];
    let (t3, t1) = bf(s[0].re, s[1].re);
    let (t8, t6) = bf(s[3].re, s[2].re);
    (z[2].re, z[0].re) = bf(t1, t6);
    let (t4, t2) = bf(s[0].im, s[1].im);
    let (t7, t5) = bf(s[2].im, s[3].im);
    (z[3].im, z[1].im) = bf(t4, t8);
    (z[3].re, z[1].re) = bf(t3, t7);
    (z[2].im, z[0].im) = bf(t2, t5);
}

/// `ff_tx_fft8_ns` (in place).
fn fft8(z: &mut [Complex]) {
    let cos = sr_tab(8)[1];
    let s = [z[4], z[5], z[6], z[7]];
    fft4(&mut z[..4]);
    let (t1, d5re) = bf(s[0].re, -s[1].re);
    let (t2, d5im) = bf(s[0].im, -s[1].im);
    let (t5, d7re) = bf(s[2].re, -s[3].re);
    let (t6, d7im) = bf(s[2].im, -s[3].im);
    z[5] = Complex { re: d5re, im: d5im };
    z[7] = Complex { re: d7re, im: d7im };
    let mut t = T { t1, t2, t5, t6 };
    butterflies(z, 0, 2, 4, 6, &mut t);
    transform(z, 1, 3, 5, 7, cos, cos);
}

/// `ff_tx_fft16_ns` (in place).
fn fft16(z: &mut [Complex]) {
    let cos = sr_tab(16);
    let (c1, c2, c3) = (cos[1], cos[2], cos[3]);
    fft8(&mut z[..8]);
    fft4(&mut z[8..12]);
    fft4(&mut z[12..16]);
    let mut t = T { t1: z[8].re, t2: z[8].im, t5: z[12].re, t6: z[12].im };
    butterflies(z, 0, 4, 8, 12, &mut t);
    transform(z, 2, 6, 10, 14, c2, c2);
    transform(z, 1, 5, 9, 13, c1, c3);
    transform(z, 3, 7, 11, 15, c3, c1);
}

/// `ff_tx_fft_sr_combine(z, cos, len)`: z[0 .. 8 len].
fn sr_combine(z: &mut [Complex], cos: &[f32], len: usize) {
    let o1 = 2 * len;
    let o2 = 4 * len;
    let o3 = 6 * len;
    // wim = cos + o1 - 7, walking down
    let mut c = 0usize;
    let mut w = o1 - 7;
    let mut b = 0usize;
    let mut i = 0;
    while i < len {
        transform(z, b, b + o1, b + o2, b + o3, cos[c], cos[w + 7]);
        transform(z, b + 2, b + o1 + 2, b + o2 + 2, b + o3 + 2, cos[c + 2], cos[w + 5]);
        transform(z, b + 4, b + o1 + 4, b + o2 + 4, b + o3 + 4, cos[c + 4], cos[w + 3]);
        transform(z, b + 6, b + o1 + 6, b + o2 + 6, b + o3 + 6, cos[c + 6], cos[w + 1]);

        transform(z, b + 1, b + o1 + 1, b + o2 + 1, b + o3 + 1, cos[c + 1], cos[w + 6]);
        transform(z, b + 3, b + o1 + 3, b + o2 + 3, b + o3 + 3, cos[c + 3], cos[w + 4]);
        transform(z, b + 5, b + o1 + 5, b + o2 + 5, b + o3 + 5, cos[c + 5], cos[w + 2]);
        transform(z, b + 7, b + o1 + 7, b + o2 + 7, b + o3 + 7, cos[c + 7], cos[w]);

        b += 8;
        c += 8;
        w = w.wrapping_sub(8);
        i += 4;
    }
}

/// `ff_tx_fftN_ns`: the in-place split-radix FFT of `z.len()` points (a power of two,
/// 2 ..= 131072) on input already permuted by the codelet's map.
pub fn fft_ns(z: &mut [Complex]) {
    let n = z.len();
    match n {
        2 => fft2(z),
        4 => fft4(z),
        8 => fft8(z),
        16 => fft16(z),
        _ => {
            let n2 = n / 2;
            let n4 = n / 4;
            fft_ns(&mut z[..n2]);
            fft_ns(&mut z[n2..n2 + n4]);
            fft_ns(&mut z[n2 + n4..]);
            sr_combine(z, sr_tab(n), n4 >> 1);
        }
    }
}

/// `ff_tx_tab_53` (`ff_tx_init_tab_53`): the 5-point constants (doubled) then the 3-point
/// ones.
fn tab_53() -> &'static [f32; 12] {
    static TAB: OnceLock<[f32; 12]> = OnceLock::new();
    TAB.get_or_init(|| {
        [
            (2.0 * PI / 5.0).cos() as f32,
            (2.0 * PI / 5.0).cos() as f32,
            (2.0 * PI / 10.0).cos() as f32,
            (2.0 * PI / 10.0).cos() as f32,
            (2.0 * PI / 5.0).sin() as f32,
            (2.0 * PI / 5.0).sin() as f32,
            (2.0 * PI / 10.0).sin() as f32,
            (2.0 * PI / 10.0).sin() as f32,
            (2.0 * PI / 12.0).cos() as f32,
            (2.0 * PI / 12.0).cos() as f32,
            (2.0 * PI / 6.0).cos() as f32,
            (8.0 * PI / 6.0).cos() as f32,
        ]
    })
}

/// `fft3(out, in, stride)`: out[0], out[stride], out[2 stride] of `out` from `input[0..3]`.
#[inline(always)]
fn fft3(out: &mut [Complex], o: usize, stride: usize, input: &[Complex]) {
    let tab = tab_53();
    let tmp0 = input[0];
    let (mut t1re, mut t2im) = bf(input[1].im, input[2].im);
    let (mut t1im, mut t2re) = bf(input[1].re, input[2].re);
    out[o].re = tmp0.re + t2re;
    out[o].im = tmp0.im + t2im;
    t1re *= tab[8];
    t1im *= tab[9];
    t2re *= tab[10];
    t2im *= tab[10];
    out[o + stride].re = tmp0.re - t2re + t1re;
    out[o + stride].im = tmp0.im - t2im - t1im;
    out[o + 2 * stride].re = tmp0.re - t2re - t1re;
    out[o + 2 * stride].im = tmp0.im - t2im + t1im;
}

/// `DECL_FFT5(NAME, D0, D1, D2, D3, D4)`: out[o + D * stride] from `input[0..5]`.
#[inline(always)]
fn fft5(out: &mut [Complex], o: usize, stride: usize, input: &[Complex], d: [usize; 5]) {
    let tab = tab_53();
    let dc = input[0];
    let (t1im, mut t0re) = bf(input[1].re, input[4].re);
    let (t1re, mut t0im) = bf(input[1].im, input[4].im);
    let (t3im, t2re) = bf(input[2].re, input[3].re);
    let (t3re, t2im) = bf(input[2].im, input[3].im);

    out[o + d[0] * stride].re = dc.re + t0re + t2re;
    out[o + d[0] * stride].im = dc.im + t0im + t2im;

    // SMUL(t[4].re, t[0].re, tab[0], tab[2], t[2].re, t[0].re) and the same for .im
    let t4re = tab[0] * t2re - tab[2] * t0re;
    t0re = tab[0] * t0re - tab[2] * t2re;
    let t4im = tab[0] * t2im - tab[2] * t0im;
    t0im = tab[0] * t0im - tab[2] * t2im;
    // CMUL(t[5].re, t[1].re, tab[4], tab[6], t[3].re, t[1].re) and the same for .im
    let (t5re, t1re) = cmul(tab[4], tab[6], t3re, t1re);
    let (t5im, t1im) = cmul(tab[4], tab[6], t3im, t1im);

    let (z0re, z3re) = bf(t0re, t1re);
    let (z0im, z3im) = bf(t0im, t1im);
    let (z2re, z1re) = bf(t4re, t5re);
    let (z2im, z1im) = bf(t4im, t5im);

    out[o + d[1] * stride] = Complex { re: dc.re + z3re, im: dc.im + z0im };
    out[o + d[2] * stride] = Complex { re: dc.re + z2re, im: dc.im + z1im };
    out[o + d[3] * stride] = Complex { re: dc.re + z1re, im: dc.im + z2im };
    out[o + d[4] * stride] = Complex { re: dc.re + z0re, im: dc.im + z3im };
}

/// `fft15(out, in, stride)`: out[o + k * stride] for k < 15.
fn fft15(out: &mut [Complex], o: usize, stride: usize, input: &[Complex; 15]) {
    let mut tmp = [Complex::default(); 15];
    for i in 0..5 {
        fft3(&mut tmp, i, 5, &input[i * 3..i * 3 + 3]);
    }
    fft5(out, o, stride, &tmp[0..5], [0, 6, 12, 3, 9]);
    fft5(out, o, stride, &tmp[5..10], [10, 1, 7, 13, 4]);
    fft5(out, o, stride, &tmp[10..15], [5, 11, 2, 8, 14]);
}

/// `mulinv(n, m)` (libavutil/tx.c).
fn mulinv(n: usize, m: usize) -> usize {
    let n = n % m;
    (1..m).find(|&x| (n * x) % m == 1).unwrap_or(0)
}

/// The prime-factor parts of a `mdct_pfa_15xM_inv` context.
struct Pfa {
    /// `s->sub->len`.
    m: usize,
    /// `s->sub->map`: the scatter map of the M-point sub-FFT.
    sub_map: Vec<usize>,
    /// `s->map + N*m`: the CRT output map.
    out_map: Vec<usize>,
    /// `s->tmp`.
    tmp: Vec<Complex>,
}

/// A float MDCT of `len` coefficients (`AV_TX_FLOAT_MDCT`; `len` a power of two, 4 ..=
/// 262144, or for the inverse 30 * 2^k): inverse = `len` coefficients -> the `len` middle
/// samples (the "half" IMDCT FFmpeg returns), forward = `2 len` samples -> `len`
/// coefficients.
pub struct Mdct {
    len: usize,
    inv: bool,
    /// `s->map`: for the inverse already doubled ("saves a multiply"); for the PFA codelet
    /// its input map (`in_map`).
    map: Vec<usize>,
    /// `s->exp`: inverse: the pre-twiddles (permuted) then the post-twiddles.
    exp: Vec<Complex>,
    z: Vec<Complex>,
    pfa: Option<Pfa>,
}

/// `ff_tx_mdct_gen_exp(s, pre_tab)` for an MDCT of `len` with `scale`.
fn mdct_gen_exp(len: usize, scale: f32, pre_tab: Option<&[usize]>) -> Vec<Complex> {
    let scale_d = scale as f64;
    let len4 = len >> 1;
    let theta = (if scale_d < 0.0 { len4 as f64 } else { 0.0 }) + 1.0 / 8.0;
    let sc = scale_d.abs().sqrt();
    let off = if pre_tab.is_some() { len4 } else { 0 };
    let mut exp = vec![Complex::default(); if pre_tab.is_some() { 2 * len4 } else { len4 }];
    for i in 0..len4 {
        let alpha = FRAC_PI_2 * (i as f64 + theta) / len4 as f64;
        exp[off + i] = Complex { re: (alpha.cos() * sc) as f32, im: (alpha.sin() * sc) as f32 };
    }
    if let Some(map) = pre_tab {
        for i in 0..len4 {
            exp[i] = exp[len4 + map[i]];
        }
    }
    exp
}

impl Mdct {
    /// `av_tx_init(&s, &fn, AV_TX_FLOAT_MDCT, inv, len, &scale, 0)` as built without CPU
    /// flags (`ff_tx_mdct_init` with an in-place pre-shuffled split-radix sub-FFT).
    pub fn new(len: usize, inv: bool, scale: f32) -> Mdct {
        if !len.is_power_of_two() {
            return Mdct::new_pfa15(len, inv, scale);
        }
        assert!((4..=2 * MAX_FFT).contains(&len), "unsupported MDCT length {len}");
        let n = len >> 1;
        // ff_tx_init_subtx(.., FFT, INPLACE | PRESHUFFLE, map_dir = inv ? GATHER : SCATTER)
        let map = ptwo_revtab(n, inv, !inv);
        let exp = mdct_gen_exp(len, scale, if inv { Some(&map) } else { None });
        let map = if inv { map.iter().map(|&m| m << 1).collect() } else { map };
        for k in 3..=(n.trailing_zeros() as usize) {
            sr_tab(1 << k);
        }
        Mdct { len, inv, map, exp, z: vec![Complex::default(); n], pfa: None }
    }

    /// `ff_tx_mdct_pfa_init` for the `mdct_pfa_15xM_inv` codelet (factor 15, the
    /// split-radix `fftM_ns` sub-transform): the codelet `-cpuflags 0` picks for an inverse
    /// MDCT of 30 * 2^k (k >= 1).
    fn new_pfa15(len: usize, inv: bool, scale: f32) -> Mdct {
        const N: usize = 15;
        let half = len >> 1;
        let m = half / N;
        assert!(inv && half.is_multiple_of(N) && m.is_power_of_two() && (2..=MAX_FFT).contains(&m), "unsupported MDCT length {len}");
        // ff_tx_init_subtx(.., FFT, INPLACE | PRESHUFFLE, map_dir = SCATTER, m): fftM_ns
        let sub_map = ptwo_revtab(m, true, true);
        // ff_tx_gen_compound_mapping(s, NULL (gather), inv, N, m)
        let m_inv = mulinv(m, N);
        let n_inv = mulinv(N, m);
        let mut in_map = vec![0usize; half];
        let mut out_map = vec![0usize; half];
        for j in 0..m {
            for i in 0..N {
                in_map[j * N + i] = (i * m + j * N) % half;
                out_map[(i * m * m_inv + j * N * n_inv) % half] = i * m + j;
            }
        }
        for i in 0..m {
            let row = &mut in_map[i * N + 1..i * N + N]; // skip the DC
            for j in 0..((N - 1) >> 1) {
                row.swap(j, N - j - 2);
            }
        }
        // TX_EMBED_INPUT_PFA_MAP(s->map, len, 3, 5)
        for k in (0..half).step_by(N) {
            let mtmp: [usize; N] = std::array::from_fn(|i| in_map[k + i]);
            for mm in 0..5 {
                for nn in 0..3 {
                    in_map[k + mm * 3 + nn] = mtmp[(mm * 3 + nn * 5) % N];
                }
            }
        }
        let exp = mdct_gen_exp(len, scale, Some(&in_map));
        let map = in_map.iter().map(|&v| v << 1).collect();
        // ff_tx_init_tabs(len / sub_len) and the sub-transform's tables
        tab_53();
        for k in 3..=(m.trailing_zeros() as usize) {
            sr_tab(1 << k);
        }
        let pfa = Pfa { m, sub_map, out_map, tmp: vec![Complex::default(); half] };
        Mdct { len, inv, map, exp, z: Vec::new(), pfa: Some(pfa) }
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// `ff_tx_mdct_inv` with stride 1: `src` holds `len` coefficients, `dst` gets `len`
    /// samples.
    pub fn inverse(&mut self, dst: &mut [f32], src: &[f32]) {
        assert!(self.inv && src.len() >= self.len && dst.len() >= self.len);
        if self.pfa.is_some() {
            self.inverse_pfa15(dst, src);
            return;
        }
        let len2 = self.len >> 1;
        let len4 = self.len >> 2;
        let z = &mut self.z;
        let exp = &self.exp;
        let in2 = len2 * 2 - 1;
        for i in 0..len2 {
            let k = self.map[i];
            let (tre, tim) = (src[in2 - k], src[k]);
            let (re, im) = cmul(tre, tim, exp[i].re, exp[i].im);
            z[i] = Complex { re, im };
        }
        fft_ns(z);
        let exp = &exp[len2..];
        for i in 0..len4 {
            let i0 = len4 + i;
            let i1 = len4 - i - 1;
            let src1 = Complex { re: z[i1].im, im: z[i1].re };
            let src0 = Complex { re: z[i0].im, im: z[i0].re };
            (z[i1].re, z[i0].im) = cmul(src1.re, src1.im, exp[i1].im, exp[i1].re);
            (z[i0].re, z[i1].im) = cmul(src0.re, src0.im, exp[i0].im, exp[i0].re);
        }
        for (i, c) in z.iter().enumerate() {
            dst[2 * i] = c.re;
            dst[2 * i + 1] = c.im;
        }
    }

    /// `ff_tx_mdct_pfa_15xM_inv` with stride 1.
    fn inverse_pfa15(&mut self, dst: &mut [f32], src: &[f32]) {
        const N: usize = 15;
        let Some(pfa) = self.pfa.as_mut() else { return };
        let len2 = self.len >> 1;
        let len4 = self.len >> 2;
        let m = pfa.m;
        let exp = &self.exp;
        let in2 = N * m * 2 - 1;
        let mut fin = [Complex::default(); N];
        for (b, i) in (0..len2).step_by(N).enumerate() {
            for (j, f) in fin.iter_mut().enumerate() {
                let k = self.map[i + j];
                let (tre, tim) = (src[in2 - k], src[k]);
                let (re, im) = cmul(tre, tim, exp[i + j].re, exp[i + j].im);
                *f = Complex { re, im };
            }
            fft15(&mut pfa.tmp, pfa.sub_map[b], m, &fin);
        }
        for i in 0..N {
            fft_ns(&mut pfa.tmp[m * i..m * i + m]);
        }
        let exp = &exp[len2..];
        let tmp = &pfa.tmp;
        let out_map = &pfa.out_map;
        for i in 0..len4 {
            let i0 = len4 + i;
            let i1 = len4 - i - 1;
            let s0 = out_map[i0];
            let s1 = out_map[i1];
            let src1 = Complex { re: tmp[s1].im, im: tmp[s1].re };
            let src0 = Complex { re: tmp[s0].im, im: tmp[s0].re };
            (dst[2 * i1], dst[2 * i0 + 1]) = cmul(src1.re, src1.im, exp[i1].im, exp[i1].re);
            (dst[2 * i0], dst[2 * i1 + 1]) = cmul(src0.re, src0.im, exp[i0].im, exp[i0].re);
        }
    }

    /// `ff_tx_mdct_fwd` with stride 1: `src` holds `2 len` samples, `dst` gets `len`
    /// coefficients.
    pub fn forward(&mut self, dst: &mut [f32], src: &[f32]) {
        assert!(!self.inv && src.len() >= 2 * self.len && dst.len() >= self.len);
        let len2 = self.len >> 1;
        let len4 = self.len >> 2;
        let len3 = len2 * 3;
        let z = &mut self.z;
        let exp = &self.exp;
        for i in 0..len2 {
            let k = 2 * i;
            let idx = self.map[i];
            let (tre, tim) = if k < len2 {
                (-src[len2 + k] + src[len2 - 1 - k], -src[len3 + k] + -src[len3 - 1 - k])
            } else {
                (-src[len2 + k] + -src[5 * len2 - 1 - k], src[k - len2] + -src[len3 - 1 - k])
            };
            let (im, re) = cmul(tre, tim, exp[i].re, exp[i].im);
            z[idx] = Complex { re, im };
        }
        fft_ns(z);
        let mut out = vec![0.0f32; self.len];
        for i in 0..len4 {
            let i0 = len4 + i;
            let i1 = len4 - i - 1;
            let src1 = z[i1];
            let src0 = z[i0];
            (out[2 * i1 + 1], out[2 * i0]) = cmul(src0.re, src0.im, exp[i0].im, exp[i0].re);
            (out[2 * i0 + 1], out[2 * i1]) = cmul(src1.re, src1.im, exp[i1].im, exp[i1].re);
        }
        dst[..self.len].copy_from_slice(&out);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The inverse MDCT against its definition (`ff_tx_mdct_naive_inv`) in double precision.
    #[test]
    fn inverse_matches_definition() {
        for len in [8usize, 16, 32, 64, 128, 256, 1024, 60, 120, 240, 480, 960] {
            let scale = 1.0f32 / len as f32;
            let mut m = Mdct::new(len, true, scale);
            let src: Vec<f32> = (0..len).map(|i| ((i * 7919 % 113) as f32 - 56.0) / 17.0).collect();
            let mut dst = vec![0.0f32; len];
            m.inverse(&mut dst, &src);
            // ff_tx_mdct_naive_inv
            let len2 = len >> 1;
            let phase = PI / (4.0 * len as f64);
            let sc = scale as f64;
            let mut maxerr = 0.0f64;
            for i in 0..len2 {
                let i_d = phase * (4 * len2 - 2 * i - 1) as f64;
                let i_u = phase * (3 * len + 2 * i + 1) as f64;
                let (mut sd, mut su) = (0.0f64, 0.0f64);
                for j in 0..len {
                    let a = (2 * j + 1) as f64;
                    let v = src[j] as f64;
                    sd += v * (a * i_d).cos();
                    su += v * (a * i_u).cos();
                }
                maxerr = maxerr.max((dst[i] as f64 - sd * sc).abs());
                maxerr = maxerr.max((dst[i + len2] as f64 - -su * sc).abs());
            }
            assert!(maxerr < 1e-4, "len {len}: max error {maxerr}");
        }
    }

    /// The forward MDCT against its definition (`ff_tx_mdct_naive_fwd`).
    #[test]
    fn forward_matches_definition() {
        for len in [8usize, 64, 1024] {
            let scale = -2.0f32;
            let mut m = Mdct::new(len, false, scale);
            let src: Vec<f32> = (0..2 * len).map(|i| ((i * 104729 % 211) as f32 - 105.0) / 50.0).collect();
            let mut dst = vec![0.0f32; len];
            m.forward(&mut dst, &src);
            let phase = PI / (4.0 * len as f64);
            let mut maxerr = 0.0f64;
            for i in 0..len {
                let mut sum = 0.0f64;
                for j in 0..2 * len {
                    let a = (2 * j + 1 + len) as f64 * (2 * i + 1) as f64;
                    sum += src[j] as f64 * (a * phase).cos();
                }
                maxerr = maxerr.max((dst[i] as f64 - sum * scale as f64).abs() / (len as f64));
            }
            assert!(maxerr < 1e-4, "len {len}: max error {maxerr}");
        }
    }
}
