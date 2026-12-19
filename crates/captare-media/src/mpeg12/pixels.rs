//! What the MPEG-1 and MPEG-2 decoder does to samples: the inverse DCT and half-sample motion
//! compensation. Rust port of FFmpeg (LGPL-2.1-or-later), see NOTICE: `simple_idct_template.c`
//! and `hpeldsp.c`.

pub type Block = [i16; 64];

const W1: i32 = 22725;
const W2: i32 = 21407;
const W3: i32 = 19266;
const W4: i32 = 16383;
const W5: i32 = 12873;
const W6: i32 = 8867;
const W7: i32 = 4520;

/// The eight sums of one pass, before rounding.
#[inline(always)]
fn butterfly(a0: i32, r: [i32; 8]) -> [i32; 8] {
    let m = i32::wrapping_mul;
    let s = |t: [i32; 4]| t[0].wrapping_add(t[1]).wrapping_add(t[2]).wrapping_add(t[3]);
    let a = [
        s([a0, m(W2, r[2]), m(W4, r[4]), m(W6, r[6])]),
        s([a0, m(W6, r[2]), m(-W4, r[4]), m(-W2, r[6])]),
        s([a0, m(-W6, r[2]), m(-W4, r[4]), m(W2, r[6])]),
        s([a0, m(-W2, r[2]), m(W4, r[4]), m(-W6, r[6])]),
    ];
    let b = [
        s([m(W1, r[1]), m(W3, r[3]), m(W5, r[5]), m(W7, r[7])]),
        s([m(W3, r[1]), m(-W7, r[3]), m(-W1, r[5]), m(-W5, r[7])]),
        s([m(W5, r[1]), m(-W1, r[3]), m(W7, r[5]), m(W3, r[7])]),
        s([m(W7, r[1]), m(-W5, r[3]), m(W3, r[5]), m(-W1, r[7])]),
    ];
    let (p, n) = (i32::wrapping_add, i32::wrapping_sub);
    [p(a[0], b[0]), p(a[1], b[1]), p(a[2], b[2]), p(a[3], b[3]), n(a[3], b[3]), n(a[2], b[2]), n(a[1], b[1]), n(a[0], b[0])]
}

/// The inverse DCT, put into `dst` or added to what is there.
pub fn idct<const ADD: bool>(dst: &mut [u8], stride: usize, b: &mut Block) {
    let store = |d: &mut u8, v: i32| *d = (if ADD { *d as i32 + v } else { v }).clamp(0, 255) as u8;
    if b[1..].iter().fold(0, |a, v| a | v) == 0 {
        let v = W4.wrapping_mul((b[0] << 3) as i32 + 32) >> 20;
        for row in dst.chunks_mut(stride).take(8) {
            row[..8].iter_mut().for_each(|d| store(d, v));
        }
        return;
    }
    for row in b.as_chunks_mut::<8>().0 {
        if row[1..].iter().fold(0, |a, v| a | v) == 0 {
            // Not what the full sum gives for large values.
            *row = [row[0] << 3; 8];
            continue;
        }
        let r = row.map(i32::from);
        *row = butterfly(W4.wrapping_mul(r[0]).wrapping_add(1 << 10), r).map(|v| (v >> 11) as i16);
    }
    let mut out = [[0i32; 8]; 8];
    for x in 0..8 {
        let c: [i32; 8] = std::array::from_fn(|y| b[y * 8 + x] as i32);
        let v = butterfly(W4.wrapping_mul(c[0] + 32), c);
        for y in 0..8 {
            out[y][x] = v[y] >> 20;
        }
    }
    for (row, v) in dst.chunks_mut(stride).zip(&out) {
        for (d, &v) in row[..8].iter_mut().zip(v) {
            store(d, v);
        }
    }
}

/// Moves a block `W` wide and `h` high by a vector whose half-sample part is `half` (1 across,
/// 2 down), put into `dst` or averaged with what is there.
pub fn motion<const W: usize>(dst: &mut [u8], ds: usize, src: &[u8], ss: usize, h: usize, half: usize, avg: bool) {
    if avg { motion_to::<W, true>(dst, ds, src, ss, h, half) } else { motion_to::<W, false>(dst, ds, src, ss, h, half) }
}

fn motion_to<const W: usize, const AVG: bool>(dst: &mut [u8], ds: usize, src: &[u8], ss: usize, h: usize, half: usize) {
    let mean = |a: u8, b: u8| ((a as u16 + b as u16 + 1) >> 1) as u8;
    let store = |d: &mut u8, v: u8| *d = if AVG { mean(*d, v) } else { v };
    let row = |y: usize, x: usize| -> &[u8; W] { src[y * ss + x..][..W].try_into().unwrap() };
    for y in 0..h {
        let d: &mut [u8; W] = (&mut dst[y * ds..][..W]).try_into().unwrap();
        let a = row(y, 0);
        match half {
            0 => (0..W).for_each(|x| store(&mut d[x], a[x])),
            3 => {
                let (b, c, e) = (row(y, 1), row(y + 1, 0), row(y + 1, 1));
                for x in 0..W {
                    store(&mut d[x], ((a[x] as u16 + b[x] as u16 + c[x] as u16 + e[x] as u16 + 2) >> 2) as u8);
                }
            }
            _ => {
                let b = if half == 1 { row(y, 1) } else { row(y + 1, 0) };
                (0..W).for_each(|x| store(&mut d[x], mean(a[x], b[x])));
            }
        }
    }
}
