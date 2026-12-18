//! MPEG-1 and MPEG-2 video. Rust port of FFmpeg (LGPL-2.1-or-later), see NOTICE: `mpeg12dec.c`,
//! `mpeg12.c`, and the parts of `mpegvideo_dec.c` and `mpegvideo_motion.c` it uses.
//!
//! Where FFmpeg leaves whatever its memory held (a vector pointing outside the picture, slices
//! missing from a field) this takes the nearest samples or the picture before instead.

pub(crate) mod conceal;
pub(crate) mod pixels;
pub(crate) mod tables;
#[cfg(all(test, feature = "worker"))]
pub(crate) mod tests;

use std::sync::OnceLock;

use pixels::Block;

/// Something in the stream is wrong; what was being read is given up.
#[derive(Debug)]
pub(crate) struct Bad;

pub(crate) type Res<T> = Result<T, Bad>;

const I: u8 = 1;
const P: u8 = 2;
const B: u8 = 3;

const TOP: u8 = 1;
const BOTTOM: u8 = 2;
const FRAME: u8 = 3;

/// Bits of a packet, high ones first. Beyond its end there are zeros.
#[derive(Clone)]
pub(crate) struct Bits<'a> {
    pub d: &'a [u8],
    pub pos: usize,
}

impl<'a> Bits<'a> {
    pub fn new(d: &'a [u8]) -> Bits<'a> {
        Bits { d, pos: 0 }
    }

    /// The next bits in the high ones of a word, at least 57 of them.
    #[inline(always)]
    fn word(&self) -> u64 {
        let at = self.pos >> 3;
        let w = match self.d.get(at..at + 8) {
            Some(b) => u64::from_be_bytes(b.try_into().unwrap()),
            None => self.last_word(at),
        };
        w << (self.pos & 7)
    }

    #[cold]
    fn last_word(&self, at: usize) -> u64 {
        let mut b = [0; 8];
        let rest = self.d.get(at..).unwrap_or_default();
        b[..rest.len().min(8)].copy_from_slice(&rest[..rest.len().min(8)]);
        u64::from_be_bytes(b)
    }

    /// The next `n` bits (1 to 32), not taken.
    #[inline(always)]
    pub fn show(&self, n: usize) -> u32 {
        (self.word() >> (64 - n)) as u32
    }

    #[inline(always)]
    pub fn get(&mut self, n: usize) -> u32 {
        let v = self.show(n);
        self.pos += n;
        v
    }

    #[inline(always)]
    pub fn bit(&mut self) -> bool {
        self.get(1) == 1
    }

    pub fn left(&self) -> isize {
        self.d.len() as isize * 8 - self.pos as isize
    }
}

/// An entry of a code table: the symbol and its length; a negative length leads to the table at
/// the symbol, which so many more bits index. Length 0: no such code.
#[derive(Clone, Copy)]
struct Entry {
    sym: i16,
    len: i8,
}

pub(crate) struct Vlc {
    bits: usize,
    t: Vec<Entry>,
}

impl Vlc {
    pub fn new(bits: usize, codes: &[(u16, u8)], sym: impl Fn(usize) -> i16) -> Vlc {
        let mut t = vec![Entry { sym: -1, len: 0 }; 1 << bits];
        for (i, &(code, len)) in codes.iter().enumerate() {
            let (code, len) = (code as usize, len as usize);
            let (at, room, len) = if len <= bits {
                (code << (bits - len), bits - len, len)
            } else {
                let prefix = code >> (len - bits);
                if t[prefix].len == 0 {
                    let more = codes.iter().filter(|c| c.1 as usize > bits && c.0 as usize >> (c.1 as usize - bits) == prefix).map(|c| c.1 as usize - bits).max().unwrap();
                    t[prefix] = Entry { sym: t.len() as i16, len: -(more as i8) };
                    t.resize(t.len() + (1 << more), Entry { sym: -1, len: 0 });
                }
                let (sub, more, rest) = (t[prefix].sym as usize, -t[prefix].len as usize, len - bits);
                (sub + ((code & ((1 << rest) - 1)) << (more - rest)), more - rest, rest)
            };
            t[at..at + (1 << room)].fill(Entry { sym: sym(i), len: len as i8 });
        }
        Vlc { bits, t }
    }

    /// Below 0 when there is no such code.
    #[inline(always)]
    pub fn get(&self, g: &mut Bits) -> i32 {
        let w = g.word();
        let mut e = self.t[(w >> (64 - self.bits)) as usize];
        if e.len < 0 {
            g.pos += self.bits;
            e = self.t[e.sym as usize + ((w << self.bits) >> (64 + e.len as i32)) as usize];
        }
        g.pos += e.len as usize;
        e.sym as i32
    }
}

/// A code of coefficients: zeros before it and 1 more, its level, its length. Levels 0 and
/// `END` are the escape and the end of the block; a run of 65 there is no code.
#[derive(Clone, Copy)]
struct Coef {
    level: i16,
    len: i8,
    run: u8,
}

const END: i16 = 127;
const COEF_BITS: usize = 9;

struct Coefs(Vec<Coef>);

impl Coefs {
    fn new(codes: &[(u16, u8)]) -> Coefs {
        let n = tables::RUN.len();
        Coefs(
            (Vlc::new(COEF_BITS, codes, |i| i as i16).t.iter())
                .map(|e| match (e.len, e.sym as usize) {
                    (0, _) => Coef { level: 64, len: 0, run: 65 },
                    (len @ ..0, _) => Coef { level: e.sym, len, run: 0 },
                    (len, s) if s == n => Coef { level: 0, len, run: 65 },
                    (len, s) if s == n + 1 => Coef { level: END, len, run: 0 },
                    (len, s) => Coef { level: tables::LEVEL[s] as i16, len, run: tables::RUN[s] + 1 },
                })
                .collect(),
        )
    }

    /// Level, run and length of the code at the start of `w`.
    #[inline(always)]
    fn get(&self, w: u64) -> (i32, usize, usize) {
        let e = self.0[(w >> (64 - COEF_BITS)) as usize];
        if e.len >= 0 {
            return (e.level as i32, e.run as usize, e.len as usize);
        }
        let e = self.0[e.level as usize + ((w << COEF_BITS) >> (64 + e.len as i32)) as usize];
        (e.level as i32, e.run as usize, COEF_BITS + e.len as usize)
    }
}

/// What a macroblock's type says.
mod kind {
    pub const INTRA: i16 = 1;
    pub const FORWARD: i16 = 2;
    pub const BACKWARD: i16 = 4;
    pub const CODED: i16 = 8;
    pub const QUANT: i16 = 16;
    pub const ZERO: i16 = 32;
}

struct Codes {
    dc: [Vlc; 2],
    motion: Vlc,
    step: Vlc,
    pattern: Vlc,
    /// Of P and B pictures.
    kinds: [Vlc; 2],
    coefs: [Coefs; 2],
}

fn codes() -> &'static Codes {
    static CODES: OnceLock<Codes> = OnceLock::new();
    CODES.get_or_init(|| {
        use kind::*;
        let plain = |i: usize| i as i16;
        let p = [INTRA, FORWARD | CODED | ZERO, FORWARD, FORWARD | CODED, QUANT | INTRA, QUANT | FORWARD | CODED | ZERO, QUANT | FORWARD | CODED];
        let both = FORWARD | BACKWARD;
        let b = [
            INTRA,
            BACKWARD,
            BACKWARD | CODED,
            FORWARD,
            FORWARD | CODED,
            both,
            both | CODED,
            QUANT | INTRA,
            QUANT | BACKWARD | CODED,
            QUANT | FORWARD | CODED,
            QUANT | both | CODED,
        ];
        Codes {
            dc: [Vlc::new(9, &tables::DC_LUMA, plain), Vlc::new(9, &tables::DC_CHROMA, plain)],
            motion: Vlc::new(8, &tables::MOTION, plain),
            step: Vlc::new(9, &tables::STEP, plain),
            pattern: Vlc::new(9, &tables::PATTERN, plain),
            kinds: [
                Vlc::new(6, &[(3, 5), (1, 2), (1, 3), (1, 1), (1, 6), (1, 5), (2, 5)], |i| p[i]),
                Vlc::new(6, &[(3, 5), (2, 3), (3, 3), (2, 4), (3, 4), (2, 2), (3, 2), (1, 6), (2, 6), (3, 6), (2, 5)], |i| b[i]),
            ],
            coefs: [Coefs::new(&tables::COEFS_1), Coefs::new(&tables::COEFS_2)],
        }
    })
}

pub(crate) type Planes = [Vec<u8>; 3];

#[derive(Default)]
struct Pic {
    planes: Planes,
    id: i64,
    kind: u8,
    /// Made up for a picture the stream lacks.
    dummy: bool,
    /// Parts of it are not what FFmpeg shows, which are whatever its memory held.
    unsure: bool,
    /// Made of two fields taken one after the other: whether the top one came first.
    interlaced: Option<bool>,
}

/// The sizes everything is laid out by.
#[derive(Clone, Copy, Default)]
pub(crate) struct Layout {
    pub width: usize,
    pub height: usize,
    /// In macroblocks.
    pub mbw: usize,
    pub mbh: usize,
    /// How many times chroma is halved across and down.
    pub hs: usize,
    pub vs: usize,
    pub stride: [usize; 3],
    pub len: [usize; 3],
}

/// What the headers say.
#[derive(Clone, Copy, Default)]
struct Head {
    mpeg2: bool,
    width: usize,
    height: usize,
    /// 1: 4:2:0, 2: 4:2:2, 3: 4:4:4.
    chroma: u8,
    /// The profile and level.
    level: (u32, u32),
    progressive_sequence: bool,
    low_delay: bool,
    kind: u8,
    full_pel: [bool; 2],
    f_code: [[u32; 2]; 2],
    dc_precision: u32,
    structure: u8,
    top_first: bool,
    frame_pred_frame_dct: bool,
    concealment_vectors: bool,
    non_linear_qscale: bool,
    intra_vlc: bool,
    alternate: bool,
    progressive_frame: bool,
    /// Whether the field read is the first of its frame.
    first_field: bool,
}

/// What vectors a macroblock has.
#[derive(Clone, Copy, PartialEq)]
enum Vectors {
    Whole,
    Field,
    Halves,
    DualPrime,
}

/// The macroblock being read.
struct Mb {
    x: usize,
    y: usize,
    qscale: i32,
    interlaced_dct: bool,
    intra: bool,
    skipped: bool,
    /// Whether it is predicted from the picture before and the one after.
    dirs: [bool; 2],
    vectors: Vectors,
    mv: [[[i32; 2]; 4]; 2],
    last_mv: [[[i32; 2]; 2]; 2],
    field_select: [[bool; 2]; 2],
    last_dc: [i32; 3],
    blocks: [Block; 12],
    /// Which blocks have coefficients.
    coded: [bool; 12],
}

/// The quantizer matrices: intra and the rest, of luma and of chroma.
type Matrices = [[[u16; 64]; 2]; 2];

/// Sign-extends the low `bits`.
pub(crate) fn extend(v: i32, bits: u32) -> i32 {
    v.wrapping_shl(32 - bits) >> (32 - bits)
}

fn motion_vector(g: &mut Bits, f_code: u32, pred: i32) -> i32 {
    let code = codes().motion.get(g);
    match code {
        0 => return pred,
        ..0 => return 0xffff,
        _ => {}
    }
    let negative = g.bit();
    let shift = f_code as usize - 1;
    let mut v = code;
    if shift > 0 {
        v = (((v - 1) << shift) | g.get(shift) as i32) + 1;
    }
    extend((if negative { -v } else { v }).wrapping_add(pred), 5 + shift as u32)
}

/// The signed DC difference of a block of luma (0) or chroma.
#[inline]
fn dc_difference(g: &mut Bits, chroma: usize) -> i32 {
    match codes().dc[chroma].get(g) {
        0 => 0,
        n => {
            let v = g.get(n as usize) as i32;
            if v >> (n - 1) == 1 { v } else { v - ((1 << n) - 1) }
        }
    }
}

/// The next `n` bits at `at` of a word, and the same with a sign.
#[inline(always)]
fn field(w: u64, at: usize, n: usize) -> i32 {
    ((w << at) >> (64 - n)) as i32
}

#[inline(always)]
fn signed(w: u64, at: usize, n: usize) -> i32 {
    (((w << at) as i64) >> (64 - n)) as i32
}

/// The level and run of MPEG-1's escape, whose six bits are taken, and its length.
#[inline(always)]
fn escape_1(w: u64, n: usize) -> (i32, usize, usize) {
    let run = field(w, n, 6) as usize + 1;
    match signed(w, n + 6, 8) {
        -128 => (field(w, n + 14, 8) - 256, run, n + 22),
        0 => (field(w, n + 14, 8), run, n + 22),
        level => (level, run, n + 14),
    }
}

#[inline(always)]
fn escape_2(w: u64, n: usize) -> (i32, usize, usize) {
    (signed(w, n + 6, 12), field(w, n, 6) as usize + 1, n + 18)
}

/// The next coefficient: its level with its sign, its run and its length, as read from `w`.
#[inline(always)]
fn coefficient<const MPEG2: bool>(t: &Coefs, w: u64) -> (i32, usize, usize) {
    let (level, run, n) = t.get(w);
    if level != 0 {
        let s = -field(w, n, 1);
        ((level ^ s) - s, run, n + 1)
    } else if MPEG2 {
        escape_2(w, n)
    } else {
        escape_1(w, n)
    }
}

/// Whether the two bits that end a block come next.
#[inline(always)]
fn ends(w: u64) -> bool {
    w >> 62 == 2
}

impl Mb {
    fn new() -> Mb {
        Mb {
            x: 0,
            y: 0,
            qscale: 0,
            interlaced_dct: false,
            intra: false,
            skipped: false,
            dirs: [false; 2],
            vectors: Vectors::Whole,
            mv: [[[0; 2]; 4]; 2],
            last_mv: [[[0; 2]; 2]; 2],
            field_select: [[false; 2]; 2],
            last_dc: [0; 3],
            blocks: [[0; 64]; 12],
            coded: [false; 12],
        }
    }

    fn intra_block_1(&mut self, g: &mut Bits, n: usize, q: &[u16; 64], scan: &[u8; 64]) -> Res<()> {
        let part = n.saturating_sub(3);
        self.last_dc[part] = self.last_dc[part].wrapping_add(dc_difference(g, (part > 0) as usize));
        let b = &mut self.blocks[n];
        b[0] = self.last_dc[part].wrapping_mul(q[0] as i32) as i16;
        let mut i = 0;
        loop {
            let w = g.word();
            if ends(w) {
                g.pos += 2;
                return Ok(());
            }
            let (level, run, len) = coefficient::<false>(&codes().coefs[0], w);
            i += run;
            if i > 63 {
                return Err(Bad);
            }
            g.pos += len;
            let j = scan[i] as usize;
            let v = (((level.abs() * self.qscale * q[j] as i32) >> 4) - 1) | 1;
            b[j] = (if level < 0 { -v } else { v }) as i16;
        }
    }

    fn intra_block_2(&mut self, g: &mut Bits, n: usize, h: &Head, q: &[u16; 64], scan: &[u8; 64]) -> Res<()> {
        let part = if n < 4 { 0 } else { (n & 1) + 1 };
        self.last_dc[part] = self.last_dc[part].wrapping_add(dc_difference(g, (part > 0) as usize));
        let b = &mut self.blocks[n];
        b[0] = self.last_dc[part].wrapping_mul(1 << (3 - h.dc_precision)) as i16;
        let mut mismatch = b[0] as i32 ^ 1;
        let t = &codes().coefs[h.intra_vlc as usize];
        let mut i = 0;
        loop {
            let w = g.word();
            let (level, run, len) = t.get(w);
            if level == END as i32 {
                g.pos += len;
                break;
            }
            let (level, run, len) = if level != 0 {
                let s = -field(w, len, 1);
                ((level ^ s) - s, run, len + 1)
            } else {
                escape_2(w, len)
            };
            i += run;
            if i > 63 {
                return Err(Bad);
            }
            g.pos += len;
            let j = scan[i] as usize;
            let v = (level.abs() * self.qscale * q[j] as i32) >> 4;
            let v = if level < 0 { -v } else { v };
            mismatch ^= v;
            b[j] = v as i16;
        }
        b[63] ^= (mismatch & 1) as i16;
        Ok(())
    }

    fn inter_block<const MPEG2: bool>(&mut self, g: &mut Bits, n: usize, q: &[u16; 64], scan: &[u8; 64]) -> Res<()> {
        let b = &mut self.blocks[n];
        let t = &codes().coefs[0];
        let mut mismatch = 1;
        let mut i = usize::MAX;
        let mut w = g.word();
        let mut first = w >> 63 == 1;
        loop {
            let (level, run, len) = if first { (if field(w, 1, 1) == 1 { -1 } else { 1 }, 1, 2) } else { coefficient::<MPEG2>(t, w) };
            first = false;
            i = i.wrapping_add(run);
            if i > 63 {
                return Err(Bad);
            }
            g.pos += len;
            let j = scan[i] as usize;
            let mut v = ((level.abs() * 2 + 1) * self.qscale * q[j] as i32) >> 5;
            if !MPEG2 {
                v = (v - 1) | 1;
            }
            let v = if level < 0 { -v } else { v };
            mismatch ^= v;
            b[j] = v as i16;
            w = g.word();
            if ends(w) {
                g.pos += 2;
                break;
            }
        }
        if MPEG2 {
            b[63] ^= (mismatch & 1) as i16;
        }
        self.coded[n] = true;
        Ok(())
    }

    fn read_qscale(&mut self, g: &mut Bits, h: &Head) {
        let q = g.get(5);
        self.qscale = if h.non_linear_qscale { tables::NON_LINEAR_QSCALE[q as usize] as i32 } else { q as i32 * 2 };
    }

    /// Reads a macroblock, or goes over a skipped one. `intra` says which of the picture are.
    fn read(&mut self, g: &mut Bits, h: &Head, l: &Layout, q: &Matrices, skip: &mut i32, intra: &mut [bool]) -> Res<()> {
        let at = self.x + self.y * l.mbw;
        let skipping = *skip != 0;
        *skip -= 1;
        if skipping {
            if h.kind == P {
                self.skipped = true;
                intra[at] = false;
            } else {
                // At the start of a row: the one at the end of the row above.
                if at.checked_sub(1).is_none_or(|before| intra[before]) {
                    return Err(Bad);
                }
                intra[at] = false;
                self.skipped = self.mv[0][0] == [0; 2] && self.mv[1][0] == [0; 2];
            }
            return Ok(());
        }
        let kind = match h.kind {
            P | B => codes().kinds[(h.kind - P) as usize].get(g) as i16,
            _ if g.bit() => kind::INTRA,
            _ if g.bit() => kind::INTRA | kind::QUANT,
            _ => -1,
        };
        if kind < 0 {
            return Err(Bad);
        }
        let scan = if h.alternate { &tables::ALTERNATE } else { &tables::ZIGZAG };
        let blocks = 4 + (1 << h.chroma);
        let whole = h.structure == FRAME;
        if kind & kind::INTRA != 0 {
            self.blocks[..if l.vs == 1 { 6 } else { 12 }].fill([0; 64]);
            if whole && !h.frame_pred_frame_dct {
                self.interlaced_dct = g.bit();
            }
            if kind & kind::QUANT != 0 {
                self.read_qscale(g, h);
            }
            if h.concealment_vectors {
                if !whole {
                    g.pos += 1;
                }
                for k in 0..2 {
                    let v = motion_vector(g, h.f_code[0][k], self.last_mv[0][0][k]);
                    self.mv[0][0][k] = v;
                    self.last_mv[0][0][k] = v;
                    self.last_mv[0][1][k] = v;
                }
                g.pos += 1;
            } else {
                self.last_mv = Default::default();
            }
            self.intra = true;
            for n in 0..if h.mpeg2 { blocks } else { 6 } {
                if h.mpeg2 { self.intra_block_2(g, n, h, &q[0][(n > 3) as usize], scan)? } else { self.intra_block_1(g, n, &q[0][0], scan)? }
            }
        } else {
            if kind & kind::ZERO != 0 {
                self.dirs = [true, false];
                if whole {
                    if !h.frame_pred_frame_dct {
                        self.interlaced_dct = g.bit();
                    }
                    self.vectors = Vectors::Whole;
                } else {
                    self.vectors = Vectors::Field;
                    self.field_select[0][0] = h.structure == BOTTOM;
                }
                if kind & kind::QUANT != 0 {
                    self.read_qscale(g, h);
                }
                self.last_mv[0] = Default::default();
                self.mv[0][0] = [0; 2];
            } else {
                let how = if whole && h.frame_pred_frame_dct {
                    2
                } else {
                    let how = g.get(2);
                    if whole && kind & kind::CODED != 0 {
                        self.interlaced_dct = g.bit();
                    }
                    how
                };
                if kind & kind::QUANT != 0 {
                    self.read_qscale(g, h);
                }
                self.dirs = [kind & kind::FORWARD != 0, kind & kind::BACKWARD != 0];
                self.read_vectors(g, h, how)?;
            }
            self.intra = false;
            self.last_dc = [128 << h.dc_precision; 3];
            self.coded = [false; 12];
            if kind & kind::CODED != 0 {
                self.blocks[..if blocks > 6 { 12 } else { 6 }].fill([0; 64]);
                let mut cbp = codes().pattern.get(g);
                if blocks > 6 {
                    cbp = (cbp << (blocks - 6)) | g.get(blocks - 6) as i32;
                }
                if cbp <= 0 {
                    return Err(Bad);
                }
                for n in 0..if h.mpeg2 { blocks } else { 6 } {
                    // MPEG-1 only has the six.
                    if cbp >> (if h.mpeg2 { blocks } else { 6 } - 1 - n) & 1 == 1 {
                        let q = &q[1][(h.mpeg2 && n > 3) as usize];
                        if h.mpeg2 { self.inter_block::<true>(g, n, q, scan)? } else { self.inter_block::<false>(g, n, q, scan)? }
                    }
                }
            }
        }
        intra[at] = self.intra;
        Ok(())
    }

    fn read_vectors(&mut self, g: &mut Bits, h: &Head, how: u32) -> Res<()> {
        let whole = h.structure == FRAME;
        if how == 0 || how == 3 && h.progressive_sequence {
            return Err(Bad);
        }
        self.vectors = match how {
            1 => Vectors::Field,
            2 if whole => Vectors::Whole,
            2 => Vectors::Halves,
            _ => Vectors::DualPrime,
        };
        for i in 0..2 {
            if !self.dirs[i] {
                continue;
            }
            let (mv, last, f) = (&mut self.mv[i], &mut self.last_mv[i], h.f_code[i]);
            match (self.vectors, whole) {
                (Vectors::Whole, _) => {
                    for k in 0..2 {
                        let v = motion_vector(g, f[k], last[0][k]);
                        (last[0][k], last[1][k]) = (v, v);
                        mv[0][k] = if h.full_pel[i] { v * 2 } else { v };
                    }
                }
                (Vectors::Halves, _) => {
                    for j in 0..2 {
                        self.field_select[i][j] = g.bit();
                        for k in 0..2 {
                            last[j][k] = motion_vector(g, f[k], last[j][k]);
                            mv[j][k] = last[j][k];
                        }
                    }
                }
                (Vectors::Field, true) => {
                    for j in 0..2 {
                        self.field_select[i][j] = g.bit();
                        last[j][0] = motion_vector(g, f[0], last[j][0]);
                        mv[j][0] = last[j][0];
                        mv[j][1] = motion_vector(g, f[1], last[j][1] >> 1);
                        last[j][1] = 2 * mv[j][1];
                    }
                }
                (Vectors::Field, false) => {
                    self.field_select[i][0] = g.bit();
                    for k in 0..2 {
                        let v = motion_vector(g, f[k], last[0][k]);
                        (last[0][k], last[1][k], mv[0][k]) = (v, v, v);
                    }
                }
                (Vectors::DualPrime, _) => {
                    let small = |g: &mut Bits| if g.bit() { 1 - 2 * g.bit() as i32 } else { 0 };
                    let shift = whole as u32;
                    let mx = motion_vector(g, f[0], last[0][0]);
                    let dx = small(g);
                    let my = motion_vector(g, f[1], last[0][1] >> shift);
                    let dy = small(g);
                    *last = [[mx, my << shift]; 2];
                    mv[0] = [mx, my];
                    mv[1] = [mx, my];
                    let part = |v: i32, m: i32| (v * m + (v > 0) as i32) >> 1;
                    if whole {
                        let m = if h.top_first { 1 } else { 3 };
                        mv[2] = [part(mx, m) + dx, part(my, m) + dy - 1];
                        mv[3] = [part(mx, 4 - m) + dx, part(my, 4 - m) + dy + 1];
                    } else {
                        mv[2] = [part(mx, 1) + dx, part(my, 1) + dy + if h.structure == TOP { -1 } else { 1 }];
                    }
                }
            }
        }
        Ok(())
    }
}

/// The picture being made, and how its current field lies in it.
struct Into<'a> {
    planes: &'a mut Planes,
    /// Every second row, and the first one.
    halved: bool,
    bottom: bool,
    unsure: &'a mut bool,
}

/// One vector's prediction.
struct Move {
    field_based: bool,
    bottom: bool,
    select: bool,
    v: [i32; 2],
    h: usize,
    halves: bool,
    mb_y: usize,
    avg: bool,
}

/// Predicts a macroblock (or part of one) by a vector. `from` none: the picture being made.
fn predict(to: &mut Into, dst: [usize; 3], from: Option<&Planes>, l: &Layout, mb_x: usize, rows: usize, m: &Move) {
    let [vx, vy] = m.v;
    let half_rows = (m.field_based || m.halves) as u32;
    let x = mb_x as i32 * 16 + (vx >> 1);
    let y = ((m.mb_y as i32) << (4 - half_rows)) + (vy >> 1);
    let rows = rows >> m.field_based as usize;
    // Above and left of the picture is far outside, as an unsigned number.
    let inside = (x as u32) < (l.mbw as i32 * 16 - (vx & 1) - 15).max(0) as u32 && (y as u32) < (rows as i32 - (vy & 1) - m.h as i32 + 1).max(0) as u32;
    if !inside {
        if m.avg {
            return;
        }
        *to.unsure = true;
    }
    for c in 0..3 {
        let line = l.stride[c] << (to.halved as usize + m.field_based as usize);
        let (hs, vs) = if c == 0 { (0, 0) } else { (l.hs, l.vs) };
        // Chroma vectors are halved towards zero.
        let cx = if hs == 1 { vx / 2 } else { vx };
        let cy = if vs == 1 { vy / 2 } else { vy };
        let half = ((cy & 1) << 1 | (cx & 1)) as usize;
        let sx = if hs == 1 { mb_x as i32 * 8 + (cx >> 1) } else { x };
        let sy = if vs == 1 { ((m.mb_y as i32) << (3 - half_rows)) + (cy >> 1) } else { y };
        let at = dst[c] + if m.bottom { l.stride[c] } else { 0 };
        let select = if m.select { l.stride[c] } else { 0 };
        let (w, h) = (16 >> hs, m.h >> vs);
        let mut near = [0; 17 * 17];
        let src = if inside && from.is_some() {
            let Some(src) = from.and_then(|p| p[c].get(select + sy as usize * line + sx as usize..)) else { continue };
            (src, line)
        } else {
            // Copied first: from the picture being made, or from outside its edges.
            let p = from.map_or(&to.planes[c], |p| &p[c]);
            let last_row = (p.len().saturating_sub(select + 1) / line) as i32;
            for (j, row) in near.chunks_mut(17).take(h + 1).enumerate() {
                let start = select + (sy.saturating_add(j as i32)).clamp(0, last_row) as usize * line;
                for (i, s) in row.iter_mut().enumerate() {
                    *s = p.get(start + (sx.saturating_add(i as i32)).clamp(0, l.stride[c] as i32 - 1) as usize).copied().unwrap_or(0);
                }
            }
            (&near[..], 17)
        };
        let Some(d) = to.planes[c].get_mut(at..) else { continue };
        if d.len() < (h - 1) * line + w || src.0.len() < (h - 1 + (half >> 1)) * src.1 + w + (half & 1) {
            continue;
        }
        if w == 16 { pixels::motion::<16>(d, line, src.0, src.1, h, half, m.avg) } else { pixels::motion::<8>(d, line, src.0, src.1, h, half, m.avg) }
    }
}

/// Predicts a macroblock from the picture before (0) or after.
#[allow(clippy::too_many_arguments)]
fn compensate(mb: &Mb, h: &Head, l: &Layout, to: &mut Into, dst: [usize; 3], dir: usize, from: Option<&Planes>, avg: bool) {
    let whole = h.structure == FRAME;
    let rows = if whole { 16 } else { 8 } * l.mbh;
    let mv = &mb.mv[dir];
    let select = mb.field_select[dir];
    let m = Move { field_based: false, bottom: false, select: false, v: mv[0], h: 16, halves: false, mb_y: mb.y, avg };
    // A second field may be predicted from the first of its frame.
    let own = |of_bottom: bool| (h.structure == BOTTOM) != of_bottom && h.kind != B && !h.first_field;
    match (mb.vectors, whole) {
        (Vectors::Whole, _) => predict(to, dst, from, l, mb.x, rows, &m),
        (Vectors::Field, true) => {
            for i in 0..2 {
                predict(to, dst, from, l, mb.x, rows, &Move { field_based: true, bottom: i == 1, select: select[i], v: mv[i], h: 8, ..m });
            }
        }
        (Vectors::Field, false) => {
            let from = if own(select[0]) { None } else { from };
            predict(to, dst, from, l, mb.x, rows, &Move { select: select[0], mb_y: mb.y >> 1, ..m });
        }
        (Vectors::Halves, _) => {
            for i in 0..2 {
                let from = if own(select[i]) { None } else { from };
                let dst = std::array::from_fn(|c| dst[c] + i * (if c == 0 { 8 } else { 8 >> l.vs }) * (l.stride[c] << 1));
                predict(to, dst, from, l, mb.x, rows, &Move { select: select[i], v: mv[i], h: 8, halves: true, mb_y: (mb.y & !1) + i, ..m });
            }
        }
        (Vectors::DualPrime, true) => {
            for (i, j) in [(0, 0), (0, 1), (1, 0), (1, 1)] {
                predict(to, dst, from, l, mb.x, rows, &Move { field_based: true, bottom: j == 1, select: j != i, v: mv[2 * i + j], h: 8, avg: avg || i == 1, ..m });
            }
        }
        (Vectors::DualPrime, false) => {
            for i in 0..2 {
                // The other field is in the same frame when this is its second.
                let from = if i == 1 && !h.first_field { None } else { from };
                let select = (h.structure == BOTTOM) != (i == 1);
                predict(to, dst, from, l, mb.x, rows, &Move { select, v: mv[2 * i], mb_y: mb.y >> 1, avg: avg || i == 1, ..m });
            }
        }
    }
}

/// Puts the macroblock read into the picture.
fn reconstruct(mb: &mut Mb, h: &Head, l: &Layout, to: &mut Into, refs: [Option<&Planes>; 2]) {
    let row = if h.structure == FRAME { mb.y } else { mb.y >> 1 };
    let line: [usize; 3] = std::array::from_fn(|c| l.stride[c] << to.halved as usize);
    let dst: [usize; 3] = std::array::from_fn(|c| {
        let (w, rows) = if c == 0 { (16, 16) } else { (16 >> l.hs, 16 >> l.vs) };
        mb.x * w + row * rows * line[c] + if to.bottom { l.stride[c] } else { 0 }
    });
    if !mb.intra {
        let mut avg = false;
        for dir in 0..2 {
            if mb.dirs[dir] {
                compensate(mb, h, l, to, dst, dir, refs[dir], avg);
                avg = true;
            }
        }
    }
    let il = mb.interlaced_dct as usize;
    for n in 0..if l.vs == 1 { 6 } else if l.hs == 1 { 8 } else { 12 } {
        if !mb.intra && !mb.coded[n] {
            continue;
        }
        let (c, across, down) = if n < 4 { (0, n & 1, n >> 1) } else { (1 + (n & 1), (n >> 3) & 1, (n >> 1) & 1) };
        let il = if c > 0 && l.vs == 1 { 0 } else { il };
        let at = dst[c] + across * 8 + down * (if il == 1 { line[c] } else { line[c] * 8 });
        let Some(d) = to.planes[c].get_mut(at..) else { continue };
        if d.len() < 7 * (line[c] << il) + 8 {
            continue;
        }
        if mb.intra { pixels::idct::<false>(d, line[c] << il, &mut mb.blocks[n]) } else { pixels::idct::<true>(d, line[c] << il, &mut mb.blocks[n]) }
    }
}

pub struct Decoder {
    header: Option<Vec<u8>>,
    h: Head,
    matrices: Matrices,
    /// What the pictures are laid out by, when a picture has begun.
    l: Option<Layout>,
    was_progressive: bool,
    mb: Mb,
    pics: Vec<Pic>,
    cur: Option<usize>,
    last: Option<usize>,
    next: Option<usize>,
    /// How the field being made lies in its picture, see [`Into`].
    halved: bool,
    bottom: bool,
    /// Which macroblocks of the picture are intra, and which have been made.
    intra: Vec<bool>,
    made: Vec<bool>,
    conceal: conceal::State,
    closed_gop: bool,
    /// Whether a place to begin at was seen.
    sync: bool,
    first_slice: bool,
    tmpgenc: bool,
}

impl Decoder {
    /// `header` is what the file keeps apart of the packets, if anything.
    pub fn new(mpeg2: bool, header: &[u8]) -> Decoder {
        let h = Head { mpeg2, chroma: 1, structure: FRAME, progressive_sequence: true, progressive_frame: true, ..Head::default() };
        Decoder {
            header: (!header.is_empty()).then(|| header.to_vec()),
            h,
            matrices: [[[0; 64]; 2]; 2],
            l: None,
            was_progressive: false,
            mb: Mb::new(),
            pics: Vec::new(),
            cur: None,
            last: None,
            next: None,
            halved: false,
            bottom: false,
            intra: Vec::new(),
            made: Vec::new(),
            conceal: Default::default(),
            closed_gop: false,
            sync: false,
            first_slice: false,
            tmpgenc: false,
        }
    }

    /// Forgets the pictures, for packets from elsewhere in the stream.
    pub fn flush(&mut self) {
        (self.sync, self.closed_gop) = (false, false);
        (self.cur, self.last, self.next) = (None, None, None);
        // FFmpeg keeps this, and after a seek between two fields takes them in the wrong pairs.
        self.h.first_field = false;
    }

    /// Decodes a packet: one picture, or a field of one. It gives at most one picture, mostly
    /// that of an earlier packet. A damaged one gives none.
    pub fn decode(&mut self, d: &[u8], id: i64) -> Option<captare_codecs::Picture> {
        if d.is_empty() || d == [0, 0, 1, 0xB7] {
            return self.finish();
        }
        if let Some(header) = self.header.take() {
            let _ = self.read(&header, true, id);
        }
        let shown = self.read(d, false, id);
        if !matches!(shown, Ok(None)) {
            self.leave();
        }
        self.show(shown.ok()??)
    }

    /// The last picture, once there are no more packets.
    pub fn finish(&mut self) -> Option<captare_codecs::Picture> {
        if self.h.low_delay {
            return None;
        }
        self.leave();
        let last = self.next.take()?;
        self.show(last)
    }

    fn show(&self, i: usize) -> Option<captare_codecs::Picture> {
        let l = self.l?;
        let p = &self.pics[i];
        let planes = (0..3).map(|c| {
            let (w, h) = if c == 0 { (l.width, l.height) } else { ((l.width + l.hs) >> l.hs, (l.height + l.vs) >> l.vs) };
            let mut out = Vec::with_capacity(w * h);
            p.planes[c].chunks_exact(l.stride[c]).take(h).for_each(|row| out.extend_from_slice(&row[..w]));
            out
        });
        Some(captare_codecs::Picture { width: l.width as u32, height: l.height as u32, hsub: l.hs as u8, vsub: l.vs as u8, depth: 8, rgb: false, planes: planes.collect(), id: p.id, interlaced: p.interlaced })
    }

    /// Reads the units of a packet, or of the file's header. The picture it gives, if any.
    fn read(&mut self, d: &[u8], header: bool, id: i64) -> Res<Option<usize>> {
        let mut at = 0;
        // 0 before a picture's header, then that until its first slice.
        #[derive(PartialEq)]
        enum Seen {
            Nothing,
            Picture,
            Slice,
        }
        let (mut seen, mut any_picture, mut skipped) = (Seen::Nothing, false, false);
        loop {
            let Some(start) = d[at..].windows(4).position(|w| w[..3] == [0, 0, 1]) else {
                let shown = if skipped { None } else { self.end_picture() };
                self.h.kind = 0;
                return Ok(shown);
            };
            let code = d[at + start + 3];
            at += start + 4;
            let g = Bits::new(&d[at..]);
            match code {
                0xB3 if seen == Seen::Nothing => {
                    let _ = self.sequence(g);
                    self.sync |= !header;
                }
                0x00 => {
                    if any_picture && self.h.structure == FRAME {
                        continue;
                    }
                    any_picture = true;
                    if header || self.h.width == 0 || self.h.height == 0 {
                        return Err(Bad);
                    }
                    if self.tmpgenc {
                        self.h.dc_precision = 3;
                        self.matrices[0][0][0] = 1;
                    }
                    if seen != Seen::Picture {
                        self.lay_out()?;
                        if self.picture(g).is_err() {
                            self.h.kind = 0;
                        }
                        self.first_slice = true;
                        seen = Seen::Picture;
                    }
                }
                0xB5 => self.extension(g, seen == Seen::Nothing, seen == Seen::Picture),
                0xB2 if d.len() - at > 29 => self.tmpgenc |= d[at..].windows(9).take(20).any(|w| w == b"\0TMPGEXS\0"),
                0xB8 if seen == Seen::Nothing => {
                    self.h.first_field = false;
                    self.closed_gop = d.get(at + 3).is_some_and(|b| b & 0x40 != 0);
                    self.sync = true;
                }
                1..=0xAF if seen != Seen::Nothing => {
                    if seen == Seen::Picture {
                        let h = &mut self.h;
                        h.progressive_frame |= h.progressive_sequence;
                        if h.structure == 0 || h.progressive_frame {
                            h.structure = FRAME;
                        }
                        h.first_field = h.structure != FRAME && !h.first_field;
                    }
                    seen = Seen::Slice;
                    let l = self.l.ok_or(Bad)?;
                    let by_field = (self.h.structure != FRAME) as usize;
                    let mut y = code as usize - 1;
                    if d.len() - at < 2 {
                        return Err(Bad);
                    }
                    if self.h.mpeg2 && l.mbh > 2800 / 16 {
                        y += (d[at] as usize & 0xE0) << 2;
                    }
                    y = (y << by_field) + (self.h.structure == BOTTOM) as usize;
                    if y >= l.mbh {
                        return Err(Bad);
                    }
                    // Pictures whose references were never there.
                    if self.last.is_none() && self.h.kind == B && !self.closed_gop {
                        skipped = true;
                        continue;
                    }
                    self.sync |= self.h.kind == I;
                    if self.next.is_none() && self.h.kind == P && !self.sync {
                        skipped = true;
                        continue;
                    }
                    if self.h.kind == 0 {
                        continue;
                    }
                    if self.first_slice {
                        skipped = false;
                        self.first_slice = false;
                        self.begin_field(d.len(), id)?;
                    }
                    let cur = self.cur.ok_or(Bad)?;
                    at += self.slice(&d[at..], y, cur, &l).unwrap_or(0);
                }
                _ => {}
            }
        }
    }

    fn sequence(&mut self, mut g: Bits) -> Res<()> {
        let (w, h) = (g.get(12), g.get(12));
        g.pos += 4 + 4 + 18;
        if !g.bit() {
            return Err(Bad);
        }
        g.pos += 10 + 1;
        for (kind, plain) in [(0, &tables::INTRA_MATRIX), (1, &[16; 64])] {
            if g.bit() {
                self.matrix(&mut g, kind, true, true);
            } else {
                self.matrices[kind] = [*plain; 2];
            }
        }
        if g.show(23) != 0 {
            return Err(Bad);
        }
        // As MPEG-1, until an extension says it is MPEG-2.
        self.h = Head {
            mpeg2: false,
            width: w as usize,
            height: h as usize,
            chroma: 1,
            progressive_sequence: true,
            progressive_frame: true,
            structure: FRAME,
            first_field: false,
            frame_pred_frame_dct: true,
            ..self.h
        };
        Ok(())
    }

    /// A quantizer matrix, for chroma and luma or only for chroma.
    fn matrix(&mut self, g: &mut Bits, kind: usize, luma: bool, chroma: bool) {
        for (i, &j) in tables::ZIGZAG.iter().enumerate() {
            let mut v = g.get(8) as u16;
            if v == 0 {
                return;
            }
            if kind == 0 && i == 0 {
                v = 8;
            }
            for (of, wanted) in [luma, chroma].into_iter().enumerate() {
                if wanted {
                    self.matrices[kind][of][j as usize] = v;
                }
            }
        }
    }

    fn extension(&mut self, mut g: Bits, in_sequence: bool, in_picture: bool) {
        let h = &mut self.h;
        match g.get(4) {
            1 if in_sequence => {
                g.pos += 1;
                h.level = (g.get(3), g.get(4));
                h.progressive_sequence = g.bit();
                h.chroma = g.get(2).max(1) as u8;
                h.width |= (g.get(2) as usize) << 12;
                h.height |= (g.get(2) as usize) << 12;
                g.pos += 12 + 1 + 8;
                h.low_delay = g.bit();
                h.mpeg2 = true;
            }
            3 => {
                for (kind, luma) in [(0, true), (1, true), (0, false), (1, false)] {
                    if g.bit() {
                        self.matrix(&mut g, kind, luma, true);
                    }
                }
            }
            8 if in_picture => {
                h.full_pel = [false; 2];
                for f in h.f_code.as_flattened_mut() {
                    *f = g.get(4).max(1);
                }
                if h.kind == 0 && self.l.is_some() {
                    h.kind = match h.f_code {
                        [[15, 15], [15, 15]] => I,
                        [_, [15, 15]] => P,
                        _ => B,
                    };
                }
                h.dc_precision = g.get(2);
                h.structure = g.get(2) as u8;
                h.top_first = g.bit();
                h.frame_pred_frame_dct = g.bit();
                h.concealment_vectors = g.bit();
                h.non_linear_qscale = g.bit();
                h.intra_vlc = g.bit();
                h.alternate = g.bit();
                g.pos += 2;
                h.progressive_frame = g.bit();
            }
            _ => {}
        }
    }

    /// A picture's own header.
    fn picture(&mut self, mut g: Bits) -> Res<()> {
        g.pos += 10;
        self.h.kind = g.get(3) as u8;
        if !matches!(self.h.kind, I | P | B) {
            return Err(Bad);
        }
        g.pos += 16;
        for dir in 0..self.h.kind as usize - 1 {
            self.h.full_pel[dir] = g.bit();
            self.h.f_code[dir] = [g.get(3).max(1); 2];
        }
        Ok(())
    }

    /// Lays the pictures out anew when the headers say they changed.
    fn lay_out(&mut self) -> Res<()> {
        let h = &self.h;
        let (hs, vs) = ((h.chroma < 3) as usize, (h.chroma < 2) as usize);
        if let Some(l) = &self.l {
            let taller = h.height.next_multiple_of(16) != h.height.next_multiple_of(32);
            if (l.width, l.height, l.hs, l.vs) == (h.width, h.height, hs, vs) && !(taller && self.was_progressive != h.progressive_sequence) {
                return Ok(());
            }
        }
        (self.l, self.cur, self.last, self.next) = (None, None, None, None);
        self.pics.clear();
        if (h.width + 128) * (h.height + 128) >= i32::MAX as usize / 8 {
            return Err(Bad);
        }
        let mbw = h.width.div_ceil(16);
        let mbh = if h.mpeg2 && !h.progressive_sequence { h.height.div_ceil(32) * 2 } else { h.height.div_ceil(16) };
        let stride = [mbw * 16, (mbw * 16) >> hs, (mbw * 16) >> hs];
        let len = [stride[0] * mbh * 16, stride[1] * ((mbh * 16) >> vs), stride[2] * ((mbh * 16) >> vs)];
        self.was_progressive = h.progressive_sequence;
        self.l = Some(Layout { width: h.width, height: h.height, mbw, mbh, hs, vs, stride, len });
        self.intra = vec![false; mbw * mbh];
        self.made = vec![false; mbw * mbh];
        self.conceal = conceal::State::new(mbw * mbh);
        Ok(())
    }

    /// A picture nothing refers to any more, or a new one.
    fn free_picture(&mut self, l: &Layout, id: i64) -> usize {
        let i = (0..self.pics.len()).find(|&i| ![self.cur, self.last, self.next].contains(&Some(i))).unwrap_or_else(|| {
            self.pics.push(Pic::default());
            self.pics.len() - 1
        });
        let planes = std::mem::take(&mut self.pics[i].planes);
        self.pics[i] = Pic { planes, id, kind: self.h.kind, ..Pic::default() };
        for (p, &len) in self.pics[i].planes.iter_mut().zip(&l.len) {
            p.resize(len, 0);
        }
        i
    }

    /// The first slice of a frame or field.
    fn begin_field(&mut self, size: usize, id: i64) -> Res<()> {
        let l = self.l.ok_or(Bad)?;
        // Too little data for a picture even if all of it were skipped.
        if l.mbw * l.mbh * 11 / (33 * 2 * 8) > size {
            return Err(Bad);
        }
        let whole = self.h.structure == FRAME;
        if whole || self.h.first_field {
            self.mb.skipped = false;
            self.leave();
            let cur = self.free_picture(&l, id);
            self.cur = Some(cur);
            let h = &self.h;
            self.pics[cur].interlaced = (!h.progressive_frame && !h.progressive_sequence).then_some(h.top_first || h.structure == TOP);
            if self.h.kind != B {
                self.last = self.next;
                self.next = self.cur;
            }
            self.halved = !whole;
            self.intra.fill(false);
            self.made.fill(false);
            self.conceal.begin(whole);
        } else if self.cur.is_none() {
            return Err(Bad);
        }
        if !whole {
            self.conceal.skipped.fill(false);
        }
        self.bottom = self.h.structure == BOTTOM;
        if self.last.is_none() && self.h.kind != I {
            let gray = self.free_picture(&l, id);
            self.pics[gray].dummy = true;
            for (c, p) in self.pics[gray].planes.iter_mut().enumerate() {
                p.fill(0);
                let (w, rows) = if c == 0 { (l.width, l.height) } else { ((l.width + l.hs) >> l.hs, (l.height + l.vs) >> l.vs) };
                p.chunks_exact_mut(l.stride[c]).take(rows).for_each(|row| row[..w].fill(0x80));
            }
            self.last = Some(gray);
        }
        if self.next.is_none() && self.h.kind == B {
            let black = self.free_picture(&l, id);
            self.pics[black].dummy = true;
            self.pics[black].planes.iter_mut().for_each(|p| p.fill(0));
            self.next = Some(black);
        }
        let refs = [self.last, self.next];
        let unsure = refs.iter().take(self.h.kind as usize - 1).flatten().any(|&i| self.pics[i].unsure);
        // A B field beside another kind refers to its own picture, while that is written. So does a
        // lone second field that damage leads into a whole frame.
        let own = self.h.kind == B && refs.contains(&self.cur) || self.h.kind != I && !whole && !self.halved;
        self.pics[self.cur.unwrap()].unsure |= unsure || own;
        Ok(())
    }

    /// Reads a slice that starts at row `y`, and gives how many bytes it took.
    fn slice(&mut self, d: &[u8], y: usize, cur: usize, l: &Layout) -> Res<usize> {
        // Where the slice's macroblocks begin, once known.
        let mut from = None;
        let mut g = Bits::new(d);
        let r = self.macroblocks(&mut g, y, cur, l, &mut from);
        if let Some((x, y)) = from {
            let (end, bad) = if r.is_ok() { (self.mb.x as isize - 1, false) } else { (self.mb.x as isize, true) };
            self.conceal.add_slice(x + y * l.mbw, end + (self.mb.y * l.mbw) as isize, bad);
        }
        r.map(|()| (g.pos - 1) / 8)
    }

    fn macroblocks(&mut self, g: &mut Bits, y: usize, cur: usize, l: &Layout, from: &mut Option<(usize, usize)>) -> Res<()> {
        let h = self.h;
        if h.mpeg2 && l.mbh > 2800 / 16 {
            g.pos += 3;
        }
        let mb = &mut self.mb;
        mb.interlaced_dct = false;
        mb.read_qscale(g, &h);
        if mb.qscale == 0 || g.left() <= 0 {
            return Err(Bad);
        }
        while g.bit() {
            g.pos += 8;
            if g.left() <= 0 {
                return Err(Bad);
            }
        }
        mb.x = 0;
        while g.left() > 0 {
            match codes().step.get(g) {
                ..0 => return Err(Bad),
                33 => mb.x += 33,
                34.. => {}
                step => {
                    mb.x += step as usize;
                    break;
                }
            }
        }
        if mb.x >= l.mbw {
            return Err(Bad);
        }
        mb.y = y;
        *from = Some((mb.x, y));
        mb.last_dc = [128 << h.dc_precision; 3];
        mb.last_mv = Default::default();

        let by_field = h.structure != FRAME;
        let used = h.kind != B;
        // The picture being made is taken out, so the others can be read from meanwhile.
        let mut planes = std::mem::take(&mut self.pics[cur].planes);
        let mut unsure = false;
        let refs = [self.last, self.next].map(|i| i.filter(|&i| i != cur).map(|i| &self.pics[i].planes));
        let mut skip = 0;
        let r = loop {
            if mb.read(g, &h, l, &self.matrices, &mut skip, &mut self.intra).is_err() {
                break Err(Bad);
            }
            let at = mb.x + mb.y * l.mbw;
            self.conceal.skipped[at] = mb.skipped || !used;
            mb.skipped = false;
            let mut to = Into { planes: &mut planes, halved: self.halved, bottom: self.bottom, unsure: &mut unsure };
            reconstruct(mb, &h, l, &mut to, refs);
            self.made[at] = true;
            mb.x += 1;
            if mb.x >= l.mbw {
                mb.x = 0;
                mb.y += 1 + by_field as usize;
                let left = g.left();
                if mb.y >= l.mbh {
                    // D-10 and some MXF files have more behind the last slice.
                    let mut more = l.hs == 1 && l.vs == 0 && h.kind == I && h.level == (0, 5) && h.dc_precision == 2 && h.non_linear_qscale && !h.alternate && !h.progressive_frame;
                    if left >= 32 && !more {
                        let mut g = g.clone();
                        g.pos = g.pos.next_multiple_of(8);
                        more = g.show(24) == 0x060E2B;
                        if left > 32 && g.show(32) == 0x201 {
                            break Ok(());
                        }
                    }
                    break if left < 0 || left > 0 && g.show(left.min(23) as usize) != 0 && !more { Err(Bad) } else { Ok(()) };
                }
                // Some files lack the last slice when all of it is outside the visible part.
                if mb.y >= l.height.div_ceil(16) && !h.progressive_sequence && (0..=25).contains(&left) && skip == -1 && (left == 0 || g.show(left as usize) == 0) {
                    break Ok(());
                }
            }
            if skip != -1 {
                continue;
            }
            skip = 0;
            let ended = loop {
                match codes().step.get(g) {
                    ..0 => break Err(Bad),
                    33 => skip += 33,
                    35 => break if skip != 0 || g.show(15) != 0 { Err(Bad) } else { Ok(true) },
                    34.. => {}
                    step => {
                        skip += step;
                        break Ok(false);
                    }
                }
            };
            match ended {
                Ok(false) => {}
                r => break r.map(drop),
            }
            if skip > 0 {
                if h.kind == I {
                    break Err(Bad);
                }
                mb.intra = false;
                mb.coded = [false; 12];
                mb.last_dc = [128 << h.dc_precision; 3];
                mb.vectors = if by_field { Vectors::Field } else { Vectors::Whole };
                mb.field_select[0][0] = h.structure == BOTTOM;
                if h.kind == P {
                    mb.dirs = [true, false];
                    mb.mv[0][0] = [0; 2];
                    mb.last_mv[0] = Default::default();
                } else {
                    mb.mv[0][0] = mb.last_mv[0][0];
                    mb.mv[1][0] = mb.last_mv[1][0];
                    mb.field_select[1][0] = h.structure == BOTTOM;
                }
            }
        };
        self.pics[cur].planes = planes;
        self.pics[cur].unsure |= unsure;
        r?;
        if g.left() < 0 { Err(Bad) } else { Ok(()) }
    }

    /// After a packet's last slice: conceals what is damaged, and gives the picture to show.
    fn end_picture(&mut self) -> Option<usize> {
        let (l, cur) = (self.l?, self.cur?);
        if self.h.first_field || self.first_slice {
            return None;
        }
        self.conceal_errors(cur, &l);
        self.fill_gaps(cur, &l);
        if self.h.kind == B || self.h.low_delay { Some(cur) } else { self.last.filter(|&i| !self.pics[i].dummy) }
    }

    /// The picture being made is done, or given up. Others may still refer to it.
    fn leave(&mut self) {
        if let (Some(l), Some(cur)) = (self.l, self.cur.take()) {
            self.fill_gaps(cur, &l);
        }
    }

    /// Takes what no slice gave from the picture before.
    fn fill_gaps(&mut self, cur: usize, l: &Layout) {
        if self.made.iter().all(|&m| m) {
            return;
        }
        let mut planes = std::mem::take(&mut self.pics[cur].planes);
        let before = self.last.filter(|&i| i != cur).map(|i| &self.pics[i].planes);
        for (i, made) in self.made.iter_mut().enumerate().filter(|m| !*m.1) {
            *made = true;
            let (x, y) = (i % l.mbw, i / l.mbw);
            for c in 0..3 {
                let (w, h) = if c == 0 { (16, 16) } else { (16 >> l.hs, 16 >> l.vs) };
                for row in 0..h {
                    // In fields, rows of macroblocks take turns.
                    let row = if self.halved { (y / 2 * h + row) * 2 + y % 2 } else { y * h + row };
                    let at = row * l.stride[c] + x * w;
                    match before {
                        Some(b) => planes[c][at..at + w].copy_from_slice(&b[c][at..at + w]),
                        None => planes[c][at..at + w].fill(0x80),
                    }
                }
            }
        }
        self.pics[cur].planes = planes;
        // (Rows below the visible ones too: vectors may lead there.)
        self.pics[cur].unsure = true;
    }
}
