//! Hides damaged parts of a picture: by moving what the picture before has there as the
//! neighbours move, or by flat colours worked out from them, and smooths the edges. Rust port of
//! FFmpeg (LGPL-2.1-or-later), see NOTICE: `error_resilience.c` and `mpeg_er.c`. The parts MPEG-1
//! and 2 need too are in [`crate::mpeg12::conceal`].

use super::mb::{How, Reader};
use super::{B, FOUR, INTRA, Pic};
use crate::mpeg12::conceal::{guess_dc, intra_likely, smooth_dc, smooth_edge};

const START: u8 = 1;
pub const AC_ERROR: u8 = 2;
pub const DC_ERROR: u8 = 4;
pub const MV_ERROR: u8 = 8;
pub const AC_END: u8 = 16;
pub const DC_END: u8 = 32;
pub const MV_END: u8 = 64;
pub const ERRORS: u8 = AC_ERROR | DC_ERROR | MV_ERROR;
pub const ENDS: u8 = AC_END | DC_END | MV_END;

/// What is known of a lost vector: waiting for its turn, guessed as before, guessed anew, final.
const LISTED: u8 = 1;
const SAME: u8 = 2;
const CHANGED: u8 = 4;
const FROZEN: u8 = 8;

impl Reader<'_> {
    pub fn begin_errors(&mut self) {
        self.w.status.fill(ERRORS | START | ENDS);
        self.w.missing = 3 * self.w.status.len() as i32;
    }

    /// `ff_er_add_slice`: from the slice's first macroblock to the one `by` after the current
    /// one. `status` is what that one has.
    pub fn add_slice(&mut self, by: isize, status: u8) {
        let n = self.l.mbw * self.l.mbh;
        let start = (self.resync[1] * self.l.mbw + self.resync[0]).min(n - 1);
        let end = (self.xy() as isize + by).clamp(0, n as isize) as usize;
        if start > end {
            return;
        }
        let w = &mut *self.w;
        let mut keep = !START;
        for part in [AC_ERROR | AC_END, DC_ERROR | DC_END, MV_ERROR | MV_END] {
            if status & part != 0 {
                keep &= !part;
                w.missing = w.missing.wrapping_sub((end - start + 1) as i32);
            }
        }
        if status & ERRORS != 0 {
            w.missing = i32::MAX;
        }
        w.status[start..end].iter_mut().for_each(|s| *s &= keep);
        if end == n {
            w.missing = i32::MAX;
        } else {
            w.status[end] = w.status[end] & keep | status;
        }
        w.status[start] |= START;
        if start > 0 && w.status[start - 1] & !START != ENDS {
            w.missing = i32::MAX;
        }
    }

    /// `ff_er_frame_end`
    pub fn conceal_errors(&mut self) {
        if self.w.missing == 0 {
            return;
        }
        let partitioned = self.h.partitioned;
        self.mark_errors(partitioned);
        let (w, h) = (self.l.mbw, self.l.mbh);
        let n = w * h;
        let status = self.w.status.clone();
        let has = |i: usize, e: u8| status[i] & e != 0;
        let lost: Vec<bool> = (0..n).map(|i| has(i, DC_ERROR) && has(i, MV_ERROR)).collect();
        let before = self.refs[0];
        let intra: Vec<bool> = self.p.kinds.iter().map(|k| k & INTRA != 0).collect();
        let likely = before.is_none_or(|b| intra_likely(&self.p.planes, &b.planes, &intra, &lost, self.h.kind, self.l));
        for i in (0..n).filter(|&i| lost[i]) {
            self.p.kinds[i] = if likely { INTRA } else { 0 };
        }
        let intra: Vec<bool> = self.p.kinds.iter().map(|k| k & INTRA != 0).collect();

        for i in (0..n).filter(|&i| !intra[i] && has(i, AC_ERROR) && !has(i, MV_ERROR)) {
            let at = [i % w, i / w];
            [self.mb.x, self.mb.y] = at;
            self.place();
            for k in 0..4 {
                self.mb.mv[0][k] = self.p.vectors[self.mb.at[k]].map(i32::from);
            }
            let how = if self.p.kinds[i] & FOUR != 0 { How::Four } else { How::Whole };
            self.predict_lost(at, how, [true, false]);
        }
        if self.h.kind == B {
            for i in (0..n).filter(|&i| !intra[i] && has(i, AC_ERROR) && has(i, MV_ERROR)) {
                let at = [i % w, i / w];
                [self.mb.x, self.mb.y] = at;
                self.place();
                let v = self.refs[1].map_or([0; 2], |next| next.vectors[self.mb.at[0]].map(i32::from));
                let (pp, pb) = (self.h.pp, self.h.pb);
                for (dir, by) in [pb, pb - pp].into_iter().enumerate() {
                    self.mb.mv[dir][0] = if pp != 0 { v.map(|v| v * by / pp) } else { [0; 2] };
                }
                self.predict_lost(at, How::Whole, [true; 2]);
            }
        } else if before.is_some() {
            self.guess_vectors(&intra, &status, before);
        }

        for c in 0..3 {
            // Luma has four blocks a macroblock.
            let k = (c == 0) as usize;
            let (bw, bh) = (w << k, h << k);
            let of = |x: usize, y: usize| (x >> k) + (y >> k) * w;
            let stride = self.l.stride[c];
            let (base, wrap) = (self.w.base[c], self.w.wrap[1 - k]);
            let mut dc = vec![0i16; bw * bh];
            for (i, dc) in dc.iter_mut().enumerate() {
                let (x, y) = (i % bw, i / bw);
                if intra[of(x, y)] && partitioned {
                    *dc = self.w.dc[base + y * wrap + x];
                    continue;
                }
                let sum: i32 = self.p.planes[c][y * 8 * stride + x * 8..].chunks(stride).take(8).map(|r| r[..8].iter().map(|&v| v as i32).sum::<i32>()).sum();
                *dc = ((sum + 4) >> 3) as i16;
            }
            guess_dc(&mut dc, bw, bh, |x, y| intra[of(x, y)] && has(of(x, y), DC_ERROR));
            if c == 0 {
                smooth_dc(&mut dc, bw, bh);
            }
            for (i, &dc) in dc.iter().enumerate() {
                let (x, y) = (i % bw, i / bw);
                self.w.dc[base + y * wrap + x] = dc;
                if intra[of(x, y)] && has(of(x, y), AC_ERROR) {
                    let v = (dc as i32).clamp(0, 2040) / 8;
                    self.p.planes[c][y * 8 * stride + x * 8..].chunks_mut(stride).take(8).for_each(|r| r[..8].fill(v as u8));
                }
            }
        }
        for c in 0..3 {
            let k = (c == 0) as usize;
            let (bw, bh) = (w << k, h << k);
            let of = |x: usize, y: usize| (x >> k) + (y >> k) * w;
            let stride = self.l.stride[c];
            let vector = |x: usize, y: usize| self.p.vectors[self.w.base[0] + (y * self.w.wrap[0] + x) * (2 - k)].map(i32::from);
            for (dx, dy) in [(1, 0), (0, 1)] {
                let (across, along) = if dx == 1 { (1, stride) } else { (stride, 1) };
                for y in 0..bh - dy {
                    for x in 0..bw - dx {
                        let (a, b) = (of(x, y), of(x + dx, y + dy));
                        if !has(a, ERRORS) && !has(b, ERRORS) {
                            continue;
                        }
                        let (va, vb) = (vector(x, y), vector(x + dx, y + dy));
                        // (The sum is FFmpeg's.)
                        if !intra[a] && !intra[b] && (va[0] - vb[0]).abs() + (va[1] + vb[1]).abs() < 2 {
                            continue;
                        }
                        smooth_edge(&mut self.p.planes[c][y * 8 * stride + x * 8..], across, along, has(a, ERRORS), has(b, ERRORS));
                    }
                }
            }
        }
        if self.h.kind != B {
            (0..n).filter(|&i| has(i, ERRORS)).for_each(|i| self.w.skips[i] = false);
        }
    }

    /// Finds out which macroblocks not to trust.
    fn mark_errors(&mut self, partitioned: bool) {
        let (status, skips) = (&mut self.w.status, &self.w.skips);
        for error in [AC_ERROR, DC_ERROR, MV_ERROR] {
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
        if partitioned {
            // The coefficients end before the other parts do.
            let mut ended = false;
            for s in status.iter_mut().rev() {
                let was = *s;
                if was & AC_END != 0 {
                    ended = false;
                }
                if was & (MV_END | DC_END | AC_ERROR) != 0 {
                    ended = true;
                }
                if !ended {
                    *s |= AC_ERROR;
                }
                if was & START != 0 {
                    ended = false;
                }
            }
        }
        // What comes shortly before an error is not trusted either.
        let near = if partitioned { 100 } else { 50 };
        let mut distance = 9999999;
        for error in [AC_ERROR, DC_ERROR, MV_ERROR] {
            for (s, skipped) in status.iter_mut().zip(skips).rev() {
                let was = *s;
                distance += !skipped as i32;
                if was & error != 0 {
                    distance = 0;
                }
                if distance < near {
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
            if !partitioned && *s & ERRORS != 0 {
                *s |= ERRORS;
            }
        }
    }

    /// `guess_mv`: tries the neighbours' vectors, their mean and median, none and the one the
    /// picture before has there, and takes the one whose edges fit best.
    fn guess_vectors(&mut self, intra: &[bool], status: &[u8], before: Option<&Pic>) {
        let (w, h) = (self.l.mbw, self.l.mbh);
        let n = w * h;
        let wrap = self.w.wrap[0];
        let base = self.w.base[0];
        let at = |i: usize| base + 2 * (i / w) * wrap + 2 * (i % w);
        let mut state: Vec<u8> = (0..n).map(|i| if intra[i] || status[i] & MV_ERROR == 0 { FROZEN } else { 0 }).collect();
        if let Some(before) = before {
            for i in (0..n).filter(|&i| state[i] == 0) {
                self.p.vectors[at(i)] = before.vectors[at(i)];
                self.p.field_refs[i][0] = before.field_refs[i][0];
            }
        }
        if state.iter().filter(|s| **s == FROZEN).count() <= w.max(h) / 2 {
            for i in (0..n).filter(|&i| state[i] == 0) {
                self.mb.mv[0][0] = [0; 2];
                self.predict_lost([i % w, i / w], How::Whole, [true, false]);
            }
            return;
        }
        let around = |i: usize, f: &mut dyn FnMut(usize)| {
            let (x, y) = (i % w, i / w);
            if x > 0 {
                f(i - 1);
            }
            if y > 0 {
                f(i - w);
            }
            if x + 1 < w {
                f(i + 1);
            }
            if y + 1 < h {
                f(i + w);
            }
        };
        let mut list: Vec<usize> = Vec::new();
        let add = |list: &mut Vec<usize>, state: &mut [u8], i: usize| {
            if state[i] == 0 {
                state[i] = LISTED;
                list.push(i);
            }
        };
        for i in 0..n {
            if state[i] == FROZEN {
                around(i, &mut |j| add(&mut list, &mut state, j));
            }
        }
        loop {
            let (mut none_left, mut changed) = (true, true);
            let mut pass = 0;
            while (changed || pass < 2) && pass < 10 {
                changed = false;
                for &i in &list {
                    let (x, y) = (i % w, i / w);
                    if (x ^ y ^ pass) & 1 != 0 {
                        continue;
                    }
                    let mut near = 0;
                    around(i, &mut |j| near |= state[j]);
                    if near & CHANGED == 0 && pass > 1 {
                        continue;
                    }
                    none_left = false;
                    // Left, right, above, below.
                    let sides = [(x > 0).then(|| i - 1), (x + 1 < w).then_some(i + 1), (y > 0).then(|| i - w), (y + 1 < h).then_some(i + w)];
                    let sides = sides.map(|j| j.filter(|&j| state[j] > 1));
                    let known: Vec<([i32; 2], u8)> = sides.iter().flatten().map(|&j| (self.p.vectors[at(j)].map(i32::from), self.p.field_refs[j][0])).collect();
                    if known.is_empty() {
                        continue;
                    }
                    let mut tries: Vec<[i32; 2]> = known.iter().map(|k| k.0).collect();
                    if known.len() > 1 && known.iter().all(|k| k.1 == known[0].1) {
                        let count = known.len() as i32;
                        let part = |c: usize| {
                            let v = known.iter().map(|k| k.0[c]);
                            let sum: i32 = v.clone().sum();
                            let (mut low, mut high) = (v.clone().min().unwrap_or(0), v.max().unwrap_or(0));
                            if count < 3 {
                                (low, high) = (low.min(0), high.max(0));
                            }
                            (sum / count, (sum - high - low) / if count == 4 { 2 } else { 1 })
                        };
                        let (a, b) = (part(0), part(1));
                        tries.extend([[a.0, b.0], [a.1, b.1]]);
                    }
                    let was = self.p.vectors[at(i)].map(i32::from);
                    tries.extend([[0, 0], was]);
                    let mut best = (i32::MAX, was);
                    for v in tries {
                        self.mb.mv[0][0] = v;
                        self.predict_lost([x, y], How::Whole, [true, false]);
                        let score = self.edge_error(i, &sides);
                        if score <= best.0 {
                            best = (score, v);
                        }
                    }
                    let v = best.1;
                    let [vx, vy] = v.map(|v| v as i16);
                    for at in [at(i), at(i) + 1, at(i) + wrap, at(i) + wrap + 1] {
                        self.p.vectors[at] = [vx, vy];
                    }
                    self.mb.mv[0][0] = v;
                    self.predict_lost([x, y], How::Whole, [true, false]);
                    state[i] = if v != was { CHANGED } else { SAME };
                    changed |= v != was;
                }
                pass += 1;
            }
            if none_left {
                return;
            }
            let mut next = Vec::new();
            for &i in &list {
                if state[i] & (CHANGED | SAME | FROZEN) != 0 {
                    state[i] = FROZEN;
                    around(i, &mut |j| add(&mut next, &mut state, j));
                }
            }
            list = next;
        }
    }

    /// How much a macroblock's luma differs from that of its neighbours along their edges.
    fn edge_error(&self, i: usize, sides: &[Option<usize>; 4]) -> i32 {
        let s = self.l.stride[0];
        let p = &self.p.planes[0];
        let at = i / self.l.mbw * 16 * s + i % self.l.mbw * 16;
        let along = |a: usize, b: usize, step: usize| (0..16).map(|k| (p[a + k * step] as i32 - p[b + k * step] as i32).abs()).sum::<i32>();
        let mut sum = 0;
        if sides[0].is_some() {
            sum += along(at - 1, at, s);
        }
        if sides[1].is_some() {
            sum += along(at + 15, at + 16, s);
        }
        if sides[2].is_some() {
            sum += along(at - s, at, 1);
        }
        if sides[3].is_some() {
            sum += along(at + 15 * s, at + 16 * s, 1);
        }
        sum
    }
}
