//! Hides damaged parts of a picture: by what the picture before has there, or by flat colours
//! worked out from the neighbours, and smooths the edges. Rust port of FFmpeg
//! (LGPL-2.1-or-later), see NOTICE: `error_resilience.c`, as the MPEG-1 and 2 decoder uses it.
//! That one keeps no motion vectors for it, so vectors it would guess are all 0.

use super::{B, Decoder, I, Layout, Planes, pixels};

const START: u8 = 1;
/// Errors and ends of coefficients, DC and vectors. MPEG-1 and 2 always have all or none.
const ERRORS: u8 = 14;
const ENDS: u8 = 112;

#[derive(Default)]
pub struct State {
    /// Of each macroblock.
    status: Vec<u8>,
    /// Macroblocks no slice gave, three times; `i32::MAX` when something is damaged.
    missing: i32,
    /// Whether a whole frame has begun that was not looked at yet.
    live: bool,
    /// Macroblocks like those of the picture before, of which FFmpeg takes no notice.
    pub skipped: Vec<bool>,
}

impl State {
    pub fn new(n: usize) -> State {
        State { status: vec![0; n], skipped: vec![false; n], ..State::default() }
    }

    pub fn begin(&mut self, whole: bool) {
        self.status.fill(ERRORS | START | ENDS);
        self.missing = 3 * self.status.len() as i32;
        self.live = whole;
    }

    /// A slice from macroblock `start` to `end`, the last good one, or the first bad one.
    pub fn add_slice(&mut self, start: usize, end: isize, bad: bool) {
        let n = self.status.len();
        let start = start.min(n - 1);
        let end = end.clamp(0, n as isize) as usize;
        if start > end {
            return;
        }
        self.missing = self.missing.wrapping_sub(3 * (end - start + 1) as i32);
        if bad {
            self.missing = i32::MAX;
        }
        self.status[start..end].fill(0);
        if end == n {
            self.missing = i32::MAX;
        } else {
            self.status[end] = if bad { ERRORS } else { ENDS };
        }
        self.status[start] |= START;
        if start > 0 && self.live && self.status[start - 1] & !START != ENDS {
            self.missing = i32::MAX;
        }
    }
}

impl Decoder {
    pub(super) fn conceal_errors(&mut self, cur: usize, l: &Layout) {
        let (w, h, n) = (l.mbw, l.mbh, l.mbw * l.mbh);
        let s = &mut self.conceal;
        if !s.live || s.missing == 0 {
            return;
        }
        if self.h.mpeg2 && l.height.div_ceil(16) & 1 == 1 && s.missing == 3 * w as i32 && s.status[n - w..].iter().all(|&s| s == ERRORS | START | ENDS) {
            return;
        }
        s.live = false;
        let status = &mut s.status;
        for error in [2, 4, 8] {
            let mut ended = false;
            for s in status.iter_mut().rev() {
                let was = *s;
                ended |= was & (error | error << 3) != 0;
                if !ended {
                    *s |= error;
                }
                if was & START != 0 {
                    ended = false;
                }
            }
        }
        // What comes shortly before an error is not trusted either.
        let mut distance = 9999999;
        for error in [2, 4, 8] {
            for (s, skipped) in status.iter_mut().zip(&s.skipped).rev() {
                let was = *s;
                distance += !skipped as i32;
                if was & error != 0 {
                    distance = 0;
                }
                if distance < 50 {
                    *s |= error;
                }
                if was & START != 0 {
                    distance = 9999999;
                }
            }
        }
        let mut error = 0;
        for s in status.iter_mut() {
            if *s & START != 0 {
                error = *s & ERRORS;
            } else {
                error |= *s & ERRORS;
                *s |= error;
            }
            if *s & ERRORS != 0 {
                *s |= ERRORS;
            }
        }

        let bad: Vec<bool> = status.iter().map(|s| s & ERRORS != 0).collect();
        let kind = self.pics[cur].kind;
        let mut p = std::mem::take(&mut self.pics[cur].planes);
        // Intra pictures have themselves as the next.
        let before = self.last.filter(|&i| i != cur).map(|i| &self.pics[i]);
        let after = self.next.filter(|&i| i != cur).map(|i| &self.pics[i]);
        let guess_intra = before.is_none_or(|before| intra_likely(&p, &before.planes, &self.intra, &bad, kind, l));
        for i in 0..n {
            if bad[i] {
                self.intra[i] = guess_intra;
            }
        }
        let rows = l.height.div_ceil(16).min(h);
        for i in (0..n).filter(|&i| bad[i] && !self.intra[i]) {
            let (x, y) = (i % w, i / w);
            if kind != B && y >= rows {
                continue;
            }
            let from = [before, after.filter(|_| kind == B)];
            for (c, p) in p.iter_mut().enumerate() {
                let (bw, bh) = if c == 0 { (16, 16) } else { (16 >> l.hs, 16 >> l.vs) };
                let at = y * bh * l.stride[c] + x * bw;
                let mut avg = false;
                for q in from.iter().flatten() {
                    let (d, s) = (&mut p[at..], &q.planes[c][at..]);
                    if bw == 16 { pixels::motion::<16>(d, l.stride[c], s, l.stride[c], bh, 0, avg) } else { pixels::motion::<8>(d, l.stride[c], s, l.stride[c], bh, 0, avg) }
                    avg = true;
                }
            }
            self.made[i] = true;
        }
        if before.is_some_and(|b| b.unsure) {
            self.pics[cur].unsure = true;
        }

        let intra = &self.intra;
        for c in 0..3 {
            // Luma has four blocks a macroblock; chroma is taken to be 4:2:0.
            let k = (c == 0) as usize;
            let (bw, bh) = (w << k, h << k);
            let of = |x: usize, y: usize| (x >> k) + (y >> k) * w;
            let stride = l.stride[c];
            let mut dc = vec![0i16; bw * bh];
            for (i, dc) in dc.iter_mut().enumerate() {
                let at = i / bw * 8 * stride + i % bw * 8;
                let sum: i32 = p[c][at..].chunks(stride).take(8).map(|r| r[..8].iter().map(|&v| v as i32).sum::<i32>()).sum();
                *dc = ((sum + 4) >> 3) as i16;
            }
            guess_dc(&mut dc, bw, bh, |x, y| intra[of(x, y)] && bad[of(x, y)]);
            if c == 0 {
                smooth_dc(&mut dc, bw, bh);
            }
            for (i, &dc) in dc.iter().enumerate() {
                let (x, y) = (i % bw, i / bw);
                if intra[of(x, y)] && bad[of(x, y)] {
                    let v = (dc as i32).clamp(0, 2040) / 8;
                    p[c][y * 8 * stride + x * 8..].chunks_mut(stride).take(8).for_each(|r| r[..8].fill(v as u8));
                    self.made[of(x, y)] = true;
                }
            }
        }
        for c in 0..3 {
            let k = (c == 0) as usize;
            let (bw, bh) = (w << k, h << k);
            let of = |x: usize, y: usize| (x >> k) + (y >> k) * w;
            let stride = l.stride[c];
            for (dx, dy) in [(1, 0), (0, 1)] {
                let (across, along) = if dx == 1 { (1, stride) } else { (stride, 1) };
                for y in 0..bh - dy {
                    for x in 0..bw - dx {
                        let (a, b) = (of(x, y), of(x + dx, y + dy));
                        if (bad[a] || bad[b]) && (intra[a] || intra[b]) {
                            smooth_edge(&mut p[c][y * 8 * stride + x * 8..], across, along, bad[a], bad[b]);
                        }
                    }
                }
            }
        }
        if l.vs == 0 && bad.contains(&true) {
            self.pics[cur].unsure = true;
        }
        self.pics[cur].planes = p;
        if kind != B {
            self.conceal.skipped.iter_mut().zip(&bad).for_each(|(s, bad)| *s &= !bad);
        }
    }
}

/// Whether the parts that are lost more likely were intra ones.
pub fn intra_likely(p: &Planes, before: &Planes, intra: &[bool], bad: &[bool], kind: u8, l: &Layout) -> bool {
    let good = bad.iter().filter(|b| !**b).count();
    if good < 5 {
        return false;
    }
    let every = (good / 50).max(1);
    let stride = l.stride[0];
    let rows = |p: &[u8], at: usize, q: &[u8], bt: usize| -> i32 { (0..16).map(|y| p[at + y * stride..][..16].iter().zip(&q[bt + y * stride..][..16]).map(|(&a, &b)| (a as i32 - b as i32).abs()).sum::<i32>()).sum() };
    let mut likely = 0i32;
    let seen = (0..l.mbw * (l.mbh - 1)).filter(|&i| !bad[i]);
    for i in seen.skip(every - 1).step_by(every) {
        if kind == I {
            let at = i / l.mbw * 16 * stride + i % l.mbw * 16;
            likely = likely.wrapping_add(rows(&before[0], at, &p[0], at) - rows(&before[0], at, &before[0], at + 16 * stride));
        } else {
            likely += if intra[i] { 1 } else { -1 };
        }
    }
    likely > 0
}

/// Gives lost blocks the mean of the nearest good ones in the four directions, by distance.
pub fn guess_dc(dc: &mut [i16], w: usize, h: usize, lost: impl Fn(usize, usize) -> bool) {
    let mut near = vec![[(1024i16, 9999u32); 4]; w * h];
    let mut scan = |line: &mut dyn Iterator<Item = usize>, side: usize| {
        let (mut color, mut far) = (1024, None::<u32>);
        for i in line {
            far = far.map(|f| f + 1);
            if !lost(i % w, i / w) {
                (color, far) = (dc[i], Some(0));
            }
            near[i][side] = (color, far.unwrap_or(9999));
        }
    };
    for y in 0..h {
        scan(&mut (0..w).map(|x| y * w + x), 1);
        scan(&mut (0..w).rev().map(|x| y * w + x), 0);
    }
    for x in 0..w {
        scan(&mut (0..h).map(|y| y * w + x), 3);
        scan(&mut (0..h).rev().map(|y| y * w + x), 2);
    }
    for i in 0..w * h {
        if lost(i % w, i / w) {
            let (mut guess, mut sum) = (0i64, 0i64);
            for (color, far) in near[i] {
                let weight = 256 * 256 * 256 * 16 / far.max(1) as i64;
                guess += weight * color as i64;
                sum += weight;
            }
            dc[i] = ((guess + sum / 2) / sum) as i16;
        }
    }
}

pub fn smooth_dc(dc: &mut [i16], w: usize, h: usize) {
    let mut line = |start: usize, step: usize, n: usize| {
        let mut before = dc[start] as i32;
        for i in 1..n.max(1) - 1 {
            let at = start + i * step;
            let v = dc[at] as i32 * 8 - before - dc[at + step] as i32;
            before = dc[at] as i32;
            dc[at] = ((v.clamp(i32::MIN / 10923, i32::MAX / 10923 - 32768) * 10923 + 32768) >> 16) as i16;
        }
    };
    for y in 1..h.max(1) - 1 {
        line(y * w, 1, w);
    }
    for x in 1..w.max(1) - 1 {
        line(x, w, h);
    }
}

/// Smooths the edge between the block at the start of `p` and the next one `across`.
pub fn smooth_edge(p: &mut [u8], across: usize, along: usize, first_bad: bool, second_bad: bool) {
    for i in 0..8 {
        let at = |k: usize| i * along + k * across;
        let v = |k: usize| p[at(k)] as i32;
        let (a, b, c) = (v(7) - v(6), v(8) - v(7), v(9) - v(8));
        let mut d = (b.abs() - ((a.abs() + c.abs() + 1) >> 1)).max(0) * b.signum();
        if d == 0 {
            continue;
        }
        if !(first_bad && second_bad) {
            d = d * 16 / 9;
        }
        for (k, part) in [7, 5, 3, 1].into_iter().enumerate() {
            let by = (d * part) >> 4;
            if first_bad {
                let o = &mut p[at(7 - k)];
                *o = (*o as i32 + by).clamp(0, 255) as u8;
            }
            if second_bad {
                let o = &mut p[at(8 + k)];
                *o = (*o as i32 - by).clamp(0, 255) as u8;
            }
        }
    }
}
