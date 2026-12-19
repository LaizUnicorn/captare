//! Against the reference ffmpeg (env `CAPTARE_REF_FFMPEG`), sample for sample with its plain C
//! code (`-cpuflags 0`): files its encoders make, and streams made here out of random
//! macroblocks that obey the syntax. These use what the encoders never do: field pictures,
//! dual prime, 16x8, concealment vectors, 4:4:4, full-sample vectors, slices across rows. And
//! damage: never a panic, and FFmpeg's pictures wherever those don't depend on what its memory
//! held before.

use super::{BOTTOM, Decoder, FRAME, TOP, tables};
use crate::demux::any::Demuxer;
use crate::filter::reftool::{self, RefFfmpeg};

pub(crate) struct Rng(pub u64);

impl Rng {
    pub fn next(&mut self) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0.wrapping_mul(0x2545F4914F6CDD1D) >> 32) as u32
    }

    pub fn below(&mut self, n: usize) -> usize {
        self.next() as usize % n
    }

    pub fn one_in(&mut self, n: usize) -> bool {
        self.below(n) == 0
    }

    /// One of `a..=b`, often near 0.
    pub fn within(&mut self, a: i32, b: i32) -> i32 {
        let v = if self.one_in(2) { self.below(17) as i32 - 8 } else { a + self.below((b - a + 1) as usize) as i32 };
        v.clamp(a, b)
    }
}

/// Writes bits, the highest first.
#[derive(Default)]
pub(crate) struct Writer(pub Vec<bool>);

impl Writer {
    pub fn put(&mut self, v: u32, n: u32) {
        self.0.extend((0..n).rev().map(|i| v >> i & 1 == 1));
    }

    pub fn code(&mut self, (code, n): (u16, u8)) {
        self.put(code as u32, n as u32);
    }

    /// A start code, after the bits that fill the byte.
    pub fn unit(&mut self, code: u32) {
        while !self.0.len().is_multiple_of(8) {
            self.0.push(false);
        }
        self.put(0x100 | code, 32);
    }

    pub fn bytes(&self) -> Vec<u8> {
        self.0.chunks(8).map(|c| c.iter().enumerate().fold(0, |b, (i, v)| b | (*v as u8) << (7 - i))).collect()
    }
}

/// What the made streams had.
#[derive(Debug, Default)]
struct Used {
    frames: usize,
    fields: usize,
    kinds: [usize; 3],
    chroma: [usize; 3],
    mpeg1: usize,
    skipped: usize,
    whole: usize,
    by_field: usize,
    halves: usize,
    dual: usize,
    interlaced_dct: usize,
    escapes: usize,
    concealment: usize,
    across_rows: usize,
    /// Pictures compared, and those that depend on what FFmpeg's memory held.
    same: usize,
    unsure: usize,
    /// Files whose damaged headers change the size.
    resized: usize,
}

#[derive(Clone, Copy)]
struct Stream {
    mpeg2: bool,
    w: usize,
    h: usize,
    chroma: u32,
    progressive: bool,
}

impl Stream {
    fn new(r: &mut Rng) -> Stream {
        let mpeg2 = !r.one_in(4);
        Stream { mpeg2, w: 1 + r.below(150), h: 1 + r.below(120), chroma: if mpeg2 && r.one_in(2) { 1 + r.below(3) as u32 } else { 1 }, progressive: !mpeg2 || r.one_in(4) }
    }

    fn rows(&self) -> usize {
        if self.progressive { self.h.div_ceil(16) } else { self.h.div_ceil(32) * 2 }
    }

    fn matrix(w: &mut Writer, r: &mut Rng, intra: bool) {
        let given = r.one_in(3);
        w.put(given as u32, 1);
        if given {
            let flat = 1 + r.below(255) as u32;
            let mixed = r.one_in(2);
            for i in 0..64 {
                w.put(if intra && i == 0 { 8 } else if mixed { 1 + r.below(255) as u32 } else { flat }, 8);
            }
        }
    }

    fn header(&self, w: &mut Writer, r: &mut Rng, low_delay: bool) {
        w.unit(0xB3);
        w.put(self.w as u32, 12);
        w.put(self.h as u32, 12);
        w.put(0x13, 8);
        w.put(0x3FFFF, 18);
        w.put(1, 1);
        w.put(20, 10);
        w.put(0, 1);
        Self::matrix(w, r, true);
        Self::matrix(w, r, false);
        if self.mpeg2 {
            w.unit(0xB5);
            w.put(1, 4);
            w.put(0x14, 8);
            w.put(self.progressive as u32, 1);
            w.put(self.chroma, 2);
            w.put(0, 4);
            w.put(0, 12);
            w.put(1, 1);
            w.put(0, 8);
            w.put(low_delay as u32, 1);
            w.put(0, 7);
        }
    }
}

/// A picture's header, as the macroblocks need it.
#[derive(Clone, Copy)]
struct Pic {
    kind: u32,
    structure: u8,
    f: [[u32; 2]; 2],
    full: [bool; 2],
    frame_only: bool,
    concealment: bool,
    intra_vlc: bool,
    top_first: bool,
}

impl Pic {
    fn header(w: &mut Writer, r: &mut Rng, s: &Stream, kind: u32, structure: u8) -> Pic {
        let field = structure != FRAME;
        let progressive = s.progressive || !field && r.one_in(3);
        let mut p = Pic {
            kind,
            structure,
            f: std::array::from_fn(|_| std::array::from_fn(|_| 1 + r.below(5) as u32)),
            full: [false; 2],
            frame_only: !field && (s.progressive || r.one_in(4)),
            concealment: s.mpeg2 && r.one_in(5),
            intra_vlc: r.one_in(2),
            top_first: r.one_in(2),
        };
        w.unit(0);
        w.put(r.below(1024) as u32, 10);
        w.put(kind, 3);
        w.put(0xFFFF, 16);
        for i in 0..kind as usize - 1 {
            if s.mpeg2 {
                w.put(7, 4);
            } else {
                p.full[i] = r.one_in(3);
                p.f[i][1] = p.f[i][0];
                w.put(p.full[i] as u32, 1);
                w.put(p.f[i][0], 3);
            }
        }
        w.put(0, 1);
        if s.mpeg2 {
            w.unit(0xB5);
            w.put(8, 4);
            p.f.iter().flatten().for_each(|f| w.put(*f, 4));
            w.put(r.below(4) as u32, 2);
            w.put(structure as u32, 2);
            w.put(p.top_first as u32, 1);
            w.put(p.frame_only as u32, 1);
            w.put(p.concealment as u32, 1);
            w.put(r.below(2) as u32, 1);
            w.put(p.intra_vlc as u32, 1);
            w.put(r.below(2) as u32, 1);
            w.put(r.below(2) as u32, 1);
            w.put(0, 1);
            w.put(progressive as u32, 1);
            w.put(0, 1);
            if r.one_in(6) {
                w.unit(0xB5);
                w.put(3, 4);
                (0..4).for_each(|i| Stream::matrix(w, r, i % 2 == 0));
            }
        } else {
            p.frame_only = true;
            p.intra_vlc = false;
        }
        p
    }
}

/// What the writer of a slice keeps, like the reader.
struct Mbs<'a> {
    w: &'a mut Writer,
    r: &'a mut Rng,
    u: &'a mut Used,
    s: Stream,
    p: Pic,
    mbw: usize,
    last: [[[i32; 2]; 2]; 2],
    dirs: [bool; 2],
    intra: bool,
}

impl Mbs<'_> {
    fn field(&self) -> bool {
        self.p.structure != FRAME
    }

    /// The vectors that stay in the picture, for a block `h` rows high that starts at `top` of
    /// a field or frame with `rows`.
    fn range(&self, x: usize, top: usize, h: usize, rows: usize) -> [[i32; 2]; 2] {
        [[-32 * x as i32, 32 * (self.mbw - 1 - x) as i32], [-2 * top as i32, 2 * (rows - h - top) as i32]]
    }

    fn motion(&mut self, f: u32, v: i32, pred: i32) {
        let shift = f - 1;
        let span = 32 << shift;
        let mut d = (v - pred).rem_euclid(span);
        if d >= span / 2 {
            d -= span;
        }
        if d == 0 {
            return self.w.put(1, 1);
        }
        let a = d.unsigned_abs() - 1;
        self.w.code(tables::MOTION[(a >> shift) as usize + 1]);
        self.w.put((d < 0) as u32, 1);
        self.w.put(a & ((1 << shift) - 1), shift);
    }

    /// A vector part within `range` that the code can give.
    fn pick(&mut self, f: u32, range: [i32; 2]) -> i32 {
        let most = 16 << (f - 1);
        self.r.within(range[0].max(-most), range[1].min(most - 1))
    }

    fn coefs(&mut self, intra: bool, scale: usize) {
        let table = if intra && self.p.intra_vlc { &tables::COEFS_2 } else { &tables::COEFS_1 };
        let end = table[112];
        let mut at = intra as usize;
        let mut first = !intra;
        let wanted = if self.r.one_in(4) { self.r.below(64) } else { self.r.below(6) };
        let mut n = 0;
        while at < 64 && (first || n < wanted) {
            n += 1;
            if self.r.one_in(12) {
                // Escape.
                self.u.escapes += 1;
                let long = self.r.one_in(2);
                let run = self.r.below(if long { 64 - at } else { 1 });
                self.w.code(table[111]);
                self.w.put(run as u32, 6);
                let most = if self.s.mpeg2 { 2047 } else { 255 };
                let level = (1 + self.r.below(most / scale.max(1))) as i32 * if self.r.one_in(2) { 1 } else { -1 };
                if self.s.mpeg2 {
                    self.w.put(level as u32 & 0xFFF, 12);
                } else if level.abs() < 128 {
                    self.w.put(level as u32 & 0xFF, 8);
                } else {
                    self.w.put(if level < 0 { 0x80 } else { 0 }, 8);
                    self.w.put(level as u32 & 0xFF, 8);
                }
                at += run + 1;
            } else {
                let i = if self.r.one_in(2) { self.r.below(111) } else { [0, 1, 2, 40, 58, 63][self.r.below(6)] };
                let run = tables::RUN[i] as usize;
                if at + run > 63 {
                    if first {
                        continue;
                    }
                    break;
                }
                if first && i == 0 {
                    self.w.put(1, 1);
                } else {
                    self.w.code(table[i]);
                }
                self.w.put(self.r.below(2) as u32, 1);
                at += run + 1;
            }
            first = false;
        }
        self.w.code(end);
    }

    fn dc(&mut self, chroma: bool) {
        // (The sums stay small: each difference may have either sign.)
        let n = if self.r.one_in(8) { self.r.below(9) } else { self.r.below(5) };
        self.w.code(if chroma { tables::DC_CHROMA[n] } else { tables::DC_LUMA[n] });
        self.w.put(self.r.below(1 << n) as u32, n as u32);
    }

    /// Whether a macroblock at `x`, `y` may be skipped, with the vectors of the one before.
    fn may_skip(&mut self, x: usize, y: usize) -> bool {
        if self.p.kind == 1 {
            return false;
        }
        if self.p.kind == 2 {
            return true;
        }
        let range = if self.field() { self.range(x, y / 2 * 16, 16, self.s.rows() * 8) } else { self.range(x, y * 16, 16, self.s.rows() * 16) };
        !self.intra && (0..2).all(|i| !self.dirs[i] || (0..2).all(|k| (range[k][0]..=range[k][1]).contains(&self.last[i][0][k])))
    }

    fn skip(&mut self) {
        self.u.skipped += 1;
        if self.p.kind == 2 {
            self.last[0] = Default::default();
        }
    }

    fn macroblock(&mut self, x: usize, y: usize, scale: usize) {
        let blocks = [0, 6, 8, 12][self.s.chroma as usize];
        let quant = self.r.one_in(6);
        let intra = self.p.kind == 1 || self.r.one_in(8);
        let field = self.field();
        self.intra = intra;
        let rows = self.s.rows();
        if intra {
            match (self.p.kind, quant) {
                (1, false) => self.w.put(1, 1),
                (1, true) => self.w.put(1, 2),
                (_, false) => self.w.put(3, 5),
                (_, true) => self.w.put(1, 6),
            }
            self.dct_kind(field);
            if quant {
                self.w.put(1 + self.r.below(31) as u32, 5);
            }
            if self.p.concealment {
                self.u.concealment += 1;
                if field {
                    self.w.put(self.r.below(2) as u32, 1);
                }
                for k in 0..2 {
                    let v = self.pick(self.p.f[0][k], [-100, 100]);
                    self.motion(self.p.f[0][k], v, self.last[0][0][k]);
                    (self.last[0][0][k], self.last[0][1][k]) = (v, v);
                }
                self.w.put(1, 1);
            } else {
                self.last = Default::default();
            }
            for n in 0..blocks {
                self.dc(n > 3);
                self.coefs(true, scale);
            }
            return;
        }
        let coded = !self.r.one_in(4);
        let quant = quant && coded;
        if self.p.kind == 2 && coded && self.r.one_in(6) {
            self.w.put(1, if quant { 5 } else { 2 });
            self.dct_kind(field);
            self.last[0] = Default::default();
            self.dirs = [true, false];
        } else {
            self.dirs = if self.p.kind == 2 { [true, false] } else { [[true, false], [false, true], [true, true]][self.r.below(3)] };
            let code = match (self.p.kind, self.dirs, coded, quant) {
                (2, _, false, _) => (1, 3),
                (2, _, _, false) => (1, 1),
                (2, _, _, true) => (2, 5),
                (_, [true, true], false, _) => (2, 2),
                (_, [true, true], _, false) => (3, 2),
                (_, [true, true], _, true) => (2, 5),
                (_, [true, _], false, _) => (2, 4),
                (_, [true, _], _, false) => (3, 4),
                (_, [true, _], _, true) => (3, 6),
                (_, _, false, _) => (2, 3),
                (_, _, _, false) => (3, 3),
                (_, _, _, true) => (2, 6),
            };
            self.w.code(code);
            // Dual prime's other vectors, checked to stay inside.
            let dual = self.p.kind == 2 && !self.s.progressive && self.r.one_in(3);
            let (top, all) = if field { (y / 2 * 16, rows * 8) } else { (y * 8, rows * 8) };
            let h = if field { 16 } else { 8 };
            let range = self.range(x, top, h, all);
            let dual = (!self.p.frame_only && dual)
                .then(|| {
                    let mx = self.pick(self.p.f[0][0], range[0]);
                    let my = self.pick(self.p.f[0][1], range[1]);
                    let d = [self.r.below(3) as i32 - 1, self.r.below(3) as i32 - 1];
                    let part = |v: i32, m: i32| (v * m + (v > 0) as i32) >> 1;
                    let others: Vec<[i32; 2]> = if field {
                        vec![[part(mx, 1) + d[0], part(my, 1) + d[1] + if self.p.structure == TOP { -1 } else { 1 }]]
                    } else {
                        let m = if self.p.top_first { 1 } else { 3 };
                        vec![[part(mx, m) + d[0], part(my, m) + d[1] - 1], [part(mx, 4 - m) + d[0], part(my, 4 - m) + d[1] + 1]]
                    };
                    others.iter().all(|o| (0..2).all(|k| (range[k][0]..=range[k][1]).contains(&o[k]))).then_some((mx, my, d))
                })
                .flatten();
            let how = if dual.is_some() { 3 } else { 1 + self.r.below(2) };
            if !self.p.frame_only {
                self.w.put(how as u32, 2);
                if !field && coded {
                    self.interlaced();
                }
            }
            if quant {
                self.w.put(1 + self.r.below(31) as u32, 5);
            }
            for i in 0..2 {
                if !self.dirs[i] {
                    continue;
                }
                let f = self.p.f[i];
                if let Some((mx, my, d)) = dual {
                    self.u.dual += 1;
                    let shift = !field as u32;
                    for (k, v) in [mx, my].into_iter().enumerate() {
                        self.motion(f[k], v, if k == 1 { self.last[i][0][1] >> shift } else { self.last[i][0][0] });
                        match d[k] {
                            0 => self.w.put(0, 1),
                            d => self.w.put(if d > 0 { 2 } else { 3 }, 2),
                        }
                    }
                    self.last[i] = [[mx, my << shift]; 2];
                } else if self.p.frame_only || !field && how == 2 {
                    self.u.whole += 1;
                    let mut range = self.range(x, y * 16, 16, rows * 16);
                    if self.p.full[i] {
                        range = range.map(|r| r.map(|v| v / 2));
                    }
                    for k in 0..2 {
                        let v = self.pick(f[k], range[k]);
                        self.motion(f[k], v, self.last[i][0][k]);
                        (self.last[i][0][k], self.last[i][1][k]) = (v, v);
                    }
                } else if !field || how == 2 {
                    if field { self.u.halves += 1 } else { self.u.by_field += 1 }
                    for j in 0..2 {
                        self.w.put(self.r.below(2) as u32, 1);
                        let range = if field { self.range(x, y / 2 * 16 + j * 8, 8, rows * 8) } else { self.range(x, y * 8, 8, rows * 8) };
                        for k in 0..2 {
                            let v = self.pick(f[k], range[k]);
                            let by = (!field && k == 1) as u32;
                            self.motion(f[k], v, self.last[i][j][k] >> by);
                            self.last[i][j][k] = v << by;
                        }
                    }
                } else {
                    self.u.by_field += 1;
                    self.w.put(self.r.below(2) as u32, 1);
                    let range = self.range(x, y / 2 * 16, 16, rows * 8);
                    for k in 0..2 {
                        let v = self.pick(f[k], range[k]);
                        self.motion(f[k], v, self.last[i][0][k]);
                        (self.last[i][0][k], self.last[i][1][k]) = (v, v);
                    }
                }
            }
            return self.residue(coded, blocks, scale);
        }
        if quant {
            self.w.put(1 + self.r.below(31) as u32, 5);
        }
        self.residue(coded, blocks, scale);
    }

    fn dct_kind(&mut self, field: bool) {
        if !field && !self.p.frame_only {
            self.interlaced();
        }
    }

    fn interlaced(&mut self) {
        let on = self.r.one_in(2);
        self.u.interlaced_dct += on as usize;
        self.w.put(on as u32, 1);
    }

    fn residue(&mut self, coded: bool, blocks: usize, scale: usize) {
        if !coded {
            return;
        }
        let pattern = 1 + self.r.below(63);
        self.w.code(tables::PATTERN[pattern]);
        let more = self.r.below(1 << (blocks - 6));
        self.w.put(more as u32, blocks as u32 - 6);
        let all = pattern << (blocks - 6) | more;
        for n in 0..blocks {
            if all >> (blocks - 1 - n) & 1 == 1 {
                self.coefs(false, scale);
            }
        }
    }
}

/// The slices of a frame or field.
fn slices(w: &mut Writer, r: &mut Rng, u: &mut Used, s: &Stream, p: Pic) {
    let (mbw, rows, by) = (s.w.div_ceil(16), s.rows(), if p.structure == FRAME { 1 } else { 2 });
    let (mut x, mut y) = (0, (p.structure == BOTTOM) as usize);
    let scale = [1, 8, 64][r.below(3)];
    while y < rows {
        w.unit(1 + (y / by) as u32);
        w.put(1 + r.below(if scale == 1 { 31 } else { 8 }) as u32, 5);
        if r.one_in(8) {
            w.put(0x1FF, 9);
        }
        w.put(0, 1);
        let mut m = Mbs { w, r, u, s: *s, p, mbw, last: Default::default(), dirs: [true, false], intra: false };
        let mut step = x;
        let mut first = true;
        loop {
            let last = x + 1 == mbw && (y + by >= rows || s.mpeg2);
            // The first and the last of a slice are never skipped.
            if !first && !last && m.r.one_in(4) && m.may_skip(x, y) {
                m.skip();
                step += 1;
            } else {
                while step > 32 {
                    m.w.code(tables::STEP[33]);
                    step -= 33;
                }
                if !s.mpeg2 && m.r.one_in(20) {
                    m.w.code(tables::STEP[34]);
                }
                m.w.code(tables::STEP[step]);
                step = 0;
                m.macroblock(x, y, scale);
                first = false;
            }
            x += 1;
            if x == mbw {
                (x, y) = (0, y + by);
            }
            if step == 0 && (last || m.r.one_in(40) || x == 0 && m.r.one_in(2)) {
                break;
            }
            if x == 0 {
                m.u.across_rows += 1;
            }
        }
    }
    while !w.0.len().is_multiple_of(8) {
        w.0.push(false);
    }
}

/// A random stream's packets.
fn stream(r: &mut Rng, u: &mut Used) -> (Stream, Vec<Vec<u8>>) {
    let s = Stream::new(r);
    let low_delay = s.mpeg2 && r.one_in(8);
    u.mpeg1 += !s.mpeg2 as usize;
    u.chroma[s.chroma as usize - 1] += 1;
    let mut packets = Vec::new();
    let mut since = 0;
    for i in 0..6 + r.below(8) {
        let mut w = Writer::default();
        since += 1;
        let kind = if i == 0 || r.one_in(8) { 1 } else if since < 2 || low_delay || r.one_in(2) { 2 } else { 3 };
        if kind == 1 {
            since = 0;
            s.header(&mut w, r, low_delay);
            if r.one_in(2) {
                w.unit(0xB8);
                w.put(0, 25);
                w.put(r.below(2) as u32, 1);
                w.put(0, 6);
            }
            if r.one_in(4) {
                w.unit(0xB2);
                w.put(r.next() | 0x01010101, 32);
            }
        }
        u.kinds[kind as usize - 1] += 1;
        if s.progressive || r.one_in(2) {
            u.frames += 1;
            let p = Pic::header(&mut w, r, &s, kind, FRAME);
            slices(&mut w, r, u, &s, p);
        } else {
            u.fields += 1;
            let first = if r.one_in(2) { TOP } else { BOTTOM };
            let p = Pic::header(&mut w, r, &s, kind, first);
            slices(&mut w, r, u, &s, p);
            if r.one_in(2) {
                packets.push(std::mem::take(&mut w).bytes());
            }
            let kind = if kind == 1 && r.one_in(2) { 2 } else { kind };
            let p = Pic::header(&mut w, r, &s, kind, 3 - first);
            slices(&mut w, r, u, &s, p);
        }
        packets.push(w.bytes());
    }
    (s, packets)
}

fn mkv(ff: &RefFfmpeg, name: &str, s: &Stream, header: &[u8], packets: &[Vec<u8>]) -> String {
    matroska(ff, name, if s.mpeg2 { "V_MPEG2" } else { "V_MPEG1" }, [s.w, s.h], header, packets)
}

/// The packets in Matroska, as plain as it gets (our writer takes no MPEG).
pub(crate) fn matroska(ff: &RefFfmpeg, name: &str, codec: &str, [w, h]: [usize; 2], header: &[u8], packets: &[Vec<u8>]) -> String {
    let el = |id: u32, data: &[u8]| {
        let id: Vec<u8> = id.to_be_bytes().into_iter().skip_while(|b| *b == 0).collect();
        [&id[..], &(data.len() as u32 | 0x10000000).to_be_bytes(), data].concat()
    };
    let n = |id, v: usize| el(id, &(v as u32).to_be_bytes());
    let video = el(0xE0, &[n(0xB0, w), n(0xBA, h)].concat());
    let id = el(0x86, codec.as_bytes());
    let mut track = [n(0xD7, 1), n(0x73C5, 1), n(0x83, 1), id, video].concat();
    if !header.is_empty() {
        track.extend(el(0x63A2, header));
    }
    let mut out = el(0x1A45DFA3, &[n(0x4286, 1), n(0x42F7, 1), n(0x42F2, 4), n(0x42F3, 8), el(0x4282, b"matroska"), n(0x4287, 4), n(0x4285, 2)].concat());
    let mut segment = [el(0x1549A966, &n(0x2AD7B1, 1000000)), el(0x1654AE6B, &el(0xAE, &track))].concat();
    for (i, data) in packets.iter().enumerate() {
        segment.extend(el(0x1F43B675, &[n(0xE7, i * 40), el(0xA3, &[&[0x81, 0, 0, 0x80], &data[..]].concat())].concat()));
    }
    out.extend(el(0x18538067, &segment));
    ff.file(name, &out)
}

/// Our pictures of a file, each with whether FFmpeg's depends on what its memory held.
fn decode(path: &str) -> Vec<(Vec<u8>, bool)> {
    let mut demux = Demuxer::open(path.as_ref()).unwrap().unwrap();
    let t = demux.tracks()[0].clone();
    decode_all(crate::remux::codec_name(&t) == "mpeg2video", &t.extradata, || demux.next().unwrap().map(|p| p.0.data))
}

/// The pictures of `packets`, and whether FFmpeg's memory decides on some of their samples.
fn decode_all(mpeg2: bool, header: &[u8], mut packets: impl FnMut() -> Option<Vec<u8>>) -> Vec<(Vec<u8>, bool)> {
    let mut d = Decoder::new(mpeg2, header);
    let mut all = Vec::new();
    let mut id = 0;
    let keep = |d: &Decoder, p: Option<captare_codecs::Picture>, all: &mut Vec<_>| {
        if let Some(p) = p {
            let unsure = d.pics.iter().any(|q| q.id == p.id && !q.dummy && q.unsure);
            all.push((p.planes.concat(), unsure));
        }
    };
    while let Some(p) = packets() {
        id += 1;
        let p = d.decode(&p, id);
        keep(&d, p, &mut all);
    }
    let p = d.finish();
    keep(&d, p, &mut all);
    all
}

/// Compares a file with FFmpeg; what differs.
fn compare(path: &str, u: &mut Used) -> Result<(), String> {
    let ours = decode(path);
    let exe = std::env::var_os("CAPTARE_REF_FFMPEG").unwrap_or_else(|| "ffmpeg".into());
    // (The decoder is named, as it else is guessed from the first packets, damaged or not.
    // MPEG-1 and MPEG-2 place chroma differently: when damage turns one into the other, the
    // program would move it.)
    let codec = crate::remux::codec_name(&Demuxer::open(path.as_ref()).unwrap().unwrap().tracks()[0]);
    let args = ["-v", "quiet", "-nostdin", "-cpuflags", "0", "-threads", "1", "-c:v", codec, "-i", path, "-map", "0:v", "-vf", "setparams=chroma_location=left", "-fps_mode", "passthrough", "-f", "rawvideo", "-"];
    let theirs = std::process::Command::new(&exe).args(args).output().expect("run ffmpeg").stdout;
    let Some(size) = ours.first().map(|p| p.0.len()) else {
        return if theirs.is_empty() { Ok(()) } else { Err(format!("{path}: nothing, FFmpeg gives {} bytes", theirs.len())) };
    };
    if std::env::var_os("CAPTARE_TEST_KEEP").is_some() {
        std::fs::write(format!("{path}.ours"), ours.iter().map(|p| &p.0[..]).collect::<Vec<_>>().concat()).unwrap();
    }
    if ours.iter().any(|p| p.0.len() != size) {
        // The ffmpeg program scales those that come later.
        u.resized += 1;
        return Ok(());
    }
    if ours.len() * size != theirs.len() {
        return Err(format!("{path}: {} pictures for {}", ours.len(), theirs.len() as f64 / size as f64));
    }
    for (i, ((a, unsure), b)) in ours.iter().zip(theirs.chunks(size)).enumerate() {
        if *unsure {
            u.unsure += 1;
        } else if a != b {
            let n = a.iter().zip(b).filter(|(a, b)| a != b).count();
            let at = a.iter().zip(b).position(|(a, b)| a != b);
            return Err(format!("{path}: picture {i} of {} differs in {n} of {size}, first at {at:?}", ours.len()));
        } else {
            u.same += 1;
        }
    }
    Ok(())
}

pub(crate) fn rounds() -> usize {
    std::env::var("CAPTARE_TEST_ROUNDS").ok().and_then(|r| r.parse().ok()).unwrap_or(1)
}

pub(crate) fn seed() -> u64 {
    std::env::var("CAPTARE_TEST_SEED").ok().and_then(|s| s.parse().ok()).unwrap_or(1u64).wrapping_mul(0x9E3779B97F4A7C15)
}

fn finish(ff: &RefFfmpeg, files: usize, u: &Used, failed: &[String]) {
    eprintln!("{files} files, {u:?}");
    if let Some(keep) = std::env::var_os("CAPTARE_TEST_KEEP") {
        for f in std::fs::read_dir(ff.dir.path()).unwrap().flatten() {
            let _ = std::fs::copy(f.path(), std::path::Path::new(&keep).join(f.file_name()));
        }
    }
    assert!(failed.is_empty(), "{} differ:\n{}", failed.len(), failed.join("\n"));
}

#[test]
fn made_streams_like_ffmpeg() {
    let Some(ff) = reftool::ffmpeg() else { return };
    let mut r = Rng(seed());
    let mut u = Used::default();
    let mut failed = Vec::new();
    let files = 80 * rounds();
    for i in 0..files {
        let (s, packets) = stream(&mut r, &mut u);
        let f = mkv(&ff, &format!("{i}.mkv"), &s, &[], &packets);
        if let Err(e) = compare(&f, &mut u) {
            failed.push(format!("{e} (MPEG-2 {}, {}x{}, chroma {}, progressive {})", s.mpeg2, s.w, s.h, s.chroma, s.progressive));
        }
    }
    finish(&ff, files, &u, &failed);
    // (Now and then a vector made here leaves the picture.)
    assert!(u.unsure <= u.same / 1000 && u.halves > 100 && u.dual > 100 && u.across_rows > 10, "{u:?}");
}

/// Files of FFmpeg's encoders.
fn encoded(ff: &RefFfmpeg) -> Vec<String> {
    let kinds: &[(&str, &str)] = &[
        ("mpeg1video", ""),
        ("mpeg1video", "-bf 3 -q:v 2"),
        ("mpeg2video", "-bf 2 -q:v 3"),
        ("mpeg2video", "-flags +ildct+ilme -bf 2 -q:v 4"),
        ("mpeg2video", "-flags +ildct+ilme -alternate_scan 1 -non_linear_quant 1 -qmax 28 -intra_vlc 1 -q:v 2"),
        ("mpeg2video", "-pix_fmt yuv422p -bf 2 -dc 10 -q:v 2 -flags +ildct+ilme"),
        ("mpeg2video", "-dc 10 -intra_vlc 1 -g 1 -q:v 1 -qmin 1"),
        ("mpeg2video", "-flags +cgop -bf 2 -sc_threshold 1000000000 -q:v 12"),
        ("mpeg2video", "-b:v 300k -maxrate 300k -bufsize 200k -g 250 -bf 1"),
        ("mpeg2video", "-ps 200 -q:v 6 -mbd 2 -trellis 1"),
        ("mpeg2video", "-flags +low_delay -q:v 5"),
    ];
    let mut all = Vec::new();
    for (i, (codec, more)) in kinds.iter().enumerate() {
        let size = ["352x288", "720x480", "1920x1080", "177x99"][i % 4];
        let f = ff.path(&format!("e{i}.mkv"));
        let src = format!("testsrc2=s={size}:r=25:d=1.2,noise=alls=12:allf=t,setfield=tff,format=yuv420p");
        let mut args = vec!["-f", "lavfi", "-i", &src, "-c:v", codec, "-strict", "-1"];
        args.extend(more.split_whitespace());
        args.push(&f);
        ff.run(&args);
        all.push(f);
    }
    all
}

#[test]
fn encoded_like_ffmpeg() {
    let Some(ff) = reftool::ffmpeg() else { return };
    let mut u = Used::default();
    let files = encoded(&ff);
    let failed: Vec<String> = files.iter().filter_map(|f| compare(f, &mut u).err()).collect();
    finish(&ff, files.len(), &u, &failed);
    assert!(u.unsure == 0 && u.same > 250, "{u:?}");
}

pub(crate) fn damage(r: &mut Rng, packets: &mut Vec<Vec<u8>>) {
    for p in packets.iter_mut() {
        if r.one_in(3) {
            for _ in 0..1 + r.below(3) {
                let k = r.below(p.len());
                p[k] = r.next() as u8;
            }
            if r.one_in(4) {
                p.truncate(1 + r.below(p.len()));
            }
            if r.one_in(6) {
                let (a, b) = (r.below(p.len()), r.below(p.len()));
                p.drain(a.min(b)..a.max(b));
            }
        }
    }
    if r.one_in(4) && packets.len() > 2 {
        packets.remove(r.below(packets.len() - 1));
    }
    packets.retain(|p| !p.is_empty());
    // No display extension may come up: the ffmpeg program then scales, or ends.
    for p in packets.iter_mut() {
        for i in 4..p.len() {
            if p[i - 4..i] == [0, 0, 1, 0xB5] && p[i] >> 4 == 2 {
                p[i] ^= 0x60;
            }
        }
    }
}

/// Broken packets give what FFmpeg gives for them, its concealment too.
#[test]
fn damage_like_ffmpeg() {
    let Some(ff) = reftool::ffmpeg() else { return };
    let mut r = Rng(seed() ^ 0x2545F4914F6CDD1D);
    let mut u = Used::default();
    let mut failed = Vec::new();
    let files = 120 * rounds();
    for i in 0..files {
        let (s, mut packets) = stream(&mut r, &mut Used::default());
        // (Kept whole apart from the packets: else FFmpeg takes the first good one it finds.)
        let header = packets[0][..packets[0].windows(4).position(|w| w == [0, 0, 1, 0]).unwrap()].to_vec();
        damage(&mut r, &mut packets);
        let f = mkv(&ff, &format!("d{i}.mkv"), &s, &header, &packets);
        if let Err(e) = compare(&f, &mut u) {
            failed.push(format!("{e} (MPEG-2 {}, {}x{}, chroma {}, progressive {})", s.mpeg2, s.w, s.h, s.chroma, s.progressive));
        }
    }
    finish(&ff, files, &u, &failed);
}

/// A file in one of MPEG's own containers: how many pictures, or what differs.
fn compare_stream(ff: &RefFfmpeg, f: &str, codec: &str) -> Result<usize, String> {
    let args = ["-v", "quiet", "-cpuflags", "0", "-c:v", codec, "-i", f, "-map", "0:v", "-vf", "setparams=chroma_location=left", "-fps_mode", "passthrough"];
    let theirs = ff.run(&[&args[..], &["-f", "rawvideo", "-"]].concat());
    let crc = ff.run(&[&args[..], &["-enc_time_base", "1:90000", "-f", "framecrc", "-"]].concat());
    let times: Vec<f64> = String::from_utf8_lossy(&crc).lines().filter_map(|l| l.strip_prefix("0,")).map(|l| l.split(',').nth(1).unwrap().trim().parse::<f64>().unwrap() / 90000.0).collect();
    let (mut data, mut at) = (Vec::new(), Vec::new());
    let mut v = match crate::soft::SoftPictures::open(f.as_ref()) {
        Ok(Some(v)) => v,
        Ok(None) => return Err(format!("{f}: not read")),
        Err(e) => return Err(format!("{f}: {e:#}")),
    };
    while let Some(p) = v.next().unwrap() {
        let crate::decode::Pixels::Planes(q) = p.pixels else { panic!("not decoded here") };
        data.extend(q.planes.concat());
        at.push(p.time);
    }
    if std::env::var_os("CAPTARE_TEST_KEEP").is_some() {
        std::fs::write(format!("{f}.ours"), &data).unwrap();
    }
    let mut v = crate::demux::mpeg_video::MpegVideo::open(f.as_ref()).unwrap().unwrap();
    let unsure = decode_all(v.codec == "mpeg2video", &[], || v.next().unwrap().map(|p| p.0));
    let size = (data.len() / at.len().max(1)).max(1);
    let wrong = data.chunks(size).zip(theirs.chunks(size)).zip(&unsure).position(|((a, b), u)| a != b && !u.1);
    // (Files made out of an odd order of pictures have times that go back; the program that writes
    // FFmpeg's down then changes them.)
    let timed = at.iter().zip(&times).all(|(a, b)| (a - b).abs() < 1.2e-5) || at.windows(2).any(|w| w[0] >= w[1]);
    if wrong.is_some() || data.len() != theirs.len() || at.len() != times.len() || !timed {
        return Err(format!("{f}: {} pictures, not {}, the first that differs {wrong:?}, at {at:.5?}, not {times:.5?}", at.len(), times.len()));
    }
    Ok(at.len())
}

/// The streams made here in MPEG's own containers, which cut them anywhere and time only some of
/// the pictures: FFmpeg's pictures at FFmpeg's times, field pictures too.
#[test]
fn made_streams_in_mpegs_containers() {
    let Some(ff) = reftool::ffmpeg() else { return };
    let mut r = Rng(seed() ^ 0x77);
    let mut failed = Vec::new();
    let (files, mut pictures) = (30 * rounds(), 0);
    for i in 0..files {
        let (s, packets) = stream(&mut r, &mut Used::default());
        let raw = ff.file(&format!("{i}.m2v"), &packets.concat());
        let f = ff.path(&format!("{i}.{}", ["ts", "mpg", "vob", "m2ts"][i % 4]));
        ff.run(&["-v", "error", "-fflags", "+genpts", "-r", "25", "-f", "mpegvideo", "-i", &raw, "-c", "copy", &f]);
        match compare_stream(&ff, &f, if s.mpeg2 { "mpeg2video" } else { "mpeg1video" }) {
            Ok(n) => pictures += n,
            Err(e) => failed.push(e),
        }
    }
    eprintln!("{pictures} pictures");
    finish(&ff, files as _, &Used::default(), &failed);
    assert!(pictures > 100);
}

/// Anything at all as packets: no panic.
#[test]
fn anything_is_harmless() {
    let mut r = Rng(seed() ^ 77);
    let mut shown = 0;
    for _ in 0..300 * rounds() {
        let (s, mut packets) = stream(&mut r, &mut Used::default());
        for _ in 0..1 + r.below(4) {
            damage(&mut r, &mut packets);
        }
        let header = if r.one_in(2) { packets[0].clone() } else { Vec::new() };
        let mut d = Decoder::new(s.mpeg2, &header);
        for (i, p) in packets.iter().enumerate() {
            if r.one_in(10) {
                d.flush();
            }
            shown += d.decode(p, i as i64).is_some() as usize;
        }
        d.finish();
    }
    eprintln!("{shown} pictures");
    assert!(shown > 500);
}

#[test]
#[ignore = "by hand: compares the files in CAPTARE_TEST_FILE"]
fn files_like_ffmpeg() {
    let list = std::env::var("CAPTARE_TEST_FILE").unwrap();
    let mut u = Used::default();
    for f in list.split(';') {
        if f.ends_with(".mkv") {
            eprintln!("{f}: {:?}", compare(f, &mut u));
        } else if let Some(ff) = reftool::ffmpeg() {
            eprintln!("{f}: {:?}", compare_stream(&ff, f, "mpeg2video"));
        }
    }
    eprintln!("{u:?}");
}
