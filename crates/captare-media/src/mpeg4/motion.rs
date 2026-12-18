//! Predicts macroblocks of MPEG-4 from other pictures. Rust port of FFmpeg (LGPL-2.1-or-later),
//! see NOTICE: `mpegvideo_motion.c`, the sprites of `mpeg4videodec.c`, and `videodsp_template.c`.

use super::pixels::{Put, Warp, halves, quarters, sixteenths, warp};
use super::head::{BUG_CHROMA_HALF, BUG_CHROMA_QUARTER, BUG_CHROMA_QUARTER_2, BUG_EDGE_SHARED, BUG_QUARTER, Head};
use super::mb::{How, Mb};
use super::{Layout, Planes};

/// Room for 18 rows of 17.
type Edge = [u8; 18 * 17];

/// A plane and how much of it counts: beyond that its last samples go on for ever.
#[derive(Clone, Copy)]
struct Plane<'a> {
    p: &'a [u8],
    stride: usize,
    w: i32,
    h: i32,
}

impl Plane<'_> {
    /// `w` by `h` samples from a place on, and how far their rows are apart.
    fn at<'b>(&'b self, x: i32, y: i32, w: usize, h: usize, edge: &'b mut Edge) -> (&'b [u8], usize) {
        if x >= 0 && y >= 0 && x + w as i32 <= self.w && y + h as i32 <= self.h {
            return (&self.p[y as usize * self.stride + x as usize..], self.stride);
        }
        for r in 0..h {
            let row = (y + r as i32).clamp(0, (self.h - 1).max(0)) as usize * self.stride;
            for c in 0..w {
                edge[r * w + c] = self.p[row + (x + c as i32).clamp(0, (self.w - 1).max(0)) as usize];
            }
        }
        (&edge[..], w)
    }
}

pub(super) struct Move<'a> {
    pub h: &'a Head,
    pub l: &'a Layout,
    pub m: &'a Mb,
    pub from: &'a Planes,
    pub put: Put,
}

/// The macroblock's place in each plane.
fn places(l: &Layout, m: &Mb) -> [usize; 3] {
    let c = m.y * 8 * l.stride[1] + m.x * 8;
    [m.y * 16 * l.stride[0] + m.x * 16, c, c]
}

impl Move<'_> {
    /// A plane up to the picture's edge, or (`whole`) all there is in memory: FFmpeg only goes
    /// by the edge when a block of luma reaches beyond it.
    fn plane(&self, c: usize, whole: bool) -> Plane<'_> {
        let (p, stride) = (&self.from[c][..], self.l.stride[c]);
        let k = (c > 0) as u32;
        let (w, h) = if whole { (stride as i32, (p.len() / stride) as i32) } else { (self.h.edge[0] >> k, self.h.edge[1] >> k) };
        Plane { p, stride, w, h }
    }

    pub fn run(&self, dst: &mut Planes, dir: usize) {
        let (m, h) = (self.m, self.h);
        let mv = &m.mv[dir];
        match m.how {
            How::Whole if m.global => {
                if h.real_points == 1 {
                    self.shifted(dst);
                } else {
                    self.warped(dst);
                }
            }
            How::Whole => self.block(dst, None, mv[0]),
            How::Fields => {
                for i in 0..2 {
                    self.block(dst, Some((i, m.field_select[dir][i])), mv[i]);
                }
            }
            How::Four => self.four(dst, mv),
        }
    }

    /// `mpeg_motion` and `qpel_motion`: one vector for a macroblock, or for one field of it
    /// (into which, from which).
    fn block(&self, dst: &mut Planes, field: Option<(usize, usize)>, [mx, my]: [i32; 2]) {
        let (h, l, m) = (self.h, self.l, self.m);
        let f = field.is_some() as u32;
        let (into, select) = field.unwrap_or_default();
        let (bits, mask) = if h.qpel { (2, 3) } else { (1, 1) };
        let rows = 16 >> f;
        let (mbx, mby) = (m.x as i32, m.y as i32);
        let x = mbx * 16 + (mx >> bits);
        let y = mby * rows + (my >> bits);
        let (cx, cy, chroma);
        if h.qpel {
            let (mut a, mut b);
            if f == 1 {
                (a, b) = (mx / 2, my >> 1);
            } else if h.bugs & BUG_CHROMA_QUARTER_2 != 0 {
                const R: [i32; 8] = [0, 0, 1, 1, 0, 0, 0, 1];
                (a, b) = ((mx >> 1) + R[mx as usize & 7], (my >> 1) + R[my as usize & 7]);
            } else if h.bugs & BUG_CHROMA_QUARTER != 0 {
                (a, b) = ((mx >> 1) | (mx & 1), (my >> 1) | (my & 1));
            } else {
                (a, b) = (mx / 2, my / 2);
            }
            (a, b) = ((a >> 1) | (a & 1), (b >> 1) | (b & 1));
            chroma = (a & 1) | (b & 1) << 1;
            (cx, cy) = (mbx * 8 + (a >> 1), mby * (rows / 2) + (b >> 1));
        } else if h.bugs & BUG_CHROMA_HALF != 0 && f == 1 {
            let (a, b) = ((mx >> 1) | (mx & 1), my >> 1);
            chroma = (a & 1) | (b & 1) << 1;
            (cx, cy) = (mbx * 8 + (a >> 1), mby * 4 + (b >> 1));
        } else {
            chroma = (mx & 1) | (my & 1) << 1 | (my & 2) | (mx & 2) >> 1;
            (cx, cy) = (x >> 1, y >> 1);
        }
        let beyond = |v: i32, edge: i32| v < 0 || v >= edge.max(0);
        let emulated = beyond(x, h.edge[0] - (mx & mask) - 15) || beyond(y, (h.edge[1] >> f) - (my & mask) - rows + 1);

        let at = places(l, m);
        let mut edge: Edge = [0; 18 * 17];
        {
            let p = self.plane(0, !emulated);
            let (s, ss) = p.at(x, y << f, 17, 17 + f as usize, &mut edge);
            let (s, ss) = (&s[select * ss..], ss << f);
            let (d, ds) = (&mut dst[0][at[0] + into * l.stride[0]..], l.stride[0] << f);
            let part = ((mx & mask) | (my & mask) << bits) as usize;
            let old = h.bugs & BUG_QUARTER != 0;
            match (h.qpel, f) {
                (true, 0) => quarters::<16>(d, ds, s, ss, part, self.put, old),
                (true, _) => {
                    quarters::<8>(d, ds, s, ss, part, self.put, old);
                    quarters::<8>(&mut d[8..], ds, &s[8..], ss, part, self.put, old);
                }
                _ => halves::<16>(d, ds, s, ss, rows as usize, part, self.put),
            }
        }
        for c in 1..3 {
            let p = self.plane(c, !emulated);
            let n = 9 + f as usize;
            let mut t: Edge = [0; 18 * 17];
            let (mut s, mut ss) = p.at(cx, cy << f, 9, n, &mut edge);
            if c == 1 && f == 1 && emulated && h.bugs & BUG_EDGE_SHARED != 0 {
                // The other plane's first row, put over this one's last.
                for (r, t) in t.as_chunks_mut::<9>().0.iter_mut().take(n).enumerate() {
                    t.copy_from_slice(&s[r * ss..][..9]);
                }
                let mut other: Edge = [0; 18 * 17];
                t[9 * 9..][..9].copy_from_slice(&self.plane(2, false).at(cx, cy << f, 9, 1, &mut other).0[..9]);
                (s, ss) = (&t, 9);
            }
            let (s, ss) = (&s[select * ss..], ss << f);
            halves::<8>(&mut dst[c][at[c] + into * l.stride[c]..], l.stride[c] << f, s, ss, rows as usize / 2, chroma as usize, self.put);
        }
    }

    /// `apply_8x8`: a vector for each block of luma.
    fn four(&self, dst: &mut Planes, mv: &[[i32; 2]; 4]) {
        let (h, l, m) = (self.h, self.l, self.m);
        let (w, height) = (l.width as i32, l.height as i32);
        let at = places(l, m);
        let mut edge: Edge = [0; 18 * 17];
        let mut sum = [0, 0];
        let (bits, mask) = if h.qpel { (2, 3) } else { (1, 1) };
        for (i, &[mx, my]) in mv.iter().enumerate() {
            let (bx, by) = (i & 1, i >> 1);
            let x = (m.x as i32 * 16 + (mx >> bits) + bx as i32 * 8).clamp(-16, w);
            let y = (m.y as i32 * 16 + (my >> bits) + by as i32 * 8).clamp(-16, height);
            let part = (if x == w { 0 } else { mx & mask }) | (if y == height { 0 } else { my & mask }) << bits;
            let beyond = |v: i32, edge: i32| v < 0 || v >= edge.max(0);
            let emulated = beyond(x, h.edge[0] - (mx & mask) - 7) || beyond(y, h.edge[1] - (my & mask) - 7);
            let p = self.plane(0, !emulated);
            let (s, ss) = p.at(x, y, 9, 9, &mut edge);
            let d = &mut dst[0][at[0] + by * 8 * l.stride[0] + bx * 8..];
            if h.qpel {
                quarters::<8>(d, l.stride[0], s, ss, part as usize, self.put, h.bugs & BUG_QUARTER != 0);
                sum = [sum[0] + mx / 2, sum[1] + my / 2];
            } else {
                halves::<8>(d, l.stride[0], s, ss, 8, part as usize, self.put);
                sum = [sum[0] + mx, sum[1] + my];
            }
        }
        // chroma_4mv_motion: the mean of the four, rounded in its own way.
        let round = |v: i32| [0, 0, 0, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0, 0, 1, 1][v as usize & 15] + (v >> 3);
        let (mx, my) = (round(sum[0]), round(sum[1]));
        let x = (m.x as i32 * 8 + (mx >> 1)).clamp(-8, w >> 1);
        let y = (m.y as i32 * 8 + (my >> 1)).clamp(-8, height >> 1);
        let part = (if x == w >> 1 { 0 } else { mx & 1 }) | (if y == height >> 1 { 0 } else { my & 1 }) << 1;
        let beyond = |v: i32, edge: i32| v < 0 || v >= edge.max(0);
        let emulated = beyond(x, (h.edge[0] >> 1) - (part & 1) - 7) || beyond(y, (h.edge[1] >> 1) - (part >> 1) - 7);
        for c in 1..3 {
            let p = self.plane(c, !emulated);
            let (s, ss) = p.at(x, y, 9, 9, &mut edge);
            halves::<8>(&mut dst[c][at[c]..], l.stride[c], s, ss, 8, part as usize, self.put);
        }
    }

    /// `gmc1_motion`: the whole picture moved, without being turned or scaled.
    fn shifted(&self, dst: &mut Planes) {
        let (h, l, m) = (self.h, self.l, self.m);
        let at = places(l, m);
        let a = h.accuracy;
        let mut edge: Edge = [0; 18 * 17];
        let round = 128 - (self.put == Put::Down) as i32;
        for c in 0..3 {
            let k = (c > 0) as u32;
            let size = 16usize >> k;
            let [mut mx, mut my] = h.offset[k as usize];
            let (w, height) = (l.width as i32 >> k, l.height as i32 >> k);
            let x = (m.x as i32 * size as i32 + (mx >> (a + 1))).clamp(-(size as i32), w);
            let y = (m.y as i32 * size as i32 + (my >> (a + 1))).clamp(-(size as i32), height);
            mx = if x == w { 0 } else { mx << (3 - a) };
            my = if y == height { 0 } else { my << (3 - a) };
            let beyond = |v: i32, edge: i32| v < 0 || v >= edge.max(0);
            let n = size as i32 + 1;
            let emulated = beyond(x, (h.edge[0] >> k) - n) || beyond(y, (h.edge[1] >> k) - n);
            let p = self.plane(c, !emulated);
            let (s, ss) = p.at(x, y, size + 1, size + 1, &mut edge);
            let (d, ds) = (&mut dst[c][at[c]..], l.stride[c]);
            if c > 0 || (mx | my) & 7 != 0 {
                for i in (0..size).step_by(8) {
                    sixteenths(&mut d[i..], ds, &s[i..], ss, size, mx & 15, my & 15, round);
                }
            } else {
                halves::<16>(d, ds, s, ss, 16, (mx >> 3 & 1 | my >> 2 & 2) as usize, self.put);
            }
        }
    }

    /// `gmc_motion`
    fn warped(&self, dst: &mut Planes) {
        let (h, l, m) = (self.h, self.l, self.m);
        let at = places(l, m);
        for c in 0..3 {
            let k = (c > 0) as usize;
            let size = 16 >> k;
            let from: [i32; 2] = std::array::from_fn(|i| {
                let along = |by: i32, mb: usize| by.wrapping_mul((mb * size) as i32);
                h.offset[k][i].wrapping_add(along(h.delta[i][0], m.x)).wrapping_add(along(h.delta[i][1], m.y))
            });
            let g = Warp { from, by: h.delta, shift: h.accuracy + 1, round: (1 << (2 * h.accuracy + 1)) - (self.put == Put::Down) as i32 };
            let (w, height) = ((h.edge[0] + k as i32) >> k, (h.edge[1] + k as i32) >> k);
            for i in (0..size).step_by(8) {
                let from = std::array::from_fn(|n| g.from[n].wrapping_add(h.delta[n][0].wrapping_mul(i as i32)));
                warp(&mut dst[c][at[c] + i..], l.stride[c], &self.from[c], l.stride[c], size, &Warp { from, ..g }, w, height);
            }
        }
    }
}
