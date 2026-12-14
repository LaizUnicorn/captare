//! Filter coefficients and colour tables of the scaler.
//!
//! Follows FFmpeg's libswscale/utils.c (`initFilter`, `fill_rgb2yuv_table`, the parts of
//! `sws_init_single_context` that pick chroma sizes and positions) and libswscale/yuv2rgb.c
//! (`ff_yuv2rgb_c_init_tables`, 32-bit tables).
//!
//! Rust port of FFmpeg (LGPL-2.1-or-later), see NOTICE.

// Index loops kept as in the C code they follow.
#![allow(clippy::needless_range_loop, clippy::explicit_counter_loop)]

use anyhow::{Result, bail};

use super::Filter;

/// `SWS_MAX_REDUCE_CUTOFF`.
const MAX_REDUCE_CUTOFF: f64 = 0.002;
/// `SWS_MAX_FILTER_SIZE`.
const MAX_FILTER_SIZE: i64 = 256;

/// One direction of scaling: for output sample `i`, `size` taps starting at input `pos[i]`.
#[derive(Debug, Clone)]
pub(super) struct FilterBank {
    pub size: usize,
    pub pos: Vec<i32>,
    pub coef: Vec<i16>,
}

impl FilterBank {
    pub fn taps(&self, i: usize) -> &[i16] {
        &self.coef[i * self.size..(i + 1) * self.size]
    }

    /// Weight `one` on the output's own position and zero elsewhere (alignment padding
    /// included): a plain copy.
    pub fn is_identity(&self, one: i16) -> bool {
        (0..self.pos.len()).all(|i| {
            let p = self.pos[i] as usize;
            p <= i && i < p + self.size && self.taps(i).iter().enumerate().all(|(j, &c)| c == if p + j == i { one } else { 0 })
        })
    }
}

fn av_log2(v: u32) -> i32 {
    if v == 0 { 0 } else { 31 - v.leading_zeros() as i32 }
}

fn rounded_div(a: i64, b: i64) -> i64 {
    if a >= 0 { (a + (b >> 1)) / b } else { (a - (b >> 1)) / b }
}

/// `get_local_pos()`: chroma sample position in 1/256 of a luma sample, relative to the
/// left (top) edge of the chroma grid.
pub(super) fn local_pos(chr_subsample: u32, pos: i32) -> i32 {
    let mut pos = pos;
    if pos == -1 || pos <= -513 {
        pos = (128 << chr_subsample) - 128;
    }
    pos += 128;
    pos >> chr_subsample
}

/// `initFilter()` with no source/destination vectors, x86 `filterAlign` as given, the
/// default scaler parameters (bicubic B=0 C=0.6, Lanczos 3 taps) and `cpu_flags` with MMX
/// (as the reference ffmpeg build runs on x86-64).
#[allow(clippy::too_many_arguments)]
pub(super) fn init_filter(
    x_inc: i64,
    src_w: i32,
    dst_w: i32,
    filter_align: i32,
    one: i64,
    scaler: Filter,
    src_pos: i32,
    dst_pos: i32,
) -> Result<FilterBank> {
    let dst_w_u = dst_w as usize;
    let fone: i64 = 1i64 << (54 - av_log2((src_w / dst_w) as u32).min(8));
    let mut pos = vec![0i32; dst_w_u];
    let mut filter_size: i64;
    let mut filter: Vec<i64>;

    if (x_inc - 0x10000).abs() < 10 && src_pos == dst_pos {
        filter_size = 1;
        filter = vec![fone; dst_w_u];
        for (i, p) in pos.iter_mut().enumerate() {
            *p = i as i32;
        }
    } else if scaler == Filter::Point {
        filter_size = 1;
        filter = vec![fone; dst_w_u];
        let mut x_dst_in_src: i64 = ((dst_pos as i64 * x_inc) >> 8) - ((src_pos as i64 * 0x8000) >> 7);
        for p in pos.iter_mut() {
            *p = ((x_dst_in_src - ((filter_size - 1) << 15) + (1 << 15)) >> 16) as i32;
            x_dst_in_src += x_inc;
        }
    } else {
        let size_factor: i64 = match scaler {
            Filter::Bicubic => 4,
            Filter::Bilinear => 2,
            Filter::Lanczos => 6,
            Filter::Point => unreachable!(),
        };
        filter_size = if x_inc <= 1 << 16 {
            1 + size_factor
        } else {
            1 + (size_factor * src_w as i64 + dst_w as i64 - 1) / dst_w as i64
        };
        filter_size = filter_size.min(src_w as i64 - 2).max(1);
        let fs = filter_size as usize;
        filter = vec![0i64; dst_w_u * fs];
        let mut x_dst_in_src: i64 = ((dst_pos as i64 * x_inc) >> 7) - ((src_pos as i64 * 0x10000) >> 7);
        // Bicubic B and C in 8.24 fixed point (param defaults 0 and 0.6).
        let b: i64 = 0;
        let c: i64 = (0.6f64 * (1 << 24) as f64) as i64;
        for i in 0..dst_w_u {
            let mut xx: i64 = (x_dst_in_src - (filter_size - 2) * (1i64 << 16)) / (1 << 17);
            pos[i] = xx as i32;
            for j in 0..fs {
                let mut d: i64 = ((xx * (1 << 17)) - x_dst_in_src).abs() << 13;
                if x_inc > 1 << 16 {
                    d = d * dst_w as i64 / src_w as i64;
                }
                let floatd = d as f64 * (1.0 / (1i64 << 30) as f64);
                let coeff: i64 = match scaler {
                    Filter::Bicubic => {
                        let mut coeff: i64 = if d >= 1i64 << 31 {
                            0
                        } else {
                            let dd = (d * d) >> 30;
                            let ddd = (dd * d) >> 30;
                            if d < 1i64 << 30 {
                                (12 * (1i64 << 24) - 9 * b - 6 * c) * ddd
                                    + (-18 * (1i64 << 24) + 12 * b + 6 * c) * dd
                                    + (6 * (1i64 << 24) - 2 * b) * (1i64 << 30)
                            } else {
                                (-b - 6 * c) * ddd + (6 * b + 30 * c) * dd + (-12 * b - 48 * c) * d + (8 * b + 24 * c) * (1i64 << 30)
                            }
                        };
                        coeff /= (1i64 << 54) / fone;
                        coeff
                    }
                    Filter::Lanczos => {
                        let p = 3.0f64;
                        let v = if d != 0 {
                            (floatd * std::f64::consts::PI).sin() * (floatd * std::f64::consts::PI / p).sin()
                                / (floatd * floatd * std::f64::consts::PI * std::f64::consts::PI / p)
                        } else {
                            1.0
                        };
                        if floatd > p { 0 } else { (v * fone as f64) as i64 }
                    }
                    Filter::Bilinear => {
                        let mut coeff = (1i64 << 30) - d;
                        if coeff < 0 {
                            coeff = 0;
                        }
                        coeff * (fone >> 30)
                    }
                    Filter::Point => unreachable!(),
                };
                filter[i * fs + j] = coeff;
                xx += 1;
            }
            x_dst_in_src += 2 * x_inc;
        }
    }

    // No source / destination vectors: filter2 = filter.
    let filter2_size = filter_size as usize;
    let mut filter2 = filter;

    // Try to reduce the filter size (step 1: find the size and shift left).
    let mut min_filter_size: usize = 0;
    for i in (0..dst_w_u).rev() {
        let mut min = filter2_size;
        let mut cut_off: i64 = 0;
        for _ in 0..filter2_size {
            cut_off += filter2[i * filter2_size].abs();
            if cut_off as f64 > MAX_REDUCE_CUTOFF * fone as f64 {
                break;
            }
            // Preserve monotonicity because the core can't handle the filter otherwise.
            if i < dst_w_u - 1 && pos[i] >= pos[i + 1] {
                break;
            }
            for k in 1..filter2_size {
                filter2[i * filter2_size + k - 1] = filter2[i * filter2_size + k];
            }
            filter2[i * filter2_size + filter2_size - 1] = 0;
            pos[i] += 1;
        }
        cut_off = 0;
        for j in (1..filter2_size).rev() {
            cut_off += filter2[i * filter2_size + j].abs();
            if cut_off as f64 > MAX_REDUCE_CUTOFF * fone as f64 {
                break;
            }
            min -= 1;
        }
        min_filter_size = min_filter_size.max(min);
    }

    let mut filter_align = filter_align;
    // x86 (MMX): special case for unscaled vertical filtering.
    if min_filter_size == 1 && filter_align == 2 {
        filter_align = 1;
    }
    let fa = filter_align as usize;
    let filter_size = (min_filter_size + (fa - 1)) & !(fa - 1);
    if filter_size as i64 >= MAX_FILTER_SIZE {
        bail!("scaling ratio {src_w} -> {dst_w} needs a filter of {filter_size} taps (more than swscale allows)");
    }
    let mut filter = vec![0i64; dst_w_u * filter_size];
    for i in 0..dst_w_u {
        for j in 0..filter_size {
            filter[i * filter_size + j] = if j >= filter2_size { 0 } else { filter2[i * filter2_size + j] };
        }
    }

    // Fix borders.
    for i in 0..dst_w_u {
        let row = &mut filter[i * filter_size..(i + 1) * filter_size];
        if pos[i] < 0 {
            for j in 1..filter_size {
                let left = (j as i32 + pos[i]).max(0) as usize;
                row[left] += row[j];
                row[j] = 0;
            }
            pos[i] = 0;
        }
        if pos[i] + filter_size as i32 > src_w {
            let shift = pos[i] + (filter_size as i32 - src_w).min(0);
            let mut acc: i64 = 0;
            for j in (0..filter_size).rev() {
                if pos[i] + j as i32 >= src_w {
                    acc += row[j];
                    row[j] = 0;
                }
            }
            for j in (0..filter_size).rev() {
                if (j as i32) < shift {
                    row[j] = 0;
                } else {
                    row[j] = row[(j as i32 - shift) as usize];
                }
            }
            pos[i] -= shift;
            row[(src_w - 1 - pos[i]) as usize] += acc;
        }
        debug_assert!(pos[i] >= 0 && pos[i] < src_w);
    }

    let src_aligned = ((src_w as usize) + fa - 1) & !(fa - 1);
    let out_size = filter_size.min(src_aligned);
    let mut coef = vec![0i16; dst_w_u * out_size];
    for i in 0..dst_w_u {
        let mut error: i64 = 0;
        let mut sum: i64 = filter[i * filter_size..(i + 1) * filter_size].iter().sum();
        sum = (sum + one / 2) / one;
        if sum == 0 {
            sum = 1;
        }
        for j in 0..out_size {
            let v = filter[i * filter_size + j] + error;
            let int_v = rounded_div(v, sum);
            coef[i * out_size + j] = int_v as i16;
            error = v - int_v * sum;
        }
    }
    Ok(FilterBank { size: out_size, pos, coef })
}

/// `ff_yuv2rgb_coeffs[]` rows Captare can ask for: {v2r, u2b, u2g, v2g} in 16.16.
pub(super) const COEFFS_BT601: [i64; 4] = [104597, 132201, 25675, 53279];
pub(super) const COEFFS_BT709: [i64; 4] = [117489, 138438, 13975, 34925];
pub(super) const COEFFS_FCC: [i64; 4] = [104448, 132798, 24759, 53109];
pub(super) const COEFFS_SMPTE240M: [i64; 4] = [117579, 136230, 16907, 35559];
pub(super) const COEFFS_BT2020: [i64; 4] = [110013, 140363, 12277, 42626];

pub(super) const RY: usize = 0;
pub(super) const GY: usize = 1;
pub(super) const BY: usize = 2;
pub(super) const RU: usize = 3;
pub(super) const GU: usize = 4;
pub(super) const BU: usize = 5;
pub(super) const RV: usize = 6;
pub(super) const GV: usize = 7;
pub(super) const BV: usize = 8;

/// `RGB2YUV_SHIFT`.
pub(super) const RGB2YUV_SHIFT: i64 = 15;

/// `fill_rgb2yuv_table()` (limited range output, as swscale always computes it).
pub(super) fn rgb2yuv_table(table: &[i64; 4]) -> [i32; 9] {
    let one: i64 = 65536;
    let vr = table[0];
    let ub = table[1];
    let ug = -table[2];
    let vg = -table[3];
    let cy = one * 255 / 219;
    let w = rounded_div(one * one * ug, ub);
    let v = rounded_div(one * one * vg, vr);
    let z = one * one - w - v;
    let ccy = rounded_div(cy * z, one);
    let ccu = rounded_div(ub * z, one);
    let ccv = rounded_div(vr * z, one);
    let s = 1i64 << RGB2YUV_SHIFT;
    let mut t = [0i32; 9];
    t[RY] = (-rounded_div(s * v, ccy)) as i32;
    t[GY] = rounded_div(s * one * one, ccy) as i32;
    t[BY] = (-rounded_div(s * w, ccy)) as i32;
    t[RU] = rounded_div(s * v, ccu) as i32;
    t[GU] = (-rounded_div(s * one * one, ccu)) as i32;
    t[BU] = rounded_div(s * (z + w), ccu) as i32;
    t[RV] = rounded_div(s * (v + z), ccv) as i32;
    t[GV] = (-rounded_div(s * one * one, ccv)) as i32;
    t[BV] = rounded_div(s * w, ccv) as i32;
    if *table == COEFFS_BT601 {
        let sf = s as f64;
        t[BY] = (0.114 * 219.0 / 255.0 * sf + 0.5) as i32;
        t[BV] = -((0.081 * 224.0 / 255.0 * sf + 0.5) as i32);
        t[BU] = (0.500 * 224.0 / 255.0 * sf + 0.5) as i32;
        t[GY] = (0.587 * 219.0 / 255.0 * sf + 0.5) as i32;
        t[GV] = -((0.419 * 224.0 / 255.0 * sf + 0.5) as i32);
        t[GU] = -((0.331 * 224.0 / 255.0 * sf + 0.5) as i32);
        t[RY] = (0.299 * 219.0 / 255.0 * sf + 0.5) as i32;
        t[RV] = (0.500 * 224.0 / 255.0 * sf + 0.5) as i32;
        t[RU] = -((0.169 * 224.0 / 255.0 * sf + 0.5) as i32);
    }
    t
}

/// `YUVRGB_TABLE_HEADROOM`.
pub(super) const TABLE_HEADROOM: i32 = 512;
const TABLE_PLANE_SIZE: usize = 2048;

/// The YUV -> RGB constants of `ff_yuv2rgb_c_init_tables()` (no brightness, contrast or
/// saturation change).
#[derive(Debug, Clone)]
pub(super) struct Yuv2Rgb {
    // Full-chroma writer (yuv2rgb_write_full).
    pub y_coeff: i32,
    pub y_offset: i32,
    pub v2r: i32,
    pub v2g: i32,
    pub u2g: i32,
    pub u2b: i32,
    // The MMX writers' 16-bit lanes.
    pub mmx_y_coeff: i16,
    pub mmx_vr: i16,
    pub mmx_ub: i16,
    pub mmx_vg: i16,
    pub mmx_ug: i16,
    pub mmx_y_offset: i16,
    // The C table writer: one luma table for R, G and B and per-chroma offsets into it.
    pub ytab: Vec<u8>,
    pub rv: Vec<i32>,
    pub gu: Vec<i32>,
    pub gv: Vec<i32>,
    pub bu: Vec<i32>,
}

fn round_to_int16(f: i64) -> u16 {
    let r = ((f + (1 << 15)) >> 16) as i32;
    if r < -0x7FFF {
        0x8000
    } else if r > 0x7FFF {
        0x7FFF
    } else {
        r as u16
    }
}

fn clip_u8(v: i32) -> i32 {
    v.clamp(0, 255)
}

impl Yuv2Rgb {
    pub fn new(inv_table: &[i64; 4], full_range: bool) -> Yuv2Rgb {
        let mut crv = inv_table[0];
        let mut cbu = inv_table[1];
        let mut cgu = -inv_table[2];
        let mut cgv = -inv_table[3];
        let mut cy: i64 = 1 << 16;
        let mut oy: i64 = 0;
        if !full_range {
            cy = (cy * 255) / 219;
            oy = 16 << 16;
        } else {
            crv = (crv * 224) / 255;
            cbu = (cbu * 224) / 255;
            cgu = (cgu * 224) / 255;
            cgv = (cgv * 224) / 255;
        }
        // contrast = saturation = 1 << 16, brightness = 0: no change.
        let yoffs: i64 = (if full_range { 384 } else { 326 }) + 512;
        let r16 = |v: i64| round_to_int16(v) as i16;
        let out = Yuv2Rgb {
            y_coeff: r16(cy * (1 << 13)) as i32,
            y_offset: r16(oy * (1 << 9)) as i32,
            v2r: r16(crv * (1 << 13)) as i32,
            v2g: r16(cgv * (1 << 13)) as i32,
            u2g: r16(cgu * (1 << 13)) as i32,
            u2b: r16(cbu * (1 << 13)) as i32,
            mmx_y_coeff: r16(cy * (1 << 13)),
            mmx_vr: r16(crv * (1 << 13)),
            mmx_ub: r16(cbu * (1 << 13)),
            mmx_vg: r16(cgv * (1 << 13)),
            mmx_ug: r16(cgu * (1 << 13)),
            mmx_y_offset: r16(oy * (1 << 3)),
            ytab: Vec::new(),
            rv: Vec::new(),
            gu: Vec::new(),
            gv: Vec::new(),
            bu: Vec::new(),
        };
        // Scale the chroma coefficients by cy.
        let crv = ((crv * (1 << 16)) + 0x8000) / cy.max(1);
        let cbu = ((cbu * (1 << 16)) + 0x8000) / cy.max(1);
        let cgu = ((cgu * (1 << 16)) + 0x8000) / cy.max(1);
        let cgv = ((cgv * (1 << 16)) + 0x8000) / cy.max(1);
        let mut ytab = vec![0u8; TABLE_PLANE_SIZE];
        let mut yb: i64 = -(384 << 16) - 512 * cy - oy;
        for v in ytab.iter_mut() {
            *v = clip_u8(((yb + 0x8000) >> 16) as i32) as u8;
            yb += cy;
        }
        let n = (256 + 2 * TABLE_HEADROOM) as usize;
        let table = |inc: i64, base: i64| -> Vec<i32> {
            (0..n)
                .map(|i| {
                    let cb = clip_u8(i as i32 - TABLE_HEADROOM) as i64 * inc;
                    (base - (inc >> 9) + (cb >> 16)) as i32
                })
                .collect()
        };
        Yuv2Rgb { ytab, rv: table(crv, yoffs), gu: table(cgu, yoffs), gv: table(cgv, 0), bu: table(cbu, yoffs), ..out }
    }

    /// The C table writer's value for luma `y` at table offset `off`.
    #[inline(always)]
    pub fn lut(&self, off: i32, y: i32) -> u8 {
        self.ytab[(off + y).clamp(0, TABLE_PLANE_SIZE as i32 - 1) as usize]
    }
}
