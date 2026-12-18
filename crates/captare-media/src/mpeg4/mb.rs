//! Slices and macroblocks of MPEG-4. Rust port of FFmpeg (LGPL-2.1-or-later), see NOTICE:
//! `mpeg4videodec.c`, `mpeg4video.c`, `h263dec.c`, `ituh263dec.c`, `h263.c`, `mpegvideo.c`,
//! `mpegvideo_dec.c` and `mpegvideo_unquantize.c`.

use std::sync::OnceLock;

use super::conceal::{AC_END, AC_ERROR, DC_END, DC_ERROR, ENDS, ERRORS, MV_END, MV_ERROR};
use super::head::{BUG_DC_CLIP, BUG_NO_PADDING, GMC, Head, bits_below, divide, xbits};
use super::motion::Move;
use super::pixels::{Put, xvid_idct};
use super::{B, FIELDS, FOUR, I, INTRA, Layout, P, PREDICTED, Pic, S, SKIPPED, Work, tables};
use crate::mpeg12::pixels::{Block, idct};
use crate::mpeg12::tables::{ALTERNATE, ZIGZAG};
use crate::mpeg12::{Bad, Bits, Res, Vlc, extend};

/// What vectors a macroblock has.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum How {
    Whole,
    Fields,
    Four,
}

/// The macroblock being read. Some of it lasts until the next one says otherwise.
pub(super) struct Mb {
    pub x: usize,
    pub y: usize,
    /// Where its six blocks are in [`Work::dc`].
    pub at: [usize; 6],
    pub how: How,
    /// From the picture before, and from the next one.
    pub from: [bool; 2],
    pub mv: [[[i32; 2]; 4]; 2],
    pub field_select: [[usize; 2]; 2],
    last_mv: [[[i32; 2]; 2]; 2],
    /// Moves as the whole picture does.
    pub global: bool,
    pub intra: bool,
    skipped: bool,
    predicted: bool,
    blocks: [Block; 6],
    /// The last coefficient of each, -1 when there are none.
    ends: [i32; 6],
}

impl Mb {
    pub fn new() -> Mb {
        Mb {
            x: 0,
            y: 0,
            at: [0; 6],
            how: How::Whole,
            from: [true, false],
            mv: [[[0; 2]; 4]; 2],
            field_select: [[0; 2]; 2],
            last_mv: [[[0; 2]; 2]; 2],
            global: false,
            intra: false,
            skipped: false,
            predicted: false,
            blocks: [[0; 64]; 6],
            ends: [-1; 6],
        }
    }
}

/// Codes of coefficients.
struct Coefs {
    codes: Vlc,
    run: &'static [u8],
    level: &'static [u8],
    /// From which code on they are the last of their block.
    last: usize,
    max_level: [[u8; 64]; 2],
    max_run: [[u8; 65]; 2],
}

impl Coefs {
    fn new(codes: &[(u16, u8)], run: &'static [u8], level: &'static [u8], last: usize) -> Coefs {
        let (mut max_level, mut max_run) = ([[0; 64]; 2], [[0; 65]; 2]);
        for (i, (&run, &level)) in run.iter().zip(level).enumerate() {
            let l: &mut u8 = &mut max_level[(i >= last) as usize][run as usize];
            *l = level.max(*l);
            let r: &mut u8 = &mut max_run[(i >= last) as usize][level as usize];
            *r = run.max(*r);
        }
        Coefs { codes: Vlc::new(9, codes, |i| i as i16), run, level, last, max_level, max_run }
    }

    /// Run, level (0: an escape) and whether it is the last one.
    #[inline(always)]
    fn get(&self, g: &mut Bits) -> Res<(i32, i32, bool)> {
        let i = self.codes.get(g);
        if i < 0 {
            return Err(Bad);
        }
        let i = i as usize;
        match self.run.get(i) {
            Some(&run) => Ok((run as i32, self.level[i] as i32, i >= self.last)),
            None => Ok((0, 0, false)),
        }
    }
}

struct Codes {
    /// As they mostly are, and as can be read from both ends; of intra blocks and others.
    coefs: [[Coefs; 2]; 2],
    dc: [Vlc; 2],
    kind_i: Vlc,
    kind_p: Vlc,
    luma: Vlc,
    vector: Vlc,
}

fn codes() -> &'static Codes {
    static C: OnceLock<Codes> = OnceLock::new();
    use tables as t;
    let plain = |bits: usize, t: &[(u16, u8)]| Vlc::new(bits, t, |i| i as i16);
    C.get_or_init(|| Codes {
        coefs: [
            [Coefs::new(&t::INTRA, &t::INTRA_RUN, &t::INTRA_LEVEL, 67), Coefs::new(&t::INTER, &t::INTER_RUN, &t::INTER_LEVEL, 58)],
            [Coefs::new(&t::INTRA_BOTH, &t::INTRA_BOTH_RUN, &t::INTRA_BOTH_LEVEL, 103), Coefs::new(&t::INTER_BOTH, &t::INTER_BOTH_RUN, &t::INTER_BOTH_LEVEL, 103)],
        ],
        dc: [plain(9, &t::DC_LUMA[..10]), plain(9, &t::DC_CHROMA[..10])],
        kind_i: plain(6, &t::KIND_I),
        kind_p: {
            let given: Vec<usize> = (0..t::KIND_P.len()).filter(|&i| t::KIND_P[i].1 > 0).collect();
            let codes: Vec<(u16, u8)> = given.iter().map(|&i| t::KIND_P[i]).collect();
            Vlc::new(7, &codes, |i| given[i] as i16)
        },
        luma: plain(6, &t::LUMA),
        vector: plain(9, &t::VECTOR),
    })
}

/// What follows a macroblock.
enum Then {
    Another,
    /// The slice ends.
    End,
    /// It should have ended here, but doesn't.
    Mismatch,
}

const MORE_QSCALE: [i32; 4] = [-1, -2, 1, 2];

const DC_MARKER: u32 = 0x6B001;
const MOTION_MARKER: u32 = 0x1F001;

/// `mid_pred`
fn median(a: i32, b: i32, c: i32) -> i32 {
    a.max(b).min(a.min(b).max(c))
}

/// `RSHIFT`
fn halve(v: i32, n: u32) -> i32 {
    let half = (1 << n) >> 1;
    v.wrapping_add(if v > 0 { half } else { half - 1 }) >> n
}

/// Reads one picture.
pub(super) struct Reader<'a> {
    pub h: &'a mut Head,
    pub l: &'a Layout,
    pub w: &'a mut Work,
    pub p: &'a mut Pic,
    /// The pictures before and after.
    pub refs: [Option<&'a Pic>; 2],
    pub g: Bits<'a>,
    /// Where the slice began, from which the next is looked for.
    pub again: usize,
    pub mb: Mb,
    /// The slice's first macroblock.
    pub resync: [usize; 2],
    /// The macroblocks above are from another slice.
    pub first_line: bool,
    /// Macroblocks of a partitioned slice that are still to come.
    pub left: i32,
}

impl Reader<'_> {
    pub fn xy(&self) -> usize {
        self.mb.y * self.l.mbw + self.mb.x
    }

    /// The slices, as far as they can be found.
    pub fn picture(&mut self) {
        self.begin_errors();
        let _ = self.slice();
        while self.mb.y < self.l.mbh && self.resync() {
            self.clean();
            let _ = self.slice();
        }
    }

    /// `ff_mpeg4_clean_buffers`
    fn clean(&mut self) {
        let Work { wrap, base, ac, .. } = &mut *self.w;
        let (x, y) = (self.mb.x, self.mb.y);
        let from = base[0] + 2 * y * wrap[0] + 2 * x - 1 - wrap[0];
        ac[from..from + 2 * wrap[0] + 1].fill([0; 16]);
        for base in &base[1..] {
            let from = base + y * wrap[1] + x - 1 - wrap[1];
            ac[from..from + wrap[1] + 1].fill([0; 16]);
        }
        for m in &mut self.mb.last_mv {
            m[0] = [0; 2];
        }
    }

    fn marker_length(&self) -> usize {
        match self.h.kind {
            I => 16,
            B => self.h.f_code.max(self.h.b_code).max(2) + 15,
            _ => self.h.f_code + 15,
        }
    }

    /// `ff_h263_resync`: the next slice.
    fn resync(&mut self) -> bool {
        self.g.pos = (self.g.pos + 1).next_multiple_of(8);
        if self.g.show(16) == 0 && self.packet_header().is_ok() {
            return true;
        }
        // It's not where it should be.
        self.g.pos = self.again.next_multiple_of(8);
        let mut left = self.g.left();
        while left > 16 + 1 + 5 + 5 {
            if self.g.show(16) == 0 {
                let at = self.g.pos;
                if self.packet_header().is_ok() {
                    return true;
                }
                self.g.pos = at;
            }
            self.g.pos += 8;
            left -= 8;
        }
        false
    }

    /// `ff_mpeg4_decode_video_packet_header`
    fn packet_header(&mut self) -> Res<()> {
        if self.g.left() < 20 {
            return Err(Bad);
        }
        let zeros = (0..32).find(|_| self.g.bit()).unwrap_or(32);
        if zeros != self.marker_length() {
            return Err(Bad);
        }
        let mb = self.h.packet(&mut self.g, self.l.mbw * self.l.mbh)?;
        (self.mb.x, self.mb.y) = (mb % self.l.mbw, mb / self.l.mbw);
        Ok(())
    }

    /// `mpeg4_is_resync`: which macroblock comes next when the slice ends here (-1 when that
    /// makes no sense), 0 when it doesn't.
    fn slice_ends(&mut self) -> i32 {
        let n = self.l.mbw * self.l.mbh;
        if self.h.bugs & BUG_NO_PADDING != 0 && !self.h.resync {
            return 0;
        }
        let mut v = self.g.show(16);
        while v <= 0xFF {
            if self.h.kind == B || self.h.partitioned || v >> (8 - self.h.kind) != 1 {
                break;
            }
            self.g.pos += 8 + self.h.kind as usize;
            v = self.g.show(16);
        }
        let into = self.g.pos & 7;
        if self.g.left() <= 8 {
            if v >> 8 | 0x7F >> (7 - into) == 0x7F {
                return n as i32;
            }
        } else if v == (0x7F00 << into) & 0x7F00 {
            let mut g = self.g.clone();
            g.pos = (g.pos + 1).next_multiple_of(8);
            let zeros = (0..32).find(|_| g.bit()).unwrap_or(32);
            let mb = g.get(bits_below(n)) as i32;
            if zeros >= self.marker_length() {
                return if mb == 0 || mb > n as i32 || g.left() < 6 { -1 } else { mb };
            }
        }
        0
    }

    fn set_qscale(&mut self, q: i32) {
        self.h.qscale = q.clamp(1, 31);
    }

    /// Finds the macroblock's blocks.
    pub fn place(&mut self) {
        let Work { wrap, base, .. } = &*self.w;
        let (x, y) = (self.mb.x, self.mb.y);
        let luma = base[0] + 2 * y * wrap[0] + 2 * x;
        let chroma = y * wrap[1] + x;
        self.mb.at = [luma, luma + 1, luma + wrap[0], luma + wrap[0] + 1, base[1] + chroma, base[2] + chroma];
        if [x, y] == [self.resync[0], self.resync[1] + 1] {
            self.first_line = false;
        }
    }

    /// `decode_slice`
    fn slice(&mut self) -> Res<()> {
        self.again = self.g.pos;
        self.first_line = true;
        self.resync = [self.mb.x, self.mb.y];
        self.set_qscale(self.h.qscale);
        let mask = if self.h.partitioned { AC_END | AC_ERROR } else { ENDS | ERRORS };
        if self.h.partitioned {
            let qscale = self.h.qscale;
            self.partitions()?;
            self.first_line = true;
            [self.mb.x, self.mb.y] = self.resync;
            self.set_qscale(qscale);
        }
        while self.mb.y < self.l.mbh {
            while self.mb.x < self.l.mbw {
                self.place();
                (self.mb.from, self.mb.how) = ([true, false], How::Whole);
                let then = if self.h.partitioned { self.partitioned_macroblock() } else { self.macroblock() };
                if !self.mb.intra {
                    self.forget_intra();
                }
                if self.h.kind != B {
                    self.keep_vectors();
                }
                match then {
                    Ok(Then::Another) => self.reconstruct(),
                    Ok(Then::End) => {
                        self.reconstruct();
                        self.add_slice(0, ENDS & mask);
                        self.h.padding_score = self.h.padding_score.wrapping_sub(1);
                        self.mb.x += 1;
                        if self.mb.x >= self.l.mbw {
                            (self.mb.x, self.mb.y) = (0, self.mb.y + 1);
                        }
                        return Ok(());
                    }
                    Ok(Then::Mismatch) => {
                        self.add_slice(1, ENDS & mask);
                        return Err(Bad);
                    }
                    Err(Bad) => {
                        self.add_slice(0, ERRORS & mask);
                        return Err(Bad);
                    }
                }
                self.mb.x += 1;
            }
            (self.mb.x, self.mb.y) = (0, self.mb.y + 1);
        }
        // All macroblocks are there, but not the end of the slice: encoders that don't fill the
        // last byte as they should.
        let left = self.g.left();
        if !self.h.partitioning {
            let score = &mut self.h.padding_score;
            if left >= 48 && self.g.show(24) == 0x4010 {
                *score = score.wrapping_add(32);
            }
            if left == 0 {
                *score = score.wrapping_add(16);
            } else if (2..137).contains(&left) {
                let into = self.g.pos & 7;
                let stuffed = self.g.show(8) | 0x7F >> (7 - into) == 0x7F;
                *score = score.wrapping_add(if stuffed && left <= 8 {
                    -1
                } else if stuffed && (self.g.pos + 8) & 8 != 0 && left <= 16 {
                    4
                } else {
                    1
                });
            }
        }
        if self.h.padding_score > -2 && !self.h.partitioning {
            self.h.bugs |= BUG_NO_PADDING;
            if left >= 0 {
                self.add_slice(-1, ENDS);
            }
            return Ok(());
        }
        self.h.bugs &= !BUG_NO_PADDING;
        self.add_slice(0, ENDS & mask);
        Err(Bad)
    }

    /// `ff_clean_intra_table_entries`
    fn forget_intra(&mut self) {
        for (n, at) in self.mb.at.into_iter().enumerate() {
            self.w.dc[at] = 1024;
            if n > 0 {
                self.w.ac[at] = [0; 16];
            }
        }
    }

    fn set_vectors(&mut self, v: [i32; 2]) {
        for at in &self.mb.at[..4] {
            self.p.vectors[*at] = v.map(|v| v as i16);
        }
    }

    /// `ff_h263_update_motion_val`
    fn keep_vectors(&mut self) {
        let (m, xy) = (&self.mb, self.xy());
        let v = match m.how {
            How::Four => return,
            _ if m.intra => [0, 0],
            How::Whole => m.mv[0][0],
            How::Fields => {
                let x = m.mv[0][0][0] + m.mv[0][1][0];
                self.p.field_vectors[xy] = [0, 1].map(|i| m.mv[0][i].map(|v| v as i16));
                self.p.field_refs[xy] = m.field_select[0].map(|f| f as u8);
                [x >> 1 | x & 1, m.mv[0][0][1] + m.mv[0][1][1]]
            }
        };
        self.set_vectors(v);
    }

    /// `ff_h263_pred_motion`
    fn predicted_vector(&mut self, block: usize) -> [i32; 2] {
        let at = self.mb.at[block];
        let wrap = self.w.wrap[0];
        let x = self.mb.x;
        let v = &mut self.p.vectors;
        let get = |v: &[[i16; 2]], i: usize| v[i].map(i32::from);
        let a = get(v, at - 1);
        let b = get(v, at - wrap);
        let c = get(v, [at + 2, at + 1, at + 1, at - 1][block] - wrap);
        let all = |a: [i32; 2], b: [i32; 2], c: [i32; 2]| [median(a[0], b[0], c[0]), median(a[1], b[1], c[1])];
        if self.first_line && block < 3 {
            let before = x + 1 == self.resync[0];
            return match block {
                0 if x == self.resync[0] => [0, 0],
                0 if before && x == 0 => c,
                0 | 1 if before => all(a, [0, 0], c),
                0 | 1 => a,
                2 if x == self.resync[0] => {
                    v[at - 1] = [0; 2];
                    all([0, 0], b, c)
                }
                _ => all(a, b, c),
            };
        }
        all(a, b, c)
    }

    /// `ff_h263_decode_motion`; 0xFFFF when there is no such code.
    fn vector_part(&mut self, pred: i32, f_code: usize) -> i32 {
        let g = &mut self.g;
        let code = codes().vector.get(g);
        match code {
            0 => return pred,
            ..0 => return 0xFFFF,
            _ => {}
        }
        let negative = g.bit();
        let shift = f_code - 1;
        let mut v = code;
        if shift > 0 {
            v = (((v - 1) << shift) | g.get(shift) as i32) + 1;
        }
        extend((if negative { -v } else { v }).wrapping_add(pred), 5 + f_code as u32)
    }

    fn vector(&mut self, pred: [i32; 2]) -> Res<[i32; 2]> {
        let f = self.h.f_code;
        let mut v = [0; 2];
        for (v, pred) in v.iter_mut().zip(pred) {
            *v = self.vector_part(pred, f);
            if *v >= 0xFFFF {
                return Err(Bad);
            }
        }
        Ok(v)
    }

    /// `get_amv`: the mean vector of a macroblock that moves as the whole picture does.
    fn global_vector(&self) -> [i32; 2] {
        let h = &*self.h;
        let (a, q) = (h.accuracy, h.qpel as u32);
        let len = 1 << (h.f_code + 4);
        std::array::from_fn(|n| {
            let offset = h.offset[0][n];
            let v = if h.real_points == 1 {
                if h.divx_version == 500 && h.divx_build == 413 && a >= q { offset / (1 << (a - q)) } else { halve(offset.wrapping_mul(1 << q), a) }
            } else {
                let mut d = h.delta[n];
                d[n] = d[n].wrapping_sub(1 << (16 + a + 1));
                let from = offset.wrapping_add(d[0].wrapping_mul(self.mb.x as i32 * 16)).wrapping_add(d[1].wrapping_mul(self.mb.y as i32 * 16));
                let mut sum = 0i32;
                for y in 0..16 {
                    for x in 0..16 {
                        sum = sum.wrapping_add(from.wrapping_add(d[1].wrapping_mul(y)).wrapping_add(d[0].wrapping_mul(x)) >> 16);
                    }
                }
                halve(sum, a + 8 - q)
            };
            v.clamp(-len, len - 1)
        })
    }

    fn scale(&self, n: usize) -> i32 {
        (if n < 4 { &tables::DC_SCALE_LUMA } else { &tables::DC_SCALE_CHROMA })[self.h.qscale as usize] as i32
    }

    /// `mpeg4_pred_dc`: and whether it is from above.
    fn predicted_dc(&self, n: usize) -> (i32, bool) {
        let at = self.mb.at[n];
        let wrap = self.w.wrap[(n > 3) as usize];
        let dc = |i: usize| self.w.dc[i] as i32;
        let (mut a, mut b, mut c) = (dc(at - 1), dc(at - 1 - wrap), dc(at - wrap));
        let first = self.mb.x == self.resync[0];
        if self.first_line && n != 3 {
            if n != 2 {
                (b, c) = (1024, 1024);
            }
            if n != 1 && first {
                (a, b) = (1024, 1024);
            }
        }
        if first && self.mb.y == self.resync[1] + 1 && matches!(n, 0 | 4 | 5) {
            b = 1024;
        }
        if (a - b).abs() < (b - c).abs() { (c, true) } else { (a, false) }
    }

    /// `mpeg4_get_level_dc`: keeps the DC, and gives what it is in quantized form.
    fn keep_dc(&mut self, n: usize, pred: i32, level: i32) -> i32 {
        let scale = if &self.h.tag == b"3IV1" { 8 } else { self.scale(n) };
        // `FASTDIV`, which multiplies: what went over the 16 bits is negative, and rounds down.
        let over = (1u64 << 32).div_ceil(scale as u64);
        let level = level + (((pred + (scale >> 1)) as i64 as u64).wrapping_mul(over) >> 32) as i32;
        let mut dc = level * scale;
        if dc < 0 {
            dc = 0;
        } else if dc > 2047 && self.h.bugs & BUG_DC_CLIP == 0 {
            dc = 2047;
        }
        self.w.dc[self.mb.at[n]] = dc as i16;
        level
    }

    /// `mpeg4_decode_dc`
    fn dc(&mut self, n: usize) -> Res<(i32, bool)> {
        let g = &mut self.g;
        let size = codes().dc[(n > 3) as usize].get(g);
        if size < 0 {
            return Err(Bad);
        }
        let mut level = 0;
        if size > 0 {
            let more = size as usize - 1;
            level = if &self.h.tag != b"3IV1" {
                xbits(g, size as usize)
            } else if size == 1 {
                2 * g.bit() as i32 - 1
            } else {
                let positive = g.bit();
                let v = g.get(more) as i32 + (1 << more);
                if positive { v } else { -v }
            };
            if size > 8 {
                g.pos += 1;
            }
        }
        let (pred, above) = self.predicted_dc(n);
        match self.keep_dc(n, pred, level) {
            ..0 => Err(Bad),
            level => Ok((level, above)),
        }
    }

    /// `ff_mpeg4_pred_ac`
    fn predict_ac(&mut self, n: usize, above: bool) {
        let (x, y, at, xy) = (self.mb.x, self.mb.y, self.mb.at[n], self.xy());
        let b = &mut self.mb.blocks[n];
        if self.mb.predicted {
            let wrap = self.w.wrap[(n > 3) as usize];
            let from = &self.w.ac[if above { at - wrap } else { at - 1 }];
            let q = self.h.qscale;
            // The neighbour's quantizer, when it is another macroblock's and not the same.
            let other = if above { (y > 0 && !matches!(n, 2 | 3)).then(|| xy - self.l.mbw) } else { (x > 0 && !matches!(n, 1 | 3)).then(|| xy - 1) };
            let other = other.map(|i| self.w.qscale[i]).filter(|&o| o != q);
            for i in 1..8 {
                let v = from[if above { i + 8 } else { i }] as i32;
                let v = other.map_or(v, |o| divide((v * o) as i64, q as i64) as i32);
                let d = &mut b[if above { i } else { i * 8 }];
                *d = (*d as i32 + v) as i16;
            }
        }
        let keep = &mut self.w.ac[at];
        for i in 1..8 {
            (keep[i], keep[i + 8]) = (b[i * 8], b[i]);
        }
    }

    /// `mpeg4_decode_block`
    fn block(&mut self, n: usize, coded: bool, dc_alone: bool, both_ways: bool) -> Res<()> {
        let intra = self.mb.intra;
        if !coded && !intra {
            self.mb.ends[n] = -1;
            return Ok(());
        }
        self.mb.blocks[n] = [0; 64];
        let (mut i, mut above, mut pred) = (-1i32, false, 0);
        if intra {
            if dc_alone {
                let level;
                if self.h.partitioned {
                    let scale = self.scale(n);
                    level = (self.w.dc[self.mb.at[n]] as i32 + (scale >> 1)) / scale;
                    above = (self.w.directions[self.xy()] as u32) << n & 32 != 0;
                } else {
                    (level, above) = self.dc(n)?;
                }
                self.mb.blocks[n][0] = level as i16;
                i = 0;
            } else {
                (pred, above) = self.predicted_dc(n);
            }
        }
        if coded {
            let t = &codes().coefs[both_ways as usize][!intra as usize];
            let scan = match (intra && self.mb.predicted, above) {
                (true, false) => &ALTERNATE,
                (true, true) if !self.h.alternate_scan => &tables::ALTERNATE_ACROSS,
                (false, _) if !self.h.alternate_scan => &ZIGZAG,
                _ => &ALTERNATE,
            };
            let (mul, add) = if intra || self.h.mpeg_quant { (1, 0) } else { (self.h.qscale * 2, (self.h.qscale - 1) | 1) };
            let old = &self.h.tag == b"3IV1";
            let mut g = self.g.clone();
            let b = &mut self.mb.blocks[n];
            loop {
                let (mut run, mut level, mut last) = t.get(&mut g)?;
                if level != 0 {
                    level = level * mul + add;
                    if g.bit() {
                        level = -level;
                    }
                } else if both_ways {
                    if !g.bit() {
                        return Err(Bad);
                    }
                    last = g.bit();
                    run = g.get(6) as i32;
                    if !g.bit() {
                        return Err(Bad);
                    }
                    level = g.get(11) as i32 * mul + add;
                    if g.get(5) != 0x10 {
                        return Err(Bad);
                    }
                    if g.bit() {
                        level = -level;
                    }
                } else if g.bit() == old {
                    // The level is more than the codes have for this run.
                    (run, level, last) = t.get(&mut g)?;
                    if level == 0 {
                        return Err(Bad);
                    }
                    level = (level + t.max_level[last as usize][run as usize] as i32) * mul + add;
                    if g.bit() {
                        level = -level;
                    }
                } else if g.bit() == old {
                    // The run is more than they have for this level.
                    (run, level, last) = t.get(&mut g)?;
                    if level == 0 {
                        return Err(Bad);
                    }
                    run += t.max_run[last as usize][level as usize] as i32 + 1;
                    level = level * mul + add;
                    if g.bit() {
                        level = -level;
                    }
                } else {
                    last = g.bit();
                    run = g.get(6) as i32;
                    if !old && !g.bit() {
                        return Err(Bad);
                    }
                    level = extend(g.get(12) as i32, 12);
                    if !old && !g.bit() {
                        return Err(Bad);
                    }
                    level = if level > 0 { level * mul + add } else { level * mul - add }.clamp(-2048, 2047);
                }
                i += run + 1;
                if i > if last { 63 } else { 62 } {
                    return Err(Bad);
                }
                b[scan[i as usize] as usize] = level as i16;
                if last {
                    break;
                }
            }
            self.g.pos = g.pos;
        }
        if intra {
            if !dc_alone {
                let level = self.mb.blocks[n][0] as i32;
                self.mb.blocks[n][0] = self.keep_dc(n, pred, level) as i16;
                i = i.max(0);
            }
            self.predict_ac(n, above);
        }
        self.mb.ends[n] = i;
        Ok(())
    }

    /// Which blocks of luma there are.
    fn luma(&mut self) -> Res<u8> {
        match codes().luma.get(&mut self.g) {
            ..0 => Err(Bad),
            v => Ok(v as u8),
        }
    }

    /// The kind of a macroblock of an I-picture: its chroma blocks, 4: another quantizer.
    fn intra_kind(&mut self) -> Res<Option<u8>> {
        loop {
            if self.h.partitioned && self.g.show(19) == DC_MARKER {
                return Ok(None);
            }
            match codes().kind_i.get(&mut self.g) {
                ..0 => return Err(Bad),
                8 => {}
                v => return Ok(Some(v as u8)),
            }
        }
    }

    /// The kind of a macroblock of a P- or S-picture: its chroma blocks, 4: intra, 8: another
    /// quantizer, 16: four vectors. None when it is skipped.
    fn kind(&mut self) -> Res<Option<u8>> {
        loop {
            if self.h.partitioned && self.g.show(17) == MOTION_MARKER {
                return Err(Bad);
            }
            if self.g.bit() {
                return Ok(None);
            }
            match codes().kind_p.get(&mut self.g) {
                ..0 => return Err(Bad),
                20 => {}
                v => return Ok(Some(v as u8)),
            }
        }
    }

    fn change_qscale(&mut self) {
        let by = MORE_QSCALE[self.g.get(2) as usize];
        self.set_qscale(self.h.qscale + by);
    }

    /// `mpeg4_decode_mb`
    fn macroblock(&mut self) -> Res<Then> {
        let xy = self.xy();
        let gmc = self.h.kind == S && self.h.sprites == GMC;
        match self.h.kind {
            P | S => match self.kind()? {
                None => {
                    let v = if gmc { self.global_vector() } else { [0, 0] };
                    self.skip(gmc, v);
                    self.p.kinds[xy] = SKIPPED;
                }
                Some(kind) if kind & 4 != 0 => self.intra(kind & 3, kind & 8 != 0)?,
                Some(kind) => self.inter(kind, gmc)?,
            },
            B => self.between()?,
            _ => {
                let kind = self.intra_kind()?.ok_or(Bad)?;
                self.intra(kind & 3, kind & 4 != 0)?;
            }
        }
        let next = self.slice_ends();
        if next == 0 {
            return Ok(Then::Another);
        }
        if (xy as i32 + 1) < next && self.h.kind == B && self.refs[1].and_then(|p| p.skips.get(xy + 1)) == Some(&true) {
            return Ok(Then::Another);
        }
        Ok(Then::End)
    }

    fn skip(&mut self, gmc: bool, v: [i32; 2]) {
        let xy = self.xy();
        let m = &mut self.mb;
        (m.intra, m.ends, m.from, m.how) = (false, [-1; 6], [true, false], How::Whole);
        (m.global, m.skipped, m.mv[0][0]) = (gmc, !gmc, v);
        self.p.skips[xy] = !gmc;
    }

    fn intra(&mut self, chroma: u8, other_qscale: bool) -> Res<()> {
        let xy = self.xy();
        self.mb.intra = true;
        self.mb.predicted = self.g.bit();
        self.p.kinds[xy] = INTRA;
        let coded = chroma | self.luma()? << 2;
        let dc_alone = self.h.qscale < self.h.dc_threshold;
        if other_qscale {
            self.change_qscale();
        }
        if !self.h.progressive {
            self.h.field_dct = self.g.bit();
        }
        (0..6).try_for_each(|n| self.block(n, coded << n & 32 != 0, dc_alone, false))
    }

    fn inter(&mut self, kind: u8, gmc: bool) -> Res<()> {
        let xy = self.xy();
        let four = kind & 16 != 0;
        self.mb.intra = false;
        self.mb.global = gmc && !four && self.g.bit();
        let coded = kind & 3 | (self.luma()? ^ 15) << 2;
        if kind & 8 != 0 {
            self.change_qscale();
        }
        if !self.h.progressive && (coded != 0 || &self.h.tag == b"XVIX") {
            self.h.field_dct = self.g.bit();
        }
        self.p.kinds[xy] = 0;
        if four {
            self.p.kinds[xy] = FOUR;
            self.mb.how = How::Four;
            for i in 0..4 {
                let pred = self.predicted_vector(i);
                let v = self.vector(pred)?;
                self.mb.mv[0][i] = v;
                self.p.vectors[self.mb.at[i]] = v.map(|v| v as i16);
            }
        } else if self.mb.global {
            self.mb.mv[0][0] = self.global_vector();
        } else if !self.h.progressive && self.g.bit() {
            self.p.kinds[xy] = FIELDS;
            self.mb.how = How::Fields;
            self.mb.field_select[0] = std::array::from_fn(|_| self.g.bit() as usize);
            let [x, y] = self.predicted_vector(0);
            for i in 0..2 {
                self.mb.mv[0][i] = self.vector([x, y / 2])?;
            }
        } else {
            let pred = self.predicted_vector(0);
            self.mb.mv[0][0] = self.vector(pred)?;
        }
        (0..6).try_for_each(|n| self.block(n, coded << n & 32 != 0, false, false))
    }

    /// A macroblock of a B-picture.
    fn between(&mut self) -> Res<()> {
        let xy = self.xy();
        (self.mb.intra, self.mb.global) = (false, false);
        if self.mb.x == 0 {
            self.mb.last_mv = [[[0; 2]; 2]; 2];
        }
        if self.refs[1].is_some_and(|p| p.skips[xy]) {
            let m = &mut self.mb;
            (m.skipped, m.ends, m.mv) = (true, [-1; 6], [[[0; 2]; 4]; 2]);
            self.p.kinds[xy] = SKIPPED;
            return Ok(());
        }
        self.mb.skipped = false;
        self.p.kinds[xy] = 0;
        let mut coded = 0;
        if self.g.bit() {
            self.direct([0, 0]);
        } else {
            let empty = self.g.bit();
            // Direct, from both, from the next, from the one before.
            let kind = (0..4).find(|_| self.g.bit()).ok_or(Bad)?;
            if !empty {
                coded = self.g.get(6) as u8;
            }
            if kind != 0 && coded != 0 && self.g.bit() {
                let by = self.g.bit() as i32 * 4 - 2;
                self.set_qscale(self.h.qscale + by);
            }
            let from = [kind & 1 != 0, matches!(kind, 1 | 2)];
            let mut fields = false;
            if !self.h.progressive {
                if coded != 0 {
                    self.h.field_dct = self.g.bit();
                }
                fields = kind != 0 && self.g.bit();
                if fields {
                    for dir in (0..2).filter(|&dir| from[dir]) {
                        self.mb.field_select[dir] = std::array::from_fn(|_| self.g.bit() as usize);
                    }
                }
            }
            if kind == 0 {
                let x = self.vector_part(0, 1);
                let y = self.vector_part(0, 1);
                self.direct([x, y]);
            } else {
                self.mb.from = from;
                self.mb.how = if fields { How::Fields } else { How::Whole };
                for (dir, code) in [self.h.f_code, self.h.b_code].into_iter().enumerate() {
                    if !from[dir] {
                        continue;
                    }
                    for i in 0..1 + fields as usize {
                        let [x, y] = self.mb.last_mv[dir][i];
                        let x = self.vector_part(x, code);
                        let y = self.vector_part(if fields { y / 2 } else { y }, code);
                        self.mb.mv[dir][i] = [x, y];
                        if fields {
                            self.mb.last_mv[dir][i] = [x, y * 2];
                        } else {
                            self.mb.last_mv[dir] = [[x, y]; 2];
                        }
                    }
                }
            }
        }
        (0..6).try_for_each(|n| self.block(n, coded << n & 32 != 0, false, false))
    }

    /// `ff_mpeg4_set_direct_mv`: vectors worked out from those of the next picture.
    fn direct(&mut self, by: [i32; 2]) {
        let xy = self.xy();
        let h = &*self.h;
        let m = &mut self.mb;
        m.from = [true, true];
        let Some(next) = self.refs[1] else {
            (m.how, m.mv) = (How::Whole, [[by; 4]; 2]);
            return;
        };
        let scaled = |p: [i16; 2], pb: i32, pp: i32| -> [[i32; 2]; 2] {
            let p = p.map(i32::from);
            let first: [i32; 2] = std::array::from_fn(|i| p[i].wrapping_mul(pb) / pp + by[i]);
            [first, std::array::from_fn(|i| if by[i] != 0 { first[i] - p[i] } else { p[i].wrapping_mul(pb - pp) / pp })]
        };
        if next.kinds[xy] & FOUR != 0 {
            m.how = How::Four;
            for i in 0..4 {
                [m.mv[0][i], m.mv[1][i]] = scaled(next.vectors[m.at[i]], h.pb, h.pp);
            }
        } else if next.kinds[xy] & FIELDS != 0 {
            m.how = How::Fields;
            for i in 0..2 {
                let select = next.field_refs[xy][i] as i32;
                (m.field_select[0][i], m.field_select[1][i]) = (select as usize, i);
                let d = if h.top_first { i as i32 - select } else { select - i as i32 };
                [m.mv[0][i], m.mv[1][i]] = scaled(next.field_vectors[xy][i], h.pb_field + d, (h.pp_field + d).max(1));
            }
        } else {
            let [a, b] = scaled(next.vectors[m.at[0]], h.pb, h.pp);
            m.mv = [[a; 4], [b; 4]];
            // (FFmpeg means to make an exception for DivX, but looks for it in the wrong place.)
            m.how = if h.qpel { How::Four } else { How::Whole };
        }
    }

    /// `ff_mpeg4_decode_partitions`: the parts of a slice before its coefficients: first what
    /// matters most of every macroblock, then the rest.
    fn partitions(&mut self) -> Res<()> {
        let intra = self.h.kind == I;
        let (error, end) = if intra { (DC_ERROR | MV_ERROR, DC_END | MV_END) } else { (MV_ERROR, MV_END) };
        let first = self.xy();
        let count = match self.partition_a() {
            Ok(n) if n > 0 && first + n <= self.l.mbw * self.l.mbh => n,
            _ => {
                self.add_slice(0, error);
                return Err(Bad);
            }
        };
        self.left = count as i32;
        let (fill, marker, long) = if intra { (9, DC_MARKER, 19) } else { (10, MOTION_MARKER, 17) };
        while self.g.show(fill) == 1 {
            self.g.pos += fill;
        }
        if self.g.get(long) != marker {
            return Err(Bad);
        }
        self.add_slice(-1, end);
        let done = self.partition_b(count);
        if self.h.kind == P {
            match done {
                Ok(()) => self.add_slice(-1, DC_END),
                Err(Bad) => self.add_slice(0, DC_ERROR),
            }
        }
        done
    }

    /// How many macroblocks it has.
    fn partition_a(&mut self) -> Res<usize> {
        let mut count = 0;
        let gmc = self.h.kind == S && self.h.sprites == GMC;
        self.first_line = true;
        while self.mb.y < self.l.mbh {
            while self.mb.x < self.l.mbw {
                let xy = self.xy();
                self.place();
                if self.h.kind == I {
                    let Some(kind) = self.intra_kind()? else { return Ok(count) };
                    self.w.coded[xy] = kind & 3;
                    self.p.kinds[xy] = INTRA;
                    self.mb.intra = true;
                    if kind & 4 != 0 {
                        self.change_qscale();
                    }
                    self.w.qscale[xy] = self.h.qscale;
                    self.partition_dc()?;
                } else {
                    match self.kind() {
                        Err(Bad) if self.g.show(17) == MOTION_MARKER => return Ok(count),
                        Err(Bad) => return Err(Bad),
                        Ok(None) => {
                            self.p.kinds[xy] = SKIPPED;
                            let v = if gmc { self.global_vector() } else { [0, 0] };
                            self.set_vectors(v);
                            self.forget_intra();
                        }
                        Ok(Some(kind)) => {
                            self.w.coded[xy] = kind & 11;
                            self.mb.intra = kind & 4 != 0;
                            if self.mb.intra {
                                self.p.kinds[xy] = INTRA;
                                self.set_vectors([0, 0]);
                            } else {
                                self.forget_intra();
                                let four = kind & 16 != 0;
                                self.mb.global = gmc && !four && self.g.bit();
                                if four {
                                    self.p.kinds[xy] = FOUR;
                                    for i in 0..4 {
                                        let pred = self.predicted_vector(i);
                                        let v = self.vector(pred)?;
                                        self.p.vectors[self.mb.at[i]] = v.map(|v| v as i16);
                                    }
                                } else {
                                    let pred = self.predicted_vector(0);
                                    let v = if self.mb.global { self.global_vector() } else { self.vector(pred)? };
                                    self.p.kinds[xy] = 0;
                                    self.set_vectors(v);
                                }
                            }
                        }
                    }
                }
                count += 1;
                self.mb.x += 1;
            }
            (self.mb.x, self.mb.y) = (0, self.mb.y + 1);
        }
        Ok(count)
    }

    fn partition_dc(&mut self) -> Res<()> {
        let mut directions = 0;
        for n in 0..6 {
            directions = directions << 1 | self.dc(n)?.1 as u8;
        }
        let xy = self.xy();
        self.w.directions[xy] = directions;
        Ok(())
    }

    fn partition_b(&mut self, count: usize) -> Res<()> {
        [self.mb.x, self.mb.y] = self.resync;
        self.first_line = true;
        for done in 1..=count {
            let xy = self.xy();
            self.place();
            let kind = self.p.kinds[xy];
            let other_qscale = self.w.coded[xy] & 8 != 0;
            if kind & INTRA != 0 {
                let predicted = self.g.bit();
                let luma = self.luma()?;
                if self.h.kind != I {
                    if other_qscale {
                        self.change_qscale();
                    }
                    self.w.qscale[xy] = self.h.qscale;
                    self.partition_dc()?;
                    self.w.coded[xy] &= 3;
                }
                self.w.coded[xy] |= luma << 2;
                if predicted {
                    self.p.kinds[xy] |= PREDICTED;
                }
            } else if kind & SKIPPED != 0 {
                self.w.qscale[xy] = self.h.qscale;
                self.w.coded[xy] = 0;
            } else {
                let luma = self.luma()?;
                if other_qscale {
                    self.change_qscale();
                }
                self.w.qscale[xy] = self.h.qscale;
                self.w.coded[xy] = self.w.coded[xy] & 3 | (luma ^ 15) << 2;
            }
            self.mb.x += 1;
            if self.mb.x == self.l.mbw && done < count {
                (self.mb.x, self.mb.y) = (0, self.mb.y + 1);
            }
        }
        Ok(())
    }

    /// `mpeg4_decode_partitioned_mb`: its coefficients.
    fn partitioned_macroblock(&mut self) -> Res<Then> {
        let xy = self.xy();
        let (kind, coded) = (self.p.kinds[xy], self.w.coded[xy]);
        let dc_alone = self.h.qscale < self.h.dc_threshold;
        if self.w.qscale[xy] != self.h.qscale {
            self.set_qscale(self.w.qscale[xy]);
        }
        self.mb.intra = kind & INTRA != 0;
        if self.mb.intra {
            self.mb.predicted = kind & PREDICTED != 0;
        }
        for (v, at) in self.mb.mv[0].iter_mut().zip(self.mb.at) {
            *v = self.p.vectors[at].map(i32::from);
        }
        if kind & SKIPPED != 0 {
            let v = self.mb.mv[0][0];
            self.skip(self.h.kind == S && self.h.sprites == GMC, v);
        } else {
            if !self.mb.intra && kind & FOUR != 0 {
                self.mb.how = How::Four;
            }
            let both_ways = self.h.both_ways;
            (0..6).try_for_each(|n| self.block(n, coded << n & 32 != 0, dc_alone, both_ways))?;
        }
        self.left -= 1;
        let ends = self.slice_ends() != 0;
        Ok(if self.left <= 0 {
            if ends { Then::End } else { Then::Mismatch }
        } else if ends && self.w.coded.get(xy + 1).is_some_and(|c| *c != 0) {
            Then::End
        } else {
            Then::Another
        })
    }

    /// Predicts the macroblock by its vectors alone.
    fn predict(&mut self) {
        let m = &self.mb;
        let mut put = if self.h.down && self.h.kind != B { Put::Down } else { Put::Round };
        for dir in 0..2 {
            if let Some(from) = self.refs[dir].filter(|_| m.from[dir]) {
                Move { h: self.h, l: self.l, m, from: &from.planes, put }.run(&mut self.p.planes, dir);
                put = Put::Mean;
            }
        }
    }

    /// `mpeg_er_decode_mb`: predicts a macroblock whose data is lost.
    pub fn predict_lost(&mut self, at: [usize; 2], how: How, from: [bool; 2]) {
        let m = &mut self.mb;
        [m.x, m.y] = at;
        (m.how, m.from, m.global) = (how, from, false);
        let xy = self.xy();
        self.w.skips[xy] = self.h.kind == B;
        self.predict();
    }

    /// `ff_mpv_reconstruct_mb`
    fn reconstruct(&mut self) {
        let xy = self.xy();
        let q = self.h.qscale;
        self.w.qscale[xy] = q;
        self.w.skips[xy] = std::mem::take(&mut self.mb.skipped) || self.h.kind == B;
        if !self.mb.intra {
            self.predict();
        }
        let (add, scales) = ((q - 1) | 1, [self.scale(0), self.scale(4)]);
        let m = &mut self.mb;
        let xvid = self.h.xvid_build >= 0;
        for n in 0..6 {
            let c = (n + 1usize).saturating_sub(4);
            let b = &mut m.blocks[n];
            if m.intra {
                let dc = b[0] as i32 * scales[(n > 3) as usize];
                if self.h.mpeg_quant {
                    for (v, &by) in b.iter_mut().zip(&self.h.intra_matrix) {
                        // Towards zero.
                        *v = (*v as i32 * 2 * q * by as i32 / 16) as i16;
                    }
                } else {
                    for v in b.iter_mut().filter(|v| **v != 0) {
                        *v = (*v as i32 * 2 * q + if *v < 0 { -add } else { add }) as i16;
                    }
                }
                b[0] = dc as i16;
            } else if m.ends[n] < 0 {
                continue;
            } else if self.h.mpeg_quant {
                let mut sum = -1i32;
                for (v, &by) in b.iter_mut().zip(&self.h.inter_matrix) {
                    if *v != 0 {
                        let level = (((*v as i32).abs() * 2 + 1) * 2 * q * by as i32) >> 5;
                        *v = (if *v < 0 { -level } else { level }) as i16;
                        sum += *v as i32;
                    }
                }
                b[63] ^= (sum & 1) as i16;
            }
            let stride = self.l.stride[c];
            let (at, stride) = if c > 0 {
                (m.y * 8 * stride + m.x * 8, stride)
            } else {
                let corner = m.y * 16 * stride + m.x * 16 + (n & 1) * 8;
                if self.h.field_dct { (corner + (n >> 1) * stride, stride * 2) } else { (corner + (n >> 1) * 8 * stride, stride) }
            };
            let dst = &mut self.p.planes[c][at..];
            match (xvid, m.intra) {
                (true, true) => xvid_idct::<false>(dst, stride, b),
                (true, false) => xvid_idct::<true>(dst, stride, b),
                (false, true) => idct::<false>(dst, stride, b),
                (false, false) => idct::<true>(dst, stride, b),
            }
        }
    }
}
