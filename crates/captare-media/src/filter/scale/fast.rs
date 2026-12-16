//! Recording's conversion, BGRA -> YUV 4:2:0 at the same size, in one pass over the picture.
//!
//! Gives the bytes of the general path (libswscale/input.c `bgr32ToY_c` and
//! `bgr32ToUV_half_c`, a unit horizontal filter, `yuv2plane1_8_c` for luma, the vertical
//! chroma filter of `output.rs`), but each worker converts a strip of rows straight from
//! the pixels, so the picture is read once and no full-size intermediate buffers are made.
//!
//! Also the horizontal filter loop (`hScale8To15_c`, `hScale16To15_c` of
//! libswscale/swscale.c) with SSE2 multiply-adds.
//!
//! Rust port of FFmpeg (LGPL-2.1-or-later), see NOTICE.

use super::init::{BY, BU, BV, FilterBank, GU, GV, GY, RU, RV, RY};
use super::{Plan, SrcView, output};
use crate::types::{PixelFormat, VideoFrame};

/// The plan qualifies: unscaled luma, chroma from pixel pairs copied horizontally, 4:2:0 out.
pub(super) fn applies(p: &Plan, dst: PixelFormat) -> bool {
    p.fused_luma && p.hchr_id && p.chr_src_hsub == 1 && p.chr_dst_vsub == 1 && matches!(dst, PixelFormat::Yuv420p | PixelFormat::Nv12)
}

/// Luma bytes of one row: `((Y14 << 1) + 64) >> 7` with `Y14` from `bgr32ToY_c`. For the
/// limited-range tables `Y14` stays within 1024..15100, so this is `(Y14 + 32) >> 6` and
/// needs no clipping.
pub(super) fn y8_row(src: &[u8], t: &[i32; 9], dst: &mut [u8]) {
    // SAFETY: SSE2 is part of the x86_64 baseline; the function reads `src` and writes
    // `dst` only within the bounds it checks.
    #[cfg(target_arch = "x86_64")]
    let done = unsafe { sse2::y8_row(src, t, dst) };
    #[cfg(not(target_arch = "x86_64"))]
    let done = 0;
    let (ry, gy, by) = (t[RY], t[GY], t[BY]);
    for (d, px) in dst[done..].iter_mut().zip(src[done * 4..].as_chunks::<4>().0.iter()) {
        let (b, g, r) = (px[0] as i32, px[1] as i32, px[2] as i32);
        let y14 = (ry * r + gy * g + by * b + (32 << 14) + (1 << 8)) >> 9;
        *d = ((((y14 << 1).min(32767)) + 64) >> 7).clamp(0, 255) as u8;
    }
}

/// 15-bit chroma lines of one row from pixel pairs (`bgr32ToUV_half_c`, then the unit
/// horizontal filter's `<< 1`).
pub(super) fn uv15_half_row(src: &[u8], t: &[i32; 9], du: &mut [i16], dv: &mut [i16]) {
    // SAFETY: SSE2 is part of the x86_64 baseline; bounds are checked inside.
    #[cfg(target_arch = "x86_64")]
    let done = unsafe { sse2::uv15_half_row(src, t, du, dv) };
    #[cfg(not(target_arch = "x86_64"))]
    let done = 0;
    let (ru, gu, bu, rv, gv, bv) = (t[RU], t[GU], t[BU], t[RV], t[GV], t[BV]);
    for ((u, v), px) in du[done..].iter_mut().zip(dv[done..].iter_mut()).zip(src[done * 8..].as_chunks::<8>().0.iter()) {
        let b = px[0] as i32 + px[4] as i32;
        let g = px[1] as i32 + px[5] as i32;
        let r = px[2] as i32 + px[6] as i32;
        let u14 = (ru * r + gu * g + bu * b + (256 << 15) + (1 << 9)) >> 10;
        let v14 = (rv * r + gv * g + bv * b + (256 << 15) + (1 << 9)) >> 10;
        *u = ((u14 as i16 as u16 as i32) << 1).min(32767) as i16;
        *v = ((v14 as i16 as u16 as i32) << 1).min(32767) as i16;
    }
}

/// One horizontally filtered line: `min(Σ src[pos + j] * coef[j] >> shift, 32767)`.
/// `src` holds at least `pos + size` samples for every output (the callers pad it) and
/// the filter size is a multiple of 4 (swscale's x86 alignment) or 1.
pub(super) fn hscale(src: &[i16], f: &FilterBank, dst: &mut [i16], shift: u32) {
    let n = f.size;
    #[cfg(target_arch = "x86_64")]
    if n.is_multiple_of(4) && f.pos.iter().all(|&p| p as usize + n <= src.len()) && f.pos.len() >= dst.len() {
        // SAFETY: SSE2 is part of the x86_64 baseline; every read stays within `src` and
        // `f.coef` as checked just above, and writes stay within `dst`.
        unsafe { sse2::hscale(src, f, dst, shift) };
        return;
    }
    for (i, d) in dst.iter_mut().enumerate() {
        let p = f.pos[i] as usize;
        let c = &f.coef[i * n..(i + 1) * n];
        let s = &src[p..p + n];
        let mut val: i32 = 0;
        for j in 0..n {
            val = val.wrapping_add(s[j] as i32 * c[j] as i32);
        }
        *d = (val >> shift).min(32767) as i16;
    }
}

/// `acc[k] += pmulhw(line[k], f)` with wrapping 16-bit adds: the inner step of swscale's
/// x86 vertical scalers (`yuv2yuvX`, the MMX packed writers).
pub(super) fn mulhw_acc(acc: &mut [i16], line: &[i16], f: i16) {
    let n = acc.len().min(line.len());
    #[cfg(target_arch = "x86_64")]
    // SAFETY: SSE2 is part of the x86_64 baseline; reads and writes stay below `n`.
    let done = unsafe { sse2::mulhw_acc(&mut acc[..n], &line[..n], f) };
    #[cfg(not(target_arch = "x86_64"))]
    let done = 0;
    for (a, &x) in acc[done..n].iter_mut().zip(&line[done..n]) {
        *a = a.wrapping_add(((x as i32 * f as i32) >> 16) as i16);
    }
}

/// The 8x scaled colour step of `ff_yuv_420_rgb32_ssse3` for 16 pixels at a time; returns
/// how many pixels it wrote (a multiple of 16), the caller does the rest.
pub(super) fn yuv420_bgra_simd(c: &super::init::Yuv2Rgb, py: &[u8], pu: &[u8], pv: &[u8], dst: &mut [u8]) -> usize {
    #[cfg(target_arch = "x86_64")]
    {
        // SAFETY: SSE2 is part of the x86_64 baseline; bounds are checked inside.
        unsafe { sse2::yuv420_bgra(c, py, pu, pv, dst) }
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        let _ = (c, py, pu, pv, dst);
        0
    }
}

#[cfg(target_arch = "x86_64")]
mod sse2 {
    use super::FilterBank;
    use super::{BU, BV, BY, GU, GV, GY, RU, RV, RY};
    use std::arch::x86_64::*;

    /// Sums lane pairs (0+1, 2+3) of `m0` and `m1`: [m0₀+m0₁, m0₂+m0₃, m1₀+m1₁, m1₂+m1₃].
    #[inline(always)]
    unsafe fn pair_sums(m0: __m128i, m1: __m128i) -> __m128i {
        unsafe {
            let e0 = _mm_shuffle_epi32::<0b11_01_10_00>(m0);
            let e1 = _mm_shuffle_epi32::<0b11_01_10_00>(m1);
            _mm_add_epi32(_mm_unpacklo_epi64(e0, e1), _mm_unpackhi_epi64(e0, e1))
        }
    }

    /// Coefficients in (B, G, R, A) order for `pmaddwd`; every one fits in an i16.
    #[inline(always)]
    unsafe fn coefs(b: i32, g: i32, r: i32) -> __m128i {
        unsafe { _mm_setr_epi16(b as i16, g as i16, r as i16, 0, b as i16, g as i16, r as i16, 0) }
    }

    pub(super) unsafe fn mulhw_acc(acc: &mut [i16], line: &[i16], f: i16) -> usize {
        let n = acc.len().min(line.len()) & !7;
        unsafe {
            let fv = _mm_set1_epi16(f);
            let mut k = 0;
            while k < n {
                let a = _mm_loadu_si128(acc.as_ptr().add(k) as *const __m128i);
                let x = _mm_loadu_si128(line.as_ptr().add(k) as *const __m128i);
                _mm_storeu_si128(acc.as_mut_ptr().add(k) as *mut __m128i, _mm_add_epi16(a, _mm_mulhi_epi16(x, fv)));
                k += 8;
            }
        }
        n
    }

    pub(super) unsafe fn yuv420_bgra(c: &super::super::init::Yuv2Rgb, py: &[u8], pu: &[u8], pv: &[u8], dst: &mut [u8]) -> usize {
        let n = (dst.len() / 4).min(py.len()).min(2 * pu.len()).min(2 * pv.len()) & !15;
        unsafe {
            let zero = _mm_setzero_si128();
            let off = _mm_set1_epi16(0x400);
            let yoff = _mm_set1_epi16(c.mmx_y_offset);
            let (yc, ub, vr, ug, vg) = (
                _mm_set1_epi16(c.mmx_y_coeff),
                _mm_set1_epi16(c.mmx_ub),
                _mm_set1_epi16(c.mmx_vr),
                _mm_set1_epi16(c.mmx_ug),
                _mm_set1_epi16(c.mmx_vg),
            );
            let alpha = _mm_set1_epi8(-1);
            let mut x = 0;
            while x < n {
                let y = _mm_loadu_si128(py.as_ptr().add(x) as *const __m128i);
                let u = _mm_loadl_epi64(pu.as_ptr().add(x / 2) as *const __m128i);
                let v = _mm_loadl_epi64(pv.as_ptr().add(x / 2) as *const __m128i);
                let u = _mm_subs_epi16(_mm_slli_epi16::<3>(_mm_unpacklo_epi8(u, zero)), off);
                let v = _mm_subs_epi16(_mm_slli_epi16::<3>(_mm_unpacklo_epi8(v, zero)), off);
                let cb = _mm_mulhi_epi16(u, ub);
                let cr = _mm_mulhi_epi16(v, vr);
                let cg = _mm_adds_epi16(_mm_mulhi_epi16(u, ug), _mm_mulhi_epi16(v, vg));
                let mut bgr = [[zero; 2]; 3];
                for half in 0..2 {
                    let yy = if half == 0 { _mm_unpacklo_epi8(y, zero) } else { _mm_unpackhi_epi8(y, zero) };
                    let yy = _mm_mulhi_epi16(_mm_sub_epi16(_mm_slli_epi16::<3>(yy), yoff), yc);
                    // Each chroma sample serves two pixels.
                    let dup = |c: __m128i| if half == 0 { _mm_unpacklo_epi16(c, c) } else { _mm_unpackhi_epi16(c, c) };
                    bgr[0][half] = _mm_adds_epi16(yy, dup(cb));
                    bgr[1][half] = _mm_adds_epi16(yy, dup(cg));
                    bgr[2][half] = _mm_adds_epi16(yy, dup(cr));
                }
                let b = _mm_packus_epi16(bgr[0][0], bgr[0][1]);
                let g = _mm_packus_epi16(bgr[1][0], bgr[1][1]);
                let r = _mm_packus_epi16(bgr[2][0], bgr[2][1]);
                let (bg_lo, bg_hi) = (_mm_unpacklo_epi8(b, g), _mm_unpackhi_epi8(b, g));
                let (ra_lo, ra_hi) = (_mm_unpacklo_epi8(r, alpha), _mm_unpackhi_epi8(r, alpha));
                let out = dst.as_mut_ptr().add(x * 4) as *mut __m128i;
                _mm_storeu_si128(out, _mm_unpacklo_epi16(bg_lo, ra_lo));
                _mm_storeu_si128(out.add(1), _mm_unpackhi_epi16(bg_lo, ra_lo));
                _mm_storeu_si128(out.add(2), _mm_unpacklo_epi16(bg_hi, ra_hi));
                _mm_storeu_si128(out.add(3), _mm_unpackhi_epi16(bg_hi, ra_hi));
                x += 16;
            }
        }
        n
    }

    pub(super) unsafe fn hscale(src: &[i16], f: &FilterBank, dst: &mut [i16], shift: u32) {
        let n = f.size;
        unsafe {
            let sh = _mm_cvtsi32_si128(shift as i32);
            for (i, d) in dst.iter_mut().enumerate() {
                let sp = src.as_ptr().add(f.pos[i] as usize);
                let cp = f.coef.as_ptr().add(i * n);
                let mut acc = _mm_setzero_si128();
                let mut j = 0;
                while j + 8 <= n {
                    let s = _mm_loadu_si128(sp.add(j) as *const __m128i);
                    let c = _mm_loadu_si128(cp.add(j) as *const __m128i);
                    acc = _mm_add_epi32(acc, _mm_madd_epi16(s, c));
                    j += 8;
                }
                if j < n {
                    let s = _mm_loadl_epi64(sp.add(j) as *const __m128i);
                    let c = _mm_loadl_epi64(cp.add(j) as *const __m128i);
                    acc = _mm_add_epi32(acc, _mm_madd_epi16(s, c));
                }
                acc = _mm_add_epi32(acc, _mm_shuffle_epi32::<0b01_00_11_10>(acc));
                acc = _mm_add_epi32(acc, _mm_shuffle_epi32::<0b10_11_00_01>(acc));
                let val = _mm_cvtsi128_si32(_mm_sra_epi32(acc, sh));
                *d = val.min(32767) as i16;
            }
        }
    }

    /// Returns how many pixels it converted (a multiple of 16).
    pub(super) unsafe fn y8_row(src: &[u8], t: &[i32; 9], dst: &mut [u8]) -> usize {
        let n = (dst.len().min(src.len() / 4)) & !15;
        if [t[RY], t[GY], t[BY]].iter().any(|&c| c < 0 || c > i16::MAX as i32) {
            return 0;
        }
        unsafe {
            let c = coefs(t[BY], t[GY], t[RY]);
            let zero = _mm_setzero_si128();
            let add = _mm_set1_epi32((32 << 14) + (1 << 8));
            let r32 = _mm_set1_epi32(32);
            let mut x = 0;
            while x < n {
                let mut quads = [zero; 4];
                for (k, q) in quads.iter_mut().enumerate() {
                    let v = _mm_loadu_si128(src.as_ptr().add((x + 4 * k) * 4) as *const __m128i);
                    let lo = _mm_madd_epi16(_mm_unpacklo_epi8(v, zero), c);
                    let hi = _mm_madd_epi16(_mm_unpackhi_epi8(v, zero), c);
                    let y14 = _mm_srai_epi32::<9>(_mm_add_epi32(pair_sums(lo, hi), add));
                    *q = _mm_srai_epi32::<6>(_mm_add_epi32(y14, r32));
                }
                let w0 = _mm_packs_epi32(quads[0], quads[1]);
                let w1 = _mm_packs_epi32(quads[2], quads[3]);
                _mm_storeu_si128(dst.as_mut_ptr().add(x) as *mut __m128i, _mm_packus_epi16(w0, w1));
                x += 16;
            }
            n
        }
    }

    /// Returns how many chroma samples it produced (a multiple of 8).
    pub(super) unsafe fn uv15_half_row(src: &[u8], t: &[i32; 9], du: &mut [i16], dv: &mut [i16]) -> usize {
        let n = (du.len().min(dv.len()).min(src.len() / 8)) & !7;
        if [t[RU], t[GU], t[BU], t[RV], t[GV], t[BV]].iter().any(|&c| c.abs() > i16::MAX as i32) {
            return 0;
        }
        unsafe {
            let cu = coefs(t[BU], t[GU], t[RU]);
            let cv = coefs(t[BV], t[GV], t[RV]);
            let zero = _mm_setzero_si128();
            let add = _mm_set1_epi32((256 << 15) + (1 << 9));
            let mut x = 0;
            while x < n {
                // 16 pixels -> 8 chroma samples, 4 per 128-bit half.
                let mut us = [zero; 2];
                let mut vs = [zero; 2];
                for k in 0..2 {
                    let p = src.as_ptr().add((x + 4 * k) * 8);
                    let a = _mm_loadu_si128(p as *const __m128i);
                    let b = _mm_loadu_si128(p.add(16) as *const __m128i);
                    // Pixel pair sums as (B, G, R, A) words: pairs (0,1), (2,3) of a, then of b.
                    let (al, ah) = (_mm_unpacklo_epi8(a, zero), _mm_unpackhi_epi8(a, zero));
                    let (bl, bh) = (_mm_unpacklo_epi8(b, zero), _mm_unpackhi_epi8(b, zero));
                    let sa = _mm_add_epi16(_mm_unpacklo_epi64(al, ah), _mm_unpackhi_epi64(al, ah));
                    let sb = _mm_add_epi16(_mm_unpacklo_epi64(bl, bh), _mm_unpackhi_epi64(bl, bh));
                    let u = pair_sums(_mm_madd_epi16(sa, cu), _mm_madd_epi16(sb, cu));
                    let v = pair_sums(_mm_madd_epi16(sa, cv), _mm_madd_epi16(sb, cv));
                    us[k] = _mm_srai_epi32::<10>(_mm_add_epi32(u, add));
                    vs[k] = _mm_srai_epi32::<10>(_mm_add_epi32(v, add));
                }
                // u14 is within 0..16384 here, so << 1 needs no clamp.
                let u = _mm_slli_epi16::<1>(_mm_packs_epi32(us[0], us[1]));
                let v = _mm_slli_epi16::<1>(_mm_packs_epi32(vs[0], vs[1]));
                _mm_storeu_si128(du.as_mut_ptr().add(x) as *mut __m128i, u);
                _mm_storeu_si128(dv.as_mut_ptr().add(x) as *mut __m128i, v);
                x += 8;
            }
            n
        }
    }
}

/// The lines of `buf` (source rows from `first` on) chroma row `c` reads, clamped like the
/// general path's.
fn window<'a>(p: &Plan, buf: &'a [i16], cw: usize, first: usize, c: usize) -> Vec<&'a [i16]> {
    (0..p.vchr.size)
        .map(|j| {
            let y = (p.vchr.pos[c] as usize + j).min(p.chr_src_h - 1) - first;
            &buf[y * cw..(y + 1) * cw]
        })
        .collect()
}

/// Converts the picture: workers take strips of chroma rows and the luma rows beside them.
pub(super) fn run(p: &Plan, s: &SrcView, out: &mut VideoFrame, workers: usize) {
    let (w, h) = (out.width as usize, out.height as usize);
    let (ch, cw) = (p.chr_dst_h, p.chr_dst_w);
    let nv12 = out.format == PixelFormat::Nv12;
    let strips = workers.clamp(1, ch.max(1));
    let per = ch.div_ceil(strips);
    let ys = out.strides[0];
    let (y_plane, rest) = out.planes.split_at_mut(1);
    let mut y_rest: &mut [u8] = &mut y_plane[0][..];
    let s1 = out.strides[1];
    let s2 = if nv12 { 0 } else { out.strides[2] };
    let (mut u_rest, mut v_rest): (&mut [u8], &mut [u8]) = if nv12 {
        (&mut rest[0][..], &mut [][..])
    } else {
        let (a, b) = rest.split_at_mut(1);
        (&mut a[0][..], &mut b[0][..])
    };
    let job = |c0: usize, c1: usize, yd: &mut [u8], ud: &mut [u8], vd: &mut [u8]| {
        // Luma rows 2*c0 .. 2*c1 (clipped to the height).
        let (y0, y1) = (2 * c0, (2 * c1).min(h));
        for y in y0..y1 {
            y8_row(s.row(0, y, w * 4), &p.rgb2yuv, &mut yd[(y - y0) * ys..(y - y0) * ys + w]);
        }
        // Source rows the strip's chroma filter reads.
        let first = (c0..c1).map(|c| p.vchr.pos[c] as usize).min().unwrap_or(0);
        let last = (c0..c1).map(|c| p.vchr.pos[c] as usize + p.vchr.size).max().unwrap_or(0).min(p.chr_src_h);
        let rows = last - first;
        let mut u = vec![0i16; rows * cw];
        let mut v = vec![0i16; rows * cw];
        for r in 0..rows {
            uv15_half_row(s.row(0, first + r, w * 4), &p.rgb2yuv, &mut u[r * cw..(r + 1) * cw], &mut v[r * cw..(r + 1) * cw]);
        }
        // The lines of `buf` (rows first..last) chroma row `c` reads, clamped like the
        // general path's.
        for c in c0..c1 {
            let ul = window(p, &u, cw, first, c);
            let vl = window(p, &v, cw, first, c);
            let taps = p.vchr.taps(c);
            if nv12 {
                output::nv12_cx(taps, &ul, &vl, &mut ud[(c - c0) * s1..(c - c0) * s1 + 2 * cw]);
            } else {
                for (l, d, st) in [(&ul, &mut *ud, s1), (&vl, &mut *vd, s2)] {
                    let d = &mut d[(c - c0) * st..(c - c0) * st + cw];
                    if taps.len() == 1 {
                        output::plane1(l[0], d, &output::PLAIN);
                    } else if (c << 1) + 2 < h {
                        output::plane_x_mmx(taps, l, d, &output::PLAIN);
                    } else {
                        output::plane_x_c(taps, l, d, &output::PLAIN);
                    }
                }
            }
        }
    };
    std::thread::scope(|sc| {
        let job = &job;
        let mut c0 = 0;
        while c0 < ch {
            let c1 = (c0 + per).min(ch);
            let ylen = (((2 * c1).min(h) - 2 * c0) * ys).min(y_rest.len());
            let (yd, yt) = std::mem::take(&mut y_rest).split_at_mut(ylen);
            y_rest = yt;
            let ulen = ((c1 - c0) * s1).min(u_rest.len());
            let (ud, ut) = std::mem::take(&mut u_rest).split_at_mut(ulen);
            u_rest = ut;
            let vlen = ((c1 - c0) * s2).min(v_rest.len());
            let (vd, vt) = std::mem::take(&mut v_rest).split_at_mut(vlen);
            v_rest = vt;
            if c1 == ch || strips == 1 {
                job(c0, c1, yd, ud, vd);
            } else {
                sc.spawn(move || job(c0, c1, yd, ud, vd));
            }
            c0 = c1;
        }
    });
}
