//! Vertical scaling and output of one row: planar 8-bit, NV12 chroma and packed BGRA.
//!
//! Follows FFmpeg's libswscale/output.c (`yuv2planeX_8_c`, `yuv2plane1_8_c`,
//! `yuv2nv12cX_c`, `yuv2rgb_full_{X,2,1}_c_template`, `yuv2rgb_{X,2,1}_c_template` for 32-bit
//! targets), libswscale/vscale.c (which writer a row gets), libswscale/x86/yuv2yuvX.asm and
//! the MMXEXT packed writers of libswscale/x86/swscale_template.c (`yuv2rgb32_X`,
//! `yuv2rgb32_2`, `yuv2rgb32_1`), plus the unscaled YUV 4:2:0 -> RGB32 converters of
//! libswscale/yuv2rgb.c (`yuv2rgb_c_32`) and libswscale/x86/yuv_2_rgb.asm
//! (`ff_yuv_420_rgb32_ssse3`, used from 16 pixels wide): the x86 ffmpeg build uses those by default and they round
//! differently from the C code, so they are reproduced here operation by operation.
//!
//! Rust port of FFmpeg (LGPL-2.1-or-later), see NOTICE.

// Index loops kept as in the C code they follow.
#![allow(clippy::needless_range_loop, clippy::explicit_counter_loop)]

use super::init::Yuv2Rgb;

/// The dither swscale applies to 8-bit sources: a constant 64 (`sws_pb_64`).
const DITHER: i32 = 64;
pub(super) const PLAIN: [u8; 8] = [DITHER as u8; 8];

/// `ff_dither_8x8_128`, for sources above 8 bits.
const DITHER_128: [[u8; 8]; 8] = [
    [36, 68, 60, 92, 34, 66, 58, 90],
    [100, 4, 124, 28, 98, 2, 122, 26],
    [52, 84, 44, 76, 50, 82, 42, 74],
    [116, 20, 108, 12, 114, 18, 106, 10],
    [32, 64, 56, 88, 38, 70, 62, 94],
    [96, 0, 120, 24, 102, 6, 126, 30],
    [48, 80, 40, 72, 54, 86, 46, 78],
    [112, 16, 104, 8, 118, 22, 110, 14],
];

/// The dither of output row `y`, its pattern moved `by` columns.
pub(super) fn dither_row(y: usize, by: usize) -> [u8; 8] {
    let mut r = DITHER_128[y & 7];
    r.rotate_left(by);
    r
}

/// swscale_unscaled.c's `dithers` for samples losing 1 to 4 bits (they repeat every 4 rows and
/// columns).
const DITHERS: [[[u8; 4]; 4]; 4] = [
    [[0, 1, 0, 1], [1, 0, 1, 0], [0, 1, 0, 1], [1, 0, 1, 0]],
    [[1, 2, 1, 2], [3, 0, 3, 0], [1, 2, 1, 2], [3, 0, 3, 0]],
    [[2, 4, 3, 5], [6, 0, 7, 1], [3, 5, 2, 4], [7, 1, 6, 0]],
    [[4, 8, 7, 11], [12, 0, 15, 3], [6, 10, 5, 9], [14, 2, 13, 1]],
];

/// `DITHER_COPY`: row `y` of samples `shift` bits deeper than 8 as bytes.
pub(super) fn dither_copy(src: &[u8], shift: u32, y: usize, full_luma: bool, dst: &mut [u8]) {
    let dith = DITHERS[(shift as usize).clamp(1, 4) - 1][y & 3].map(|d| d as u32);
    let most = (1u32 << (8 + shift)) - 1;
    for (i, (d, s)) in dst.iter_mut().zip(src.as_chunks::<2>().0).enumerate() {
        let (v, di) = ((u16::from_le_bytes(*s) as u32).min(most), dith[i & 3]);
        *d = if full_luma {
            (v - (v >> 8) + di) >> shift
        } else {
            let t = (v + di) >> shift;
            t - (t >> 8)
        } as u8;
    }
}

#[inline(always)]
fn clip_u8(v: i32) -> u8 {
    v.clamp(0, 255) as u8
}

/// x86 `pmulhw`.
#[inline(always)]
fn mulhw(a: i16, b: i16) -> i16 {
    ((a as i32 * b as i32) >> 16) as i16
}

/// x86 `packuswb` of one lane.
#[inline(always)]
fn sat_u8(v: i16) -> u8 {
    v.clamp(0, 255) as u8
}

/// `yuv2plane1_8_c` (the SSE2 version gives the same bytes for 15-bit input).
pub(super) fn plane1(src: &[i16], dst: &mut [u8], dith: &[u8; 8]) {
    for (d, s) in dst.chunks_mut(8).zip(src.chunks(8)) {
        for ((d, &s), &di) in d.iter_mut().zip(s).zip(dith) {
            *d = clip_u8((s as i32 + di as i32) >> 7);
        }
    }
}

/// `yuv2planeX_8_c` (and the SSE2/AVX `ff_yuv2planeX_8`, which give the same bytes).
pub(super) fn plane_x_c(filter: &[i16], src: &[&[i16]], dst: &mut [u8], dith: &[u8; 8]) {
    let start: [i32; CHUNK] = std::array::from_fn(|i| (dith[i & 7] as i32) << 12);
    for (c, d) in dst.chunks_mut(CHUNK).enumerate() {
        let o = c * CHUNK;
        let mut acc = start;
        let acc = &mut acc[..d.len()];
        for (line, &f) in src.iter().zip(filter) {
            let f = f as i32;
            for (a, &s) in acc.iter_mut().zip(&line[o..o + d.len()]) {
                *a = a.wrapping_add(s as i32 * f);
            }
        }
        for (d, &a) in d.iter_mut().zip(acc.iter()) {
            *d = clip_u8(a >> 19);
        }
    }
}

/// Columns processed at a time by the vertical scalers (accumulators stay in registers or
/// on the stack).
const CHUNK: usize = 256;

/// x86 `ff_yuv2yuvX_{sse2,sse3,avx2}` (swscale's default vertical scaler for planar 8-bit
/// output when SWS_ACCURATE_RND is off): 16-bit accumulation of `pmulhw` products.
pub(super) fn plane_x_mmx(filter: &[i16], src: &[&[i16]], dst: &mut [u8], dith: &[u8; 8]) {
    let start: [i16; CHUNK] = std::array::from_fn(|i| ((((filter.len() as i32 - 1) << 3) + dith[i & 7] as i32) >> 4) as i16);
    for (c, d) in dst.chunks_mut(CHUNK).enumerate() {
        let o = c * CHUNK;
        let mut acc = start;
        let acc = &mut acc[..d.len()];
        for (line, &f) in src.iter().zip(filter) {
            super::fast::mulhw_acc(acc, &line[o..o + d.len()], f);
        }
        for (d, &a) in d.iter_mut().zip(acc.iter()) {
            *d = sat_u8(a >> 3);
        }
    }
}

/// `yuv2nv12cX_c` (the AVX2 version gives the same bytes).
pub(super) fn nv12_cx(filter: &[i16], u: &[&[i16]], v: &[&[i16]], dst: &mut [u8]) {
    for (c, d) in dst.chunks_mut(2 * CHUNK).enumerate() {
        let o = c * CHUNK;
        let n = d.len() / 2;
        let mut au = [DITHER << 12; CHUNK];
        let mut av = [DITHER << 12; CHUNK];
        for j in 0..filter.len() {
            let f = filter[j] as i32;
            for (a, &s) in au[..n].iter_mut().zip(&u[j][o..o + n]) {
                *a = a.wrapping_add(s as i32 * f);
            }
            for (a, &s) in av[..n].iter_mut().zip(&v[j][o..o + n]) {
                *a = a.wrapping_add(s as i32 * f);
            }
        }
        for i in 0..n {
            d[2 * i] = clip_u8(au[i] >> 19);
            d[2 * i + 1] = clip_u8(av[i] >> 19);
        }
    }
}

/// The source rows and weights of one packed output row.
pub(super) struct PackedRow<'a> {
    pub lum_filter: &'a [i16],
    pub lum: &'a [&'a [i16]],
    pub chr_filter: &'a [i16],
    pub u: &'a [&'a [i16]],
    pub v: &'a [&'a [i16]],
    /// Alpha rows when the source and destination both carry alpha.
    pub alpha: Option<&'a [&'a [i16]]>,
}

/// Which `yuv2packed*` call `packed_vscale()` makes for a row.
enum PackedCall {
    One { uvalpha: i32 },
    Two { yalpha: i32, uvalpha: i32 },
    X,
}

fn packed_call(row: &PackedRow) -> PackedCall {
    let (lf, cf) = (row.lum_filter, row.chr_filter);
    // The filters are read as uint16_t there.
    let u = |x: i16| x as u16 as i32;
    if lf.len() == 1 && cf.len() == 1 {
        PackedCall::One { uvalpha: 0 }
    } else if lf.len() == 1 && cf.len() == 2 && u(cf[0]) + u(cf[1]) == 4096 && u(cf[1]) <= 4096 {
        PackedCall::One { uvalpha: cf[1] as i32 }
    } else if lf.len() == 2
        && cf.len() == 2
        && u(lf[0]) + u(lf[1]) == 4096
        && u(lf[1]) <= 4096
        && u(cf[0]) + u(cf[1]) == 4096
        && u(cf[1]) <= 4096
    {
        PackedCall::Two { yalpha: lf[1] as i32, uvalpha: cf[1] as i32 }
    } else {
        PackedCall::X
    }
}

#[inline(always)]
fn write_full(c: &Yuv2Rgb, dst: &mut [u8], y: i32, a: Option<i32>, u: i32, v: i32) {
    let mut y = y - c.y_offset;
    y = y.wrapping_mul(c.y_coeff);
    y = y.wrapping_add(1 << 21);
    let mut r = y.wrapping_add(v.wrapping_mul(c.v2r));
    let mut g = y.wrapping_add(v.wrapping_mul(c.v2g)).wrapping_add(u.wrapping_mul(c.u2g));
    let mut b = y.wrapping_add(u.wrapping_mul(c.u2b));
    if (r | g | b) as u32 & 0xC000_0000 != 0 {
        let clip30 = |x: i32| if x & !((1 << 30) - 1) != 0 { (!x >> 31) & ((1 << 30) - 1) } else { x };
        r = clip30(r);
        g = clip30(g);
        b = clip30(b);
    }
    dst[0] = (b >> 22) as u8;
    dst[1] = (g >> 22) as u8;
    dst[2] = (r >> 22) as u8;
    dst[3] = match a {
        Some(a) => a as u8,
        None => 255,
    };
}

#[inline(always)]
fn clip_alpha(a: i32) -> i32 {
    if a & 0x100 != 0 { a.clamp(0, 255) } else { a }
}

/// Packed BGRA with full horizontal chroma (`yuv2bgra32_full_*` / `yuv2bgrx32_full_*`).
pub(super) fn bgra_full(c: &Yuv2Rgb, row: &PackedRow, dst: &mut [u8]) {
    let w = dst.len() / 4;
    match packed_call(row) {
        PackedCall::One { uvalpha } => {
            let (b0, u0, v0) = (row.lum[0], row.u[0], row.v[0]);
            let a0 = row.alpha.map(|a| a[0]);
            for i in 0..w {
                let y = b0[i] as i32 * 4;
                let (u, v) = if uvalpha == 0 {
                    ((u0[i] as i32 - (128 << 7)) * 4, (v0[i] as i32 - (128 << 7)) * 4)
                } else {
                    let (u1, v1) = (row.u[1], row.v[1]);
                    let ua1 = 4096 - uvalpha;
                    (
                        (u0[i] as i32 * ua1 + u1[i] as i32 * uvalpha - (128 << 19)) >> 10,
                        (v0[i] as i32 * ua1 + v1[i] as i32 * uvalpha - (128 << 19)) >> 10,
                    )
                };
                let a = a0.map(|a0| clip_alpha((a0[i] as i32 + 64) >> 7));
                write_full(c, &mut dst[i * 4..i * 4 + 4], y, a, u, v);
            }
        }
        PackedCall::Two { yalpha, uvalpha } => {
            let (ya1, ua1) = (4096 - yalpha, 4096 - uvalpha);
            for i in 0..w {
                let y = (row.lum[0][i] as i32 * ya1 + row.lum[1][i] as i32 * yalpha) >> 10;
                let u = (row.u[0][i] as i32 * ua1 + row.u[1][i] as i32 * uvalpha - (128 << 19)) >> 10;
                let v = (row.v[0][i] as i32 * ua1 + row.v[1][i] as i32 * uvalpha - (128 << 19)) >> 10;
                let a = row.alpha.map(|al| clip_alpha((al[0][i] as i32 * ya1 + al[1][i] as i32 * yalpha + (1 << 18)) >> 19));
                write_full(c, &mut dst[i * 4..i * 4 + 4], y, a, u, v);
            }
        }
        PackedCall::X => {
            // Accumulate a chunk of columns tap by tap, then convert.
            let mut o = 0;
            while o < w {
                let n = CHUNK.min(w - o);
                let mut y = [1i32 << 9; CHUNK];
                let mut u = [(1i32 << 9) - (128 << 19); CHUNK];
                let mut v = [(1i32 << 9) - (128 << 19); CHUNK];
                let mut a = [1i32 << 18; CHUNK];
                mac_i32(&mut y[..n], row.lum, row.lum_filter, o);
                mac_i32(&mut u[..n], row.u, row.chr_filter, o);
                mac_i32(&mut v[..n], row.v, row.chr_filter, o);
                if let Some(al) = row.alpha {
                    mac_i32(&mut a[..n], al, row.lum_filter, o);
                }
                for k in 0..n {
                    let al = row.alpha.map(|_| clip_alpha(a[k] >> 19));
                    let i = o + k;
                    write_full(c, &mut dst[i * 4..i * 4 + 4], y[k] >> 10, al, u[k] >> 10, v[k] >> 10);
                }
                o += n;
            }
        }
    }
}

#[inline(always)]
fn write_pair_table(c: &Yuv2Rgb, dst: &mut [u8], y1: i32, y2: i32, u: i32, v: i32) {
    let ui = (u + super::init::TABLE_HEADROOM).clamp(0, c.rv.len() as i32 - 1) as usize;
    let vi = (v + super::init::TABLE_HEADROOM).clamp(0, c.rv.len() as i32 - 1) as usize;
    let (r, g, b) = (c.rv[vi], c.gu[ui] + c.gv[vi], c.bu[ui]);
    dst[0] = c.lut(b, y1);
    dst[1] = c.lut(g, y1);
    dst[2] = c.lut(r, y1);
    dst[3] = 255;
    dst[4] = c.lut(b, y2);
    dst[5] = c.lut(g, y2);
    dst[6] = c.lut(r, y2);
    dst[7] = 255;
}

/// Packed BGRA from half-width chroma with the C table writers (`yuv2rgbx32_*_c`).
pub(super) fn bgra_half_c(c: &Yuv2Rgb, row: &PackedRow, dst: &mut [u8]) {
    let pairs = dst.len() / 8;
    match packed_call(row) {
        PackedCall::One { uvalpha } => {
            let b0 = row.lum[0];
            for i in 0..pairs {
                let y1 = (b0[2 * i] as i32 + 64) >> 7;
                let y2 = (b0[2 * i + 1] as i32 + 64) >> 7;
                let (u, v) = if uvalpha == 0 {
                    ((row.u[0][i] as i32 + 64) >> 7, (row.v[0][i] as i32 + 64) >> 7)
                } else {
                    let ua1 = 4096 - uvalpha;
                    (
                        (row.u[0][i] as i32 * ua1 + row.u[1][i] as i32 * uvalpha + (128 << 11)) >> 19,
                        (row.v[0][i] as i32 * ua1 + row.v[1][i] as i32 * uvalpha + (128 << 11)) >> 19,
                    )
                };
                write_pair_table(c, &mut dst[i * 8..i * 8 + 8], y1, y2, u, v);
            }
        }
        PackedCall::Two { yalpha, uvalpha } => {
            let (ya1, ua1) = (4096 - yalpha, 4096 - uvalpha);
            for i in 0..pairs {
                let y1 = (row.lum[0][2 * i] as i32 * ya1 + row.lum[1][2 * i] as i32 * yalpha) >> 19;
                let y2 = (row.lum[0][2 * i + 1] as i32 * ya1 + row.lum[1][2 * i + 1] as i32 * yalpha) >> 19;
                let u = (row.u[0][i] as i32 * ua1 + row.u[1][i] as i32 * uvalpha) >> 19;
                let v = (row.v[0][i] as i32 * ua1 + row.v[1][i] as i32 * uvalpha) >> 19;
                write_pair_table(c, &mut dst[i * 8..i * 8 + 8], y1, y2, u, v);
            }
        }
        PackedCall::X => {
            for i in 0..pairs {
                let (mut y1, mut y2, mut u, mut v) = (1i32 << 18, 1i32 << 18, 1i32 << 18, 1i32 << 18);
                for (line, &f) in row.lum.iter().zip(row.lum_filter) {
                    y1 = y1.wrapping_add(line[2 * i] as i32 * f as i32);
                    y2 = y2.wrapping_add(line[2 * i + 1] as i32 * f as i32);
                }
                for j in 0..row.chr_filter.len() {
                    let f = row.chr_filter[j] as i32;
                    u = u.wrapping_add(row.u[j][i] as i32 * f);
                    v = v.wrapping_add(row.v[j][i] as i32 * f);
                }
                write_pair_table(c, &mut dst[i * 8..i * 8 + 8], y1 >> 19, y2 >> 19, u >> 19, v >> 19);
            }
        }
    }
}

/// The colour step every MMX packed writer shares (`YSCALEYUV2RGBX`): 8x scaled Y, U, V
/// in, saturated B, G, R out.
#[inline(always)]
fn mmx_rgb(c: &Yuv2Rgb, y: i16, u8x: i16, v8x: i16) -> [u8; 3] {
    let u = u8x.wrapping_sub(0x400);
    let v = v8x.wrapping_sub(0x400);
    let ug = mulhw(u, c.mmx_ug);
    let vg = mulhw(v, c.mmx_vg);
    let ub = mulhw(u, c.mmx_ub);
    let vr = mulhw(v, c.mmx_vr);
    let yy = mulhw(y.wrapping_sub(c.mmx_y_offset), c.mmx_y_coeff);
    let g = ug.wrapping_add(vg);
    [sat_u8(yy.wrapping_add(ub)), sat_u8(yy.wrapping_add(g)), sat_u8(yy.wrapping_add(vr))]
}

/// Packed BGRA from half-width chroma with the x86 MMXEXT writers (`yuv2rgb32_{X,2,1}`).
pub(super) fn bgra_half_mmx(c: &Yuv2Rgb, row: &PackedRow, dst: &mut [u8]) {
    let w = dst.len() / 4;
    let px = |dst: &mut [u8], i: usize, y: i16, u: i16, v: i16| {
        let [b, g, r] = mmx_rgb(c, y, u, v);
        dst[i * 4] = b;
        dst[i * 4 + 1] = g;
        dst[i * 4 + 2] = r;
        dst[i * 4 + 3] = 255;
    };
    match packed_call(row) {
        PackedCall::One { uvalpha } => {
            let b0 = row.lum[0];
            for i in 0..w {
                let ci = i / 2;
                let (u, v) = if uvalpha < 2048 {
                    (row.u[0][ci] >> 4, row.v[0][ci] >> 4)
                } else {
                    // psrlw of the wrapped 16-bit sum.
                    (
                        ((row.u[0][ci] as u16).wrapping_add(row.u[1][ci] as u16) >> 5) as i16,
                        ((row.v[0][ci] as u16).wrapping_add(row.v[1][ci] as u16) >> 5) as i16,
                    )
                };
                px(dst, i, b0[i] >> 4, u, v);
            }
        }
        PackedCall::Two { .. } => {
            // lumMmxFilter[2] / chrMmxFilter[2] hold the weight of the first row.
            let (lc, cc) = (row.lum_filter[0], row.chr_filter[0]);
            for i in 0..w {
                let ci = i / 2;
                let lerp = |a: i16, b: i16, w: i16| mulhw(a.wrapping_sub(b), w).wrapping_add(b >> 4);
                let y = lerp(row.lum[0][i], row.lum[1][i], lc);
                let u = lerp(row.u[0][ci], row.u[1][ci], cc);
                let v = lerp(row.v[0][ci], row.v[1][ci], cc);
                px(dst, i, y, u, v);
            }
        }
        PackedCall::X => {
            // Columns in even-sized chunks so each chunk has its own chroma samples.
            let mut o = 0;
            while o < w {
                let n = CHUNK.min(w - o);
                let cn = n.div_ceil(2);
                let mut y = [4i16; CHUNK];
                let mut u = [4i16; CHUNK];
                let mut v = [4i16; CHUNK];
                mac_mulhw(&mut y[..n], row.lum, row.lum_filter, o);
                mac_mulhw(&mut u[..cn], row.u, row.chr_filter, o / 2);
                mac_mulhw(&mut v[..cn], row.v, row.chr_filter, o / 2);
                for k in 0..n {
                    px(dst, o + k, y[k], u[k / 2], v[k / 2]);
                }
                o += n;
            }
        }
    }
}

/// One row of `ff_yuv_420_rgb32_ssse3` (BGRA in memory): the 8x scaled samples go through
/// `pmulhw` with saturating adds. An odd last pixel uses the last chroma sample, as the
/// wrapper's `YUV2RGB_ODD_PIXEL` block does.
pub(super) fn yuv420_bgra_ssse3(c: &Yuv2Rgb, py: &[u8], pu: &[u8], pv: &[u8], dst: &mut [u8]) {
    let w = dst.len() / 4;
    let done = super::fast::yuv420_bgra_simd(c, py, pu, pv, dst);
    for x in done..w {
        let ci = x / 2;
        let u = ((pu[ci] as i16) << 3).saturating_sub(0x400);
        let v = ((pv[ci] as i16) << 3).saturating_sub(0x400);
        let y = ((py[x] as i16) << 3).wrapping_sub(c.mmx_y_offset);
        let g = mulhw(u, c.mmx_ug).saturating_add(mulhw(v, c.mmx_vg));
        let yy = mulhw(y, c.mmx_y_coeff);
        let px = &mut dst[x * 4..x * 4 + 4];
        px[0] = sat_u8(yy.saturating_add(mulhw(u, c.mmx_ub)));
        px[1] = sat_u8(yy.saturating_add(g));
        px[2] = sat_u8(yy.saturating_add(mulhw(v, c.mmx_vr)));
        px[3] = 255;
    }
}

/// One row of `yuv2rgb_c_32` (tables), for pictures narrower than 16 pixels.
pub(super) fn yuv420_bgra_c(c: &Yuv2Rgb, py: &[u8], pu: &[u8], pv: &[u8], dst: &mut [u8]) {
    let w = dst.len() / 4;
    for x in 0..w {
        let ci = x / 2;
        let ui = pu[ci] as usize + super::init::TABLE_HEADROOM as usize;
        let vi = pv[ci] as usize + super::init::TABLE_HEADROOM as usize;
        let (r, g, b) = (c.rv[vi], c.gu[ui] + c.gv[vi], c.bu[ui]);
        let y = py[x] as i32;
        let px = &mut dst[x * 4..x * 4 + 4];
        px[0] = c.lut(b, y);
        px[1] = c.lut(g, y);
        px[2] = c.lut(r, y);
        px[3] = 255;
    }
}

/// `acc[k] += Σ lines[j][o + k] * filter[j]` (wrapping 32-bit, as the C writers).
#[inline]
fn mac_i32(acc: &mut [i32], lines: &[&[i16]], filter: &[i16], o: usize) {
    let n = acc.len();
    for (line, &f) in lines.iter().zip(filter) {
        let f = f as i32;
        for (a, &s) in acc.iter_mut().zip(&line[o..o + n]) {
            *a = a.wrapping_add(s as i32 * f);
        }
    }
}

/// `acc[k] += Σ pmulhw(lines[j][o + k], filter[j])` (wrapping 16-bit, as the MMX writers).
#[inline]
fn mac_mulhw(acc: &mut [i16], lines: &[&[i16]], filter: &[i16], o: usize) {
    let n = acc.len();
    for (line, &f) in lines.iter().zip(filter) {
        super::fast::mulhw_acc(acc, &line[o..o + n], f);
    }
}
