//! What the MPEG-4 decoder does to samples besides what [`crate::mpeg12`] has: motion
//! compensation that rounds down, by quarters of a sample and by the movement of the whole
//! picture, and Xvid's own inverse DCT. Rust port of FFmpeg (LGPL-2.1-or-later), see NOTICE:
//! `hpeldsp.c`, `qpeldsp.c`, `mpeg4videodsp.c` and `xvididct.c`.

use crate::mpeg12::pixels::{Block, motion};

/// How a predicted block is stored.
#[derive(Clone, Copy, PartialEq)]
pub enum Put {
    Round,
    /// Means are rounded down, in pictures that say so.
    Down,
    /// Averaged with what is there, which is rounded.
    Mean,
}

/// Moves a block by half samples (1 across, 2 down).
pub fn halves<const W: usize>(dst: &mut [u8], ds: usize, src: &[u8], ss: usize, h: usize, half: usize, put: Put) {
    if put != Put::Down || half == 0 {
        return motion::<W>(dst, ds, src, ss, h, half, put == Put::Mean);
    }
    let row = |y: usize, x: usize| -> &[u8; W] { src[y * ss + x..][..W].try_into().unwrap() };
    for y in 0..h {
        let d = &mut dst[y * ds..][..W];
        let a = row(y, 0);
        if half == 3 {
            let (b, c, e) = (row(y, 1), row(y + 1, 0), row(y + 1, 1));
            for x in 0..W {
                d[x] = ((a[x] as u16 + b[x] as u16 + c[x] as u16 + e[x] as u16 + 1) >> 2) as u8;
            }
        } else {
            let b = if half == 1 { row(y, 1) } else { row(y + 1, 0) };
            for x in 0..W {
                d[x] = ((a[x] as u16 + b[x] as u16) >> 1) as u8;
            }
        }
    }
}

/// A block of at most 17 rows of 16.
type Temp = [u8; 17 * 16];

/// The eight-tap filter over `W + 1` samples, mirrored at both ends.
#[inline(always)]
fn tap<const W: usize>(s: impl Fn(usize) -> u8, i: usize, round: i32) -> u8 {
    let left = |k: usize| if i >= k { i - k } else { k - i - 1 };
    let right = |k: usize| if i + k <= W { i + k } else { 2 * W + 1 - i - k };
    let v = |at: usize| s(at) as i32;
    let sum = (v(i) + v(i + 1)) * 20 - (v(left(1)) + v(right(2))) * 6 + (v(left(2)) + v(right(3))) * 3 - (v(left(3)) + v(right(4)));
    ((sum + round) >> 5).clamp(0, 255) as u8
}

fn across<const W: usize>(out: &mut Temp, src: &[u8], ss: usize, rows: usize, round: i32) {
    for y in 0..rows {
        let s: &[u8] = &src[y * ss..][..W + 1];
        for x in 0..W {
            out[y * W + x] = tap::<W>(|i| s[i], x, round);
        }
    }
}

fn down<const W: usize>(out: &mut Temp, src: &[u8], ss: usize, round: i32) {
    for y in 0..W {
        for x in 0..W {
            out[y * W + x] = tap::<W>(|i| src[i * ss + x], y, round);
        }
    }
}

/// Moves a block of `W` by `W` by quarters of a sample (`at`: across, and four times those
/// down). `old`: as FFmpeg's own encoder once took the standard to mean.
pub fn quarters<const W: usize>(dst: &mut [u8], ds: usize, src: &[u8], ss: usize, at: usize, put: Put, old: bool) {
    let (x, y) = (at & 3, at >> 2);
    let up = (put != Put::Down) as i32;
    let round = 15 + up;
    let mean = |a: u8, b: u8| ((a as i32 + b as i32 + up) >> 1) as u8;
    let mut out: Temp = [0; 17 * 16];
    if x == 0 && y == 0 {
        for (o, s) in out.as_chunks_mut::<W>().0.iter_mut().zip(src.chunks(ss)).take(W) {
            o.copy_from_slice(&s[..W]);
        }
    } else if y == 0 {
        across::<W>(&mut out, src, ss, W, round);
        if x != 2 {
            (0..W * W).for_each(|i| out[i] = mean(src[i / W * ss + i % W + (x == 3) as usize], out[i]));
        }
    } else if x == 0 {
        down::<W>(&mut out, src, ss, round);
        if y != 2 {
            (0..W * W).for_each(|i| out[i] = mean(src[(i / W + (y == 3) as usize) * ss + i % W], out[i]));
        }
    } else {
        let mut h: Temp = [0; 17 * 16];
        across::<W>(&mut h, src, ss, W + 1, round);
        let right = (x == 3) as usize;
        let below = (y == 3) as usize;
        if old && x != 2 {
            let mut v: Temp = [0; 17 * 16];
            down::<W>(&mut v, &src[right..], ss, round);
            down::<W>(&mut out, &h, W, round);
            for i in 0..W * W {
                out[i] = if y == 2 {
                    mean(v[i], out[i])
                } else {
                    ((src[(i / W + below) * ss + i % W + right] as i32 + h[i + below * W] as i32 + v[i] as i32 + out[i] as i32 + 1 + up) >> 2) as u8
                };
            }
        } else {
            if x != 2 {
                (0..(W + 1) * W).for_each(|i| h[i] = mean(h[i], src[i / W * ss + i % W + right]));
            }
            down::<W>(&mut out, &h, W, round);
            if y != 2 {
                (0..W * W).for_each(|i| out[i] = mean(h[i + below * W], out[i]));
            }
        }
    }
    for (d, o) in dst.chunks_mut(ds).zip(out.as_chunks::<W>().0).take(W) {
        for (d, &o) in d.iter_mut().zip(o) {
            *d = if put == Put::Mean { ((*d as u16 + o as u16 + 1) >> 1) as u8 } else { o };
        }
    }
}

/// `gmc1_c`: moves a block 8 wide by sixteenths of a sample.
#[allow(clippy::too_many_arguments)]
pub fn sixteenths(dst: &mut [u8], ds: usize, src: &[u8], ss: usize, h: usize, x: i32, y: i32, round: i32) {
    let (a, b, c, d) = ((16 - x) * (16 - y), x * (16 - y), (16 - x) * y, x * y);
    for r in 0..h {
        let (s, t) = (&src[r * ss..][..9], &src[(r + 1) * ss..][..9]);
        for (i, o) in dst[r * ds..][..8].iter_mut().enumerate() {
            *o = ((a * s[i] as i32 + b * s[i + 1] as i32 + c * t[i] as i32 + d * t[i + 1] as i32 + round) >> 8) as u8;
        }
    }
}

/// A movement of the whole picture: where a block's first sample comes from, and how that
/// changes from one sample and one row to the next, for both directions.
#[derive(Clone, Copy)]
pub struct Warp {
    pub from: [i32; 2],
    pub by: [[i32; 2]; 2],
    /// How many bits of the place are a fraction.
    pub shift: u32,
    pub round: i32,
}

/// `ff_gmc_c`: a block 8 wide. `src` is the plane, of which `w` by `h` samples count.
#[allow(clippy::too_many_arguments)]
pub fn warp(dst: &mut [u8], ds: usize, src: &[u8], ss: usize, rows: usize, g: &Warp, w: i32, h: i32) {
    let s = 1 << g.shift;
    let (w, h) = (w - 1, h - 1);
    let mut o = g.from;
    for r in 0..rows {
        let mut v = o;
        for d in &mut dst[r * ds..][..8] {
            let (x, y) = (v[0] >> 16, v[1] >> 16);
            let (fx, fy) = (x & (s - 1), y & (s - 1));
            let (x, y) = (x >> g.shift, y >> g.shift);
            let p = |dx: i32, dy: i32| src[(y.clamp(0, h) + dy) as usize * ss + (x.clamp(0, w) + dx) as usize] as i32;
            let (ax, ay) = ((0..w).contains(&x), (0..h).contains(&y));
            let v2 = match (ax, ay) {
                (true, true) => ((p(0, 0) * (s - fx) + p(1, 0) * fx) * (s - fy) + (p(0, 1) * (s - fx) + p(1, 1) * fx) * fy + g.round) >> (g.shift * 2),
                (true, false) => ((p(0, 0) * (s - fx) + p(1, 0) * fx) * s + g.round) >> (g.shift * 2),
                (false, true) => ((p(0, 0) * (s - fy) + p(0, 1) * fy) * s + g.round) >> (g.shift * 2),
                (false, false) => p(0, 0),
            };
            *d = v2 as u8;
            v = [v[0].wrapping_add(g.by[0][0]), v[1].wrapping_add(g.by[1][0])];
        }
        o = [o[0].wrapping_add(g.by[0][1]), o[1].wrapping_add(g.by[1][1])];
    }
}

/// `idct_row`; false when the row only gives zeros.
fn xvid_row(r: &mut [i16], c: [i32; 7], round: i32) -> bool {
    let m = |k: usize, i: usize| c[k - 1].wrapping_mul(r[i] as i32);
    let add = |a: &[i32]| a.iter().fold(0i32, |s, v| s.wrapping_add(*v));
    let n = i32::wrapping_neg;
    if r[1..].iter().all(|v| *v == 0) {
        let v = add(&[m(4, 0), round]) >> 11;
        if v != 0 {
            r.fill(v as i16);
        }
        // (What rounds to nothing stays as it was.)
        return v != 0;
    }
    let k = add(&[m(4, 0), round]);
    let a = [
        add(&[k, m(2, 2), m(4, 4), m(6, 6)]),
        add(&[k, m(6, 2), n(m(4, 4)), n(m(2, 6))]),
        add(&[k, n(m(6, 2)), n(m(4, 4)), m(2, 6)]),
        add(&[k, n(m(2, 2)), m(4, 4), n(m(6, 6))]),
    ];
    let b = [
        add(&[m(1, 1), m(3, 3), m(5, 5), m(7, 7)]),
        add(&[m(3, 1), n(m(7, 3)), n(m(1, 5)), n(m(5, 7))]),
        add(&[m(5, 1), n(m(1, 3)), m(7, 5), m(3, 7)]),
        add(&[m(7, 1), n(m(5, 3)), m(3, 5), n(m(1, 7))]),
    ];
    for i in 0..4 {
        r[i] = (a[i].wrapping_add(b[i]) >> 11) as i16;
        r[7 - i] = (a[i].wrapping_sub(b[i]) >> 11) as i16;
    }
    true
}

/// `idct_col_8`, `idct_col_4` and `idct_col_3`: the shorter ones leave out what is 0, which
/// changes how some of the rest is rounded.
fn xvid_column(b: &mut Block, x: usize, rows: usize) {
    let mult = |c: i32, v: i32| c.wrapping_mul(v) >> 16;
    let (t1, t2, t3) = (0x32EC, 0x6A0A, 0xAB0E);
    let half = |v: i32| 2 * mult(0x5A82, v);
    let c: [i32; 8] = std::array::from_fn(|y| b[y * 8 + x] as i32);
    let (o0, o4, o5, o6) = if rows == 3 {
        let (m7, m4) = (c[1], mult(t1, c[1]));
        (m7, m4, half(m7 - m4), half(m7 + m4))
    } else {
        let (m0, m1, m2, m3) = if rows == 8 {
            (mult(t1, c[7]) + c[1], mult(t1, c[1]) - c[7], mult(t3, c[5]) + c[3], mult(t3, c[3]) - c[5])
        } else {
            (c[1], mult(t1, c[1]), c[3], mult(t3, c[3]))
        };
        let (d, e) = (m0 - m2, m1 + m3);
        (m0 + m2, m1 - m3, half(d - e), half(d + e))
    };
    let (e0, e1, e2, e3) = if rows == 8 { (c[0] + c[4], c[0] - c[4], mult(t2, c[2]) - c[6], mult(t2, c[6]) + c[2]) } else { (c[0], c[0], mult(t2, c[2]), c[2]) };
    let pairs = [(0, e0 + e3, o0), (3, e0 - e3, o4), (1, e1 + e2, o6), (2, e1 - e2, o5)];
    for (y, e, o) in pairs {
        b[y * 8 + x] = ((e + o) >> 6) as i16;
        b[(7 - y) * 8 + x] = ((e - o) >> 6) as i16;
    }
}

/// Xvid's inverse DCT, put into `dst` or added to what is there.
pub fn xvid_idct<const ADD: bool>(dst: &mut [u8], stride: usize, b: &mut Block) {
    const T04: [i32; 7] = [22725, 21407, 19266, 16384, 12873, 8867, 4520];
    const T17: [i32; 7] = [31521, 29692, 26722, 22725, 17855, 12299, 6270];
    const T26: [i32; 7] = [29692, 27969, 25172, 21407, 16819, 11585, 5906];
    const T35: [i32; 7] = [26722, 25172, 22654, 19266, 15137, 10426, 5315];
    const ROWS: [([i32; 7], i32); 8] = [(T04, 65536), (T17, 3597), (T26, 2260), (T35, 1203), (T04, 0), (T35, 120), (T26, 512), (T17, 512)];
    let mut rows = 3;
    for (y, (r, (c, round))) in b.as_chunks_mut::<8>().0.iter_mut().zip(ROWS).enumerate() {
        if xvid_row(r, c, round) && y >= 3 {
            rows = rows.max(if y == 3 { 4 } else { 8 });
        }
    }
    for x in 0..8 {
        xvid_column(b, x, rows);
    }
    for (d, v) in dst.chunks_mut(stride).zip(b.as_chunks::<8>().0) {
        for (d, &v) in d.iter_mut().zip(v) {
            *d = (if ADD { *d as i32 + v as i32 } else { v as i32 }).clamp(0, 255) as u8;
        }
    }
}
