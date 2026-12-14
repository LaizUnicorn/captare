//! Rust port of OpenJPEG 2.5.3 (BSD-2-Clause, Copyright (c) 2002-2014 Universite catholique de Louvain (UCL), Belgium; Copyright (c) 2002-2014 Professor Benoit Macq; and the other OpenJPEG authors), see NOTICE.
//! Inverse multiple-component transforms (mct.c) and the DC level shift of tcd.c.

use anyhow::{bail, Result};

use super::tcd::TileComp;

fn res_samples(tilec: &TileComp, resno: usize) -> Result<usize> {
    let r = tilec
        .resolutions
        .get(resno)
        .ok_or_else(|| anyhow::anyhow!("JPEG 2000: resolution out of range"))?;
    Ok(((r.x1 - r.x0) as u32 as usize) * ((r.y1 - r.y0) as u32 as usize))
}

/// `opj_tcd_mct_decode` for whole-tile decoding.
pub(super) fn mct_decode(
    comps: &mut [TileComp],
    mct: u32,
    qmfbid0: u32,
    resno_decoded: &[u32],
) -> Result<()> {
    if mct == 0 || comps.is_empty() {
        return Ok(());
    }
    let min0 = comps[0].minimum_num_resolutions as usize;
    if min0 == 0 {
        bail!("JPEG 2000: invalid resolution count");
    }
    let samples = res_samples(&comps[0], min0 - 1)?;
    if comps.len() < 3 {
        return Ok(());
    }
    if comps[1].minimum_num_resolutions as usize != min0
        || comps[2].minimum_num_resolutions as usize != min0
    {
        bail!("JPEG 2000: tiles don't all have the same dimension, skip the MCT step");
    }
    if resno_decoded[0] != resno_decoded[1]
        || resno_decoded[0] != resno_decoded[2]
        || res_samples(&comps[1], min0 - 1)? != samples
        || res_samples(&comps[2], min0 - 1)? != samples
    {
        bail!("JPEG 2000: tiles don't all have the same dimension, skip the MCT step");
    }
    if samples == 0 {
        return Ok(());
    }
    let (c0, rest) = comps.split_at_mut(1);
    let (c1, c2) = rest.split_at_mut(1);
    let d0 = &mut c0[0].data;
    let d1 = &mut c1[0].data;
    let d2 = &mut c2[0].data;
    if d0.len() < samples || d1.len() < samples || d2.len() < samples {
        bail!("JPEG 2000: component data missing for the MCT step");
    }
    if qmfbid0 == 1 {
        for i in 0..samples {
            let y = d0[i];
            let u = d1[i];
            let v = d2[i];
            let g = y.wrapping_sub(u.wrapping_add(v) >> 2);
            let r = v.wrapping_add(g);
            let b = u.wrapping_add(g);
            d0[i] = r;
            d1[i] = g;
            d2[i] = b;
        }
    } else {
        for i in 0..samples {
            let y = f32::from_bits(d0[i] as u32);
            let u = f32::from_bits(d1[i] as u32);
            let v = f32::from_bits(d2[i] as u32);
            let r = y + v * 1.402f32;
            let g = y - u * 0.34413f32 - v * 0.71414f32;
            let b = y + u * 1.772f32;
            d0[i] = r.to_bits() as i32;
            d1[i] = g.to_bits() as i32;
            d2[i] = b.to_bits() as i32;
        }
    }
    Ok(())
}

/// `opj_lrintf` as MSVC builds it on x86-64 (`cvtss2si`): round half to even, and the
/// "integer indefinite" value `i32::MIN` for NaN and out-of-range results.
pub(super) fn lrintf(f: f32) -> i32 {
    let r = f.round_ties_even();
    if r.is_nan() || !(-2147483648.0..2147483648.0).contains(&r) {
        i32::MIN
    } else {
        r as i32
    }
}

/// One component's part of `opj_tcd_dc_level_shift_decode` (whole tile).
pub(super) fn dc_level_shift(
    tilec: &mut TileComp,
    resno_decoded: u32,
    qmfbid: u32,
    dc_level_shift: i32,
    prec: u32,
    sgnd: bool,
) -> Result<()> {
    let min = tilec.minimum_num_resolutions as usize;
    if min == 0 || min > tilec.resolutions.len() {
        bail!("JPEG 2000: invalid resolution count");
    }
    let res = tilec
        .resolutions
        .get(resno_decoded as usize)
        .ok_or_else(|| anyhow::anyhow!("JPEG 2000: resolution out of range"))?;
    let width = (res.x1 - res.x0) as u32 as usize;
    let height = (res.y1 - res.y0) as u32 as usize;
    let full = &tilec.resolutions[min - 1];
    let full_w = (full.x1 - full.x0) as u32 as usize;
    let (lo, hi): (i32, i32) = if sgnd {
        (-(1i32 << (prec - 1)), (1i32 << (prec - 1)) - 1)
    } else {
        (0, ((1u32 << prec) - 1) as i32)
    };
    if width == 0 || height == 0 {
        return Ok(());
    }
    if width > full_w || (height - 1) * full_w + width > tilec.data.len() {
        bail!("JPEG 2000: resolution larger than the tile component");
    }
    let data = &mut tilec.data;
    if qmfbid == 1 {
        for j in 0..height {
            for v in &mut data[j * full_w..j * full_w + width] {
                *v = v.wrapping_add(dc_level_shift).clamp(lo, hi);
            }
        }
    } else {
        for j in 0..height {
            for v in &mut data[j * full_w..j * full_w + width] {
                let f = f32::from_bits(*v as u32);
                *v = if f > 2147483648.0f32 {
                    hi
                } else if f < -2147483648.0f32 {
                    lo
                } else {
                    let x = i64::from(lrintf(f)) + i64::from(dc_level_shift);
                    x.clamp(i64::from(lo), i64::from(hi)) as i32
                };
            }
        }
    }
    Ok(())
}
