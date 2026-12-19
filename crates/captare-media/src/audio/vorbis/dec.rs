//! Vorbis' decoder: every block size, floors 0 and 1, residues 0, 1 and 2, any number of
//! channels. The samples are FFmpeg's bit for bit, as its plain C code gives them
//! (`-cpuflags 0`; its code for particular processors rounds in another order).
//!
//! Follows FFmpeg n9.1 libavcodec/vorbisdec.c, vorbis.c, vorbisdsp.c and vlc.c, and
//! libavutil/float_dsp.c. Rust port of FFmpeg (LGPL-2.1-or-later), see NOTICE.

use anyhow::{Result, anyhow, bail};

use super::Sizes;
use crate::audio::aac::dec::tx::Mdct;

/// `GetBitContext` read from the lowest bit of each byte: past the end there are zeros, and the
/// position stops 8 bits behind it.
struct Bits {
    buf: Vec<u8>,
    end: usize,
    at: usize,
}

impl Bits {
    fn new(data: &[u8]) -> Bits {
        let mut buf = Vec::with_capacity(data.len() + 16);
        buf.extend_from_slice(data);
        buf.resize(data.len() + 16, 0);
        Bits { buf, end: data.len() * 8, at: 0 }
    }

    #[inline]
    fn peek(&self) -> u32 {
        let b = self.at >> 3;
        (u64::from_le_bytes(self.buf[b..b + 8].try_into().unwrap_or_default()) >> (self.at & 7)) as u32
    }

    #[inline]
    fn skip(&mut self, n: u32) {
        self.at = (self.at + n as usize).min(self.end + 8);
    }

    /// `n` up to 32.
    #[inline]
    fn get(&mut self, n: u32) -> u32 {
        let v = self.peek() & ((1u64 << n) - 1) as u32;
        self.skip(n);
        v
    }

    fn get64(&mut self, n: u32) -> u64 {
        if n <= 32 { self.get(n) as u64 } else { self.get(32) as u64 | (self.get(n - 32) as u64) << 32 }
    }

    /// An index that must be below `limit`.
    fn index(&mut self, n: u32, limit: usize) -> Result<usize> {
        let i = self.get(n) as usize;
        if i >= limit {
            bail!("{i} where there are {limit}");
        }
        Ok(i)
    }

    /// Whether more was read than there is.
    fn over(&self) -> bool {
        self.at > self.end
    }
}

/// `ilog` of the specification: the bits a number takes.
fn ilog(n: u32) -> u32 {
    32 - n.leading_zeros()
}

/// `VLCElem`.
#[derive(Clone, Copy, Default)]
struct Elem {
    sym: i16,
    len: i16,
}

#[derive(Clone, Copy)]
struct Code {
    bits: u32,
    sym: i16,
    /// Its first bit at the top.
    code: u32,
}

/// `VLC` as `vlc_init` builds it: damaged streams also meet codes that stand for nothing.
struct Vlc {
    bits: u32,
    table: Vec<Elem>,
}

impl Vlc {
    fn new(bits: u32, lens: &[u8], codes: &[u32]) -> Result<Vlc> {
        let all = lens.iter().zip(codes).enumerate().filter(|(_, (l, _))| **l > 0).map(|(i, (&l, &c))| Code { bits: l as u32, sym: i as i16, code: c.reverse_bits() });
        let (mut list, short): (Vec<Code>, Vec<Code>) = all.partition(|c| c.bits > bits);
        list.sort_by_key(|c| c.code >> 1);
        list.extend(short);
        let mut v = Vlc { bits, table: Vec::new() };
        v.build(bits, &mut list)?;
        Ok(v)
    }

    /// `build_table`: where the table was put.
    fn build(&mut self, nb: u32, codes: &mut [Code]) -> Result<usize> {
        let at = self.table.len();
        self.table.resize(at + (1 << nb), Elem::default());
        let mut i = 0;
        while i < codes.len() {
            let c = codes[i];
            if c.bits <= nb {
                for k in 0..1usize << (nb - c.bits) {
                    self.table[at + c.code.reverse_bits() as usize + (k << c.bits)] = Elem { sym: c.sym, len: c.bits as i16 };
                }
                i += 1;
                continue;
            }
            // Those that begin alike, in a table of their own.
            let prefix = c.code >> (32 - nb);
            let n = codes[i..].iter().take_while(|c| c.bits > nb && c.code >> (32 - nb) == prefix).count();
            let mut sub = 0;
            for c in &mut codes[i..i + n] {
                c.bits -= nb;
                c.code <<= nb;
                sub = sub.max(c.bits);
            }
            let sub = sub.min(nb);
            let index = self.build(sub, &mut codes[i..i + n])?;
            let sym = i16::try_from(index).map_err(|_| anyhow!("a codebook with too many long codes"))?;
            self.table[at + (prefix.reverse_bits() >> (32 - nb)) as usize] = Elem { sym, len: -(sub as i16) };
            i += n;
        }
        for e in &mut self.table[at..at + (1 << nb)] {
            if e.len == 0 {
                e.sym = -1;
            }
        }
        Ok(at)
    }

    /// `get_vlc2` through up to three tables: negative when there is no such code.
    #[inline]
    fn read(&self, b: &mut Bits) -> i32 {
        let mut e = self.table[b.peek() as usize & ((1 << self.bits) - 1)];
        let mut bits = self.bits;
        for _ in 0..2 {
            if e.len >= 0 {
                break;
            }
            b.skip(bits);
            bits = -e.len as u32;
            e = self.table[e.sym as usize + (b.peek() as usize & ((1 << bits) - 1))];
        }
        b.skip(e.len.max(0) as u32);
        e.sym as i32
    }
}

struct Codebook {
    dimensions: usize,
    vlc: Vlc,
    /// Of each code; none in a book that only gives numbers.
    vectors: Vec<f32>,
}

/// `vorbisfloat2float`.
fn float(v: u32) -> f32 {
    let mant = (v & 0x1F_FFFF) as f64;
    let exp = (v >> 21 & 0x3FF) as i64 - 788;
    let f = mant * f64::from_bits(((1023 + exp) as u64) << 52);
    (if v >> 31 == 1 { -f } else { f }) as f32
}

/// `ff_vorbis_nth_root`.
fn root(x: u32, n: usize) -> u32 {
    let mut r = 0u32;
    loop {
        r += 1;
        if (0..n).fold(1u32, |p, _| p.wrapping_mul(r)) > x {
            return r - 1;
        }
    }
}

/// `ff_vorbis_len2vlc`: the codes of those lengths.
fn codes_of(bits: &[u8], codes: &mut [u32]) -> Result<()> {
    let mut used = bits.iter().enumerate().filter(|(_, b)| **b > 0);
    let Some((first, &len)) = used.next() else { return Ok(()) };
    let mut exits = [0u32; 33];
    codes[first] = 0;
    for i in 0..len as usize {
        exits[i + 1] = 1 << i;
    }
    let mut alone = true;
    for (p, &len) in used {
        alone = false;
        let len = len as usize;
        let i = (1..=len).rev().find(|i| exits[*i] != 0).ok_or_else(|| anyhow!("too many codes for their lengths"))?;
        let code = std::mem::take(&mut exits[i]);
        for (j, e) in exits.iter_mut().enumerate().take(len + 1).skip(i + 1) {
            *e = code.wrapping_add(1 << (j - 1));
        }
        codes[p] = code;
    }
    if !alone && exits[1..].iter().any(|e| *e != 0) {
        bail!("too few codes for their lengths");
    }
    Ok(())
}

struct Floor0 {
    order: usize,
    bark_map_size: u32,
    /// For short and long blocks, each with a -1 at its end.
    map: [Vec<i32>; 2],
    amplitude_bits: u32,
    amplitude_offset: u32,
    books: Vec<u8>,
    lsp: Vec<f32>,
}

/// `vorbis_floor1_entry`.
#[derive(Clone, Copy, Default)]
struct Point {
    x: i32,
    sort: usize,
    low: usize,
    high: usize,
}

#[derive(Default)]
struct Floor1 {
    partition_class: Vec<u8>,
    class_dimensions: [usize; 16],
    class_subclasses: [u32; 16],
    class_masterbook: [usize; 16],
    subclass_books: [[i16; 8]; 16],
    multiplier: usize,
    list: Vec<Point>,
}

enum Floor {
    Zero(Floor0),
    One(Box<Floor1>),
}

struct Residue {
    kind: u32,
    begin: usize,
    end: usize,
    partition_size: usize,
    classifications: i32,
    classbook: usize,
    books: [[i16; 8]; 64],
    maxpass: usize,
    partitions: usize,
    classifs: Vec<u8>,
}

struct Mapping {
    submaps: usize,
    /// Magnitude and angle.
    coupling: Vec<(usize, usize)>,
    mux: Vec<u8>,
    floor: [usize; 16],
    residue: [usize; 16],
}

struct Setup {
    books: Vec<Codebook>,
    floors: Vec<Floor>,
    residues: Vec<Residue>,
    mappings: Vec<Mapping>,
    /// Whether the blocks are long, and the mapping.
    modes: Vec<(bool, usize)>,
}

/// What the first header says, and what is kept from block to block.
struct Stream {
    channels: usize,
    rate: u32,
    blocks: [usize; 2],
    win: [Vec<f32>; 2],
    mdct: [Mdct; 2],
    /// Whether the block before was long, when there was one.
    before: Option<bool>,
    residues: Vec<f32>,
    saved: Vec<f32>,
}

pub struct Decoder {
    stream: Stream,
    setup: Setup,
    sizes: Option<Sizes>,
    /// Whether a packet was given since the start or a seek, and whether one was decoded.
    given: bool,
    decoded: bool,
}

/// `ff_vorbis_vwin`, to 10 places as FFmpeg's tables have it.
fn window(half: usize) -> Vec<f32> {
    use std::f64::consts::{FRAC_PI_2, PI};
    let at = |i: usize| ((i as f64 + 0.5) / (2 * half) as f64 * PI).sin();
    (0..half).map(|i| (((FRAC_PI_2 * at(i).powi(2)).sin() * 1e10 + 0.5).floor() / 1e10) as f32).collect()
}

fn signature(g: &mut Bits) -> Result<()> {
    if b"vorbis".iter().any(|c| g.get(8) != *c as u32) {
        bail!("no Vorbis header");
    }
    Ok(())
}

impl Stream {
    /// `vorbis_parse_id_hdr`, behind the packet's type.
    fn new(data: &[u8]) -> Result<Stream> {
        let g = &mut Bits::new(data);
        signature(g)?;
        g.get(32);
        let channels = g.get(8) as usize;
        let rate = g.get(32);
        if channels == 0 || rate == 0 || rate > i32::MAX as u32 {
            bail!("{channels} channels at {rate} Hz");
        }
        g.skip(96);
        let (a, b) = (g.get(4), g.get(4));
        if !(6..=13).contains(&a) || !(6..=13).contains(&b) || b < a {
            bail!("blocks of 2^{a} and 2^{b}");
        }
        if g.get(1) == 0 {
            bail!("the framing bit is not set");
        }
        let blocks = [1usize << a, 1 << b];
        Ok(Stream {
            channels,
            rate,
            blocks,
            win: blocks.map(|b| window(b / 2)),
            mdct: blocks.map(|b| Mdct::new(b / 2, true, -1.0)),
            before: None,
            residues: vec![0.0; blocks[1] / 2 * channels],
            saved: vec![0.0; blocks[1] / 4 * channels],
        })
    }
}

impl Setup {
    /// `vorbis_parse_setup_hdr`, behind the packet's type.
    fn new(data: &[u8], s: &Stream) -> Result<Setup> {
        let g = &mut Bits::new(data);
        signature(g)?;
        let books = codebooks(g)?;
        for _ in 0..=g.get(6) {
            if g.get(16) != 0 {
                bail!("a time domain transform");
            }
        }
        let floors = (0..=g.get(6)).map(|_| floor(g, s, &books)).collect::<Result<Vec<_>>>()?;
        let residues = (0..=g.get(6)).map(|_| residue(g, s, &books)).collect::<Result<Vec<_>>>()?;
        let mappings = (0..=g.get(6)).map(|_| mapping(g, s, floors.len(), residues.len())).collect::<Result<Vec<_>>>()?;
        let mut modes = Vec::new();
        for _ in 0..=g.get(6) {
            let long = g.get(1) == 1;
            g.skip(32);
            modes.push((long, g.index(8, mappings.len())?));
        }
        if g.get(1) == 0 {
            bail!("the framing bit is not set");
        }
        Ok(Setup { books, floors, residues, mappings, modes })
    }
}

/// `vorbis_parse_setup_hdr_codebooks`.
fn codebooks(g: &mut Bits) -> Result<Vec<Codebook>> {
    const MOST: usize = 1 << 16;
    let count = g.get(8) + 1;
    let mut books = Vec::new();
    // Kept from book to book: an ordered one may say nothing of its last entries.
    let mut bits = vec![0u8; MOST];
    let mut codes = vec![0u32; MOST];
    for _ in 0..count {
        if g.get(24) != 0x564342 {
            bail!("a codebook is damaged");
        }
        let dimensions = g.get(16) as u8 as usize;
        if !(1..=16).contains(&dimensions) {
            bail!("a codebook of {dimensions} dimensions");
        }
        let mut entries = g.get(24) as usize;
        if entries > MOST {
            bail!("a codebook of {entries} entries");
        }
        let mut used = entries;
        if g.get(1) == 0 {
            let sparse = g.get(1) == 1;
            for b in &mut bits[..entries] {
                if sparse && g.get(1) == 0 {
                    *b = 0;
                    used -= 1;
                } else {
                    *b = g.get(5) as u8 + 1;
                }
            }
        } else {
            let mut at = 0;
            let mut len = g.get(5) + 1;
            while at < entries && len <= 32 {
                let n = g.get(ilog((entries - at) as u32)) as usize;
                bits[at..(at + n).min(entries)].fill(len as u8);
                at += n;
                len += 1;
            }
            if at > entries {
                bail!("more code lengths than codes");
            }
        }
        let mut vectors = Vec::new();
        match g.get(4) {
            0 => {}
            1 => {
                let values = root(entries as u32, dimensions) as usize;
                let (least, delta) = (float(g.get(32)), float(g.get(32)));
                let value_bits = g.get(4) + 1;
                let sequence = g.get(1) == 1;
                if !least.is_finite() || !delta.is_finite() {
                    bail!("a codebook's values are damaged");
                }
                let numbers: Vec<f32> = (0..values).map(|_| g.get(value_bits) as f32).collect();
                vectors.reserve(used * dimensions);
                let mut j = 0;
                for i in 0..entries {
                    if bits[i] == 0 {
                        continue;
                    }
                    let (mut last, mut at) = (0.0, i);
                    for _ in 0..dimensions {
                        let v = numbers[at % values] * delta + least + last;
                        vectors.push(v);
                        if sequence {
                            last = v;
                        }
                        at /= values;
                    }
                    bits[j] = bits[i];
                    j += 1;
                }
                if j != used {
                    bail!("a codebook is damaged");
                }
                entries = used;
            }
            n => bail!("codebook lookup {n}"),
        }
        codes_of(&bits[..entries], &mut codes)?;
        let deepest = bits[..entries].iter().copied().max().unwrap_or(0);
        let vlc = Vlc::new(if deepest > 24 { 11 } else { 8 }, &bits[..entries], &codes[..entries])?;
        books.push(Codebook { dimensions, vlc, vectors });
    }
    Ok(books)
}

/// `BARK`, with FFmpeg's mix of floats and doubles.
fn bark(x: f32) -> f64 {
    13.1f32 as f64 * ((0.00074f32 * x) as f64).atan() + 2.24f32 as f64 * ((1.85e-8f32 * x * x) as f64).atan() + (1e-4f32 * x) as f64
}

/// One of `vorbis_parse_setup_hdr_floors`.
fn floor(g: &mut Bits, s: &Stream, books: &[Codebook]) -> Result<Floor> {
    match g.get(16) as u8 {
        1 => {
            let mut f = Floor1::default();
            let partitions = g.get(5);
            f.partition_class = (0..partitions).map(|_| g.get(4) as u8).collect();
            let classes = f.partition_class.iter().max().map_or(0, |m| *m as usize + 1);
            for j in 0..classes {
                f.class_dimensions[j] = g.get(3) as usize + 1;
                f.class_subclasses[j] = g.get(2);
                if f.class_subclasses[j] > 0 {
                    f.class_masterbook[j] = g.index(8, books.len())?;
                }
                for k in 0..1 << f.class_subclasses[j] {
                    let b = g.get(8) as i16 - 1;
                    if b >= books.len() as i16 {
                        bail!("there is no codebook {b}");
                    }
                    f.subclass_books[j][k] = b;
                }
            }
            f.multiplier = g.get(2) as usize + 1;
            let bits = g.get(4);
            if bits == 0 && partitions > 0 {
                bail!("a floor without width");
            }
            if 1 << bits > s.blocks[1] / 2 {
                bail!("a floor of {} values for blocks of {}", 1 << bits, s.blocks[1]);
            }
            f.list = vec![Point::default(), Point { x: 1 << bits, ..Point::default() }];
            for &class in &f.partition_class {
                for _ in 0..f.class_dimensions[class as usize] {
                    f.list.push(Point { x: g.get(bits) as i32, ..Point::default() });
                }
            }
            order(&mut f.list)?;
            Ok(Floor::One(Box::new(f)))
        }
        0 => {
            let (order, rate, bark_map_size) = (g.get(8) as usize, g.get(16), g.get(16));
            if order == 0 || rate == 0 || bark_map_size == 0 {
                bail!("a floor of order {order}, {rate} Hz and {bark_map_size} steps");
            }
            let (amplitude_bits, amplitude_offset) = (g.get(6), g.get(8));
            let ours = (0..=g.get(4)).map(|_| g.index(8, books.len()).map(|b| b as u8)).collect::<Result<Vec<_>>>()?;
            let widest = ours.iter().map(|b| books[*b as usize].dimensions).max().unwrap_or(0);
            let map = s.blocks.map(|b| {
                let n = b / 2;
                let place = |i: usize| {
                    let at = bark((rate as i32 * i as i32) as f32 / (2.0f32 * n as f32)) * (bark_map_size as f64 / bark(rate as f32 / 2.0f32));
                    (at.floor() as i32).min(bark_map_size as i32 - 1)
                };
                (0..n).map(place).chain([-1]).collect()
            });
            Ok(Floor::Zero(Floor0 { order, bark_map_size, map, amplitude_bits, amplitude_offset, books: ours, lsp: vec![0.0; order + 1 + widest] }))
        }
        n => bail!("floor type {n}"),
    }
}

/// `ff_vorbis_ready_floor1_list`.
fn order(list: &mut [Point]) -> Result<()> {
    list[1].sort = 1;
    for i in 2..list.len() {
        let (mut low, mut high) = (0, 1);
        for j in 2..i {
            let x = list[j].x;
            if x < list[i].x {
                if x > list[low].x {
                    low = j;
                }
            } else if x < list[high].x {
                high = j;
            }
        }
        (list[i].low, list[i].high, list[i].sort) = (low, high, i);
    }
    for i in 0..list.len() - 1 {
        for j in i + 1..list.len() {
            if list[i].x == list[j].x {
                bail!("a floor has a place twice");
            }
            let (a, b) = (list[i].sort, list[j].sort);
            if list[a].x > list[b].x {
                (list[i].sort, list[j].sort) = (b, a);
            }
        }
    }
    Ok(())
}

/// One of `vorbis_parse_setup_hdr_residues`.
fn residue(g: &mut Bits, s: &Stream, books: &[Codebook]) -> Result<Residue> {
    let kind = g.get(16);
    let (begin, end) = (g.get(24) as usize, g.get(24) as usize);
    let partition_size = g.get(24) as usize + 1;
    if begin > end || (end - begin) / partition_size > 65535 {
        bail!("a residue from {begin} to {end} in parts of {partition_size}");
    }
    let classifications = g.get(6) as i32 + 1;
    let classbook = g.index(8, books.len())?;
    let partitions = (end - begin) / partition_size;
    let cascade: Vec<u32> = (0..classifications)
        .map(|_| {
            let low = g.get(3);
            if g.get(1) == 1 { g.get(5) << 3 | low } else { low }
        })
        .collect();
    let mut r = Residue { kind, begin, end, partition_size, classifications, classbook, books: [[-1; 8]; 64], maxpass: 0, partitions, classifs: vec![0; partitions * s.channels] };
    for (c, of) in cascade.iter().zip(&mut r.books) {
        for (k, b) in of.iter_mut().enumerate() {
            if c >> k & 1 == 1 {
                *b = g.index(8, books.len())? as i16;
                r.maxpass = r.maxpass.max(k);
            }
        }
    }
    Ok(r)
}

/// One of `vorbis_parse_setup_hdr_mappings`.
fn mapping(g: &mut Bits, s: &Stream, floors: usize, residues: usize) -> Result<Mapping> {
    if g.get(16) != 0 {
        bail!("a mapping of another type than 0");
    }
    let submaps = if g.get(1) == 1 { g.get(4) as usize + 1 } else { 1 };
    let mut coupling = Vec::new();
    if g.get(1) == 1 {
        let steps = g.get(8) + 1;
        if s.channels < 2 {
            bail!("one channel coupled to another");
        }
        let bits = ilog(s.channels as u32 - 1);
        for _ in 0..steps {
            coupling.push((g.index(bits, s.channels)?, g.index(bits, s.channels)?));
        }
    }
    if g.get(2) != 0 {
        bail!("a mapping is damaged");
    }
    let mux = if submaps > 1 { (0..s.channels).map(|_| g.get(4) as u8).collect() } else { vec![0; s.channels] };
    let mut m = Mapping { submaps, coupling, mux, floor: [0; 16], residue: [0; 16] };
    for j in 0..submaps {
        g.skip(8);
        m.floor[j] = g.index(8, floors)?;
        m.residue[j] = g.index(8, residues)?;
    }
    Ok(m)
}

impl Floor0 {
    /// `vorbis_floor0_decode`: whether the channel has sound.
    fn decode(&mut self, g: &mut Bits, books: &[Codebook], long: bool, vec: &mut [f32]) -> Result<bool> {
        if self.amplitude_bits == 0 {
            return Ok(false);
        }
        let amplitude = g.get64(self.amplitude_bits);
        if amplitude == 0 {
            return Ok(false);
        }
        let book = g.get(ilog(self.books.len() as u32)) as usize;
        let book = &books[*self.books.get(book).unwrap_or(&self.books[0]) as usize];
        if book.vectors.is_empty() {
            bail!("a floor's codebook has no vectors");
        }
        let (dim, lsp) = (book.dimensions, &mut self.lsp);
        let (mut n, mut last) = (0, 0.0);
        while n < self.order {
            let at = book.vlc.read(g);
            if at < 0 {
                bail!("no such code");
            }
            for (l, v) in lsp[n..].iter_mut().zip(&book.vectors[at as usize * dim..][..dim]) {
                *l = v + last;
            }
            n += dim;
            last = lsp[n - 1];
        }
        let step = (std::f64::consts::PI / self.bark_map_size as f64) as f32;
        let lsp = &mut lsp[..self.order];
        for l in lsp.iter_mut() {
            *l = (2.0 * (*l as f64).cos()) as f32;
        }
        let map = &self.map[long as usize];
        let offset = self.amplitude_offset as u64;
        let mut i = 0;
        while i < map.len() - 1 {
            let at = map[i];
            let (mut p, mut q) = (0.5f32, 0.5f32);
            let two_cos_w = (2.0 * ((step * at as f32) as f64).cos()) as f32;
            let (pairs, odd) = lsp.as_chunks::<2>();
            // (Rounded as FFmpeg's `p *= p * x`.)
            let squared = |v: f32, by: f32| v * (v * by);
            for [a, b] in pairs {
                q *= a - two_cos_w;
                p *= b - two_cos_w;
            }
            if let [l] = odd {
                q *= two_cos_w - l;
                p = squared(p, 4.0 - two_cos_w * two_cos_w);
                q *= q;
            } else {
                p = squared(p, 2.0 - two_cos_w);
                q = squared(q, 2.0 + two_cos_w);
            }
            if p + q == 0.0 {
                bail!("a floor of nothing");
            }
            let most = ((1u64 << self.amplitude_bits) - 1) as f64;
            let v = ((amplitude.wrapping_mul(offset) as f64 / (most * ((p + q) as f64).sqrt()) - offset as f64) * 0.11512925f32 as f64).exp() as f32;
            while map[i] == at {
                vec[i] = v;
                i += 1;
            }
        }
        Ok(true)
    }
}

impl Floor1 {
    /// `vorbis_floor1_decode`: whether the channel has sound.
    fn decode(&self, g: &mut Bits, books: &[Codebook], vec: &mut [f32]) -> Result<bool> {
        if g.get(1) == 0 {
            return Ok(false);
        }
        let range = [256i32, 128, 86, 64][self.multiplier - 1];
        // At most 2 + 31 * 8 of them.
        let mut given = [0u16; 258];
        let mut y = [0u16; 258];
        let mut used = [false; 258];
        for v in &mut given[..2] {
            *v = g.get(ilog(range as u32 - 1)) as u16;
        }
        let mut at = 2;
        for &class in &self.partition_class {
            let class = class as usize;
            let bits = self.class_subclasses[class];
            let mut value = if bits > 0 { books[self.class_masterbook[class]].vlc.read(g) as u32 } else { 0 };
            for v in &mut given[at..at + self.class_dimensions[class]] {
                let book = self.subclass_books[class][(value & ((1 << bits) - 1)) as usize];
                value >>= bits;
                if book > -1 {
                    let n = books[book as usize].vlc.read(g);
                    if n < 0 {
                        bail!("no such code");
                    }
                    *v = n as u16;
                }
            }
            at += self.class_dimensions[class];
        }
        (used[0], used[1]) = (true, true);
        (y[0], y[1]) = (given[0], given[1]);
        let clip = |v: i32| v.clamp(0, 65535) as u16;
        for (i, p) in self.list.iter().enumerate().skip(2) {
            let (low, high) = (p.low, p.high);
            let dy = y[high] as i32 - y[low] as i32;
            let off = dy.abs() * (p.x - self.list[low].x) / (self.list[high].x - self.list[low].x);
            let predicted = if dy < 0 { y[low] as i32 - off } else { y[low] as i32 + off };
            let val = given[i] as i32;
            if val == 0 {
                y[i] = clip(predicted);
                continue;
            }
            (used[low], used[high], used[i]) = (true, true, true);
            // (Compared without sign, as in C.)
            let (above, below) = (range - predicted, predicted);
            let room = (above as u32).min(below as u32).wrapping_mul(2);
            y[i] = clip(if val as u32 >= room {
                if above as u32 > below as u32 { val } else { predicted - val + above - 1 }
            } else if val & 1 == 1 {
                predicted - (val + 1) / 2
            } else {
                predicted + val / 2
            });
        }
        // `ff_vorbis_floor1_render_list`.
        let samples = self.list[1].x;
        let (mut lx, mut ly) = (0, y[0] as i32 * self.multiplier as i32);
        for p in &self.list[1..] {
            let pos = p.sort;
            if used[pos] {
                let (x1, y1) = (self.list[pos].x, y[pos] as i32 * self.multiplier as i32);
                if lx < samples {
                    line(lx, ly, x1.min(samples), y1, vec);
                }
                (lx, ly) = (x1, y1);
            }
            if lx >= samples {
                break;
            }
        }
        if lx < samples {
            line(lx, ly, samples, ly, vec);
        }
        Ok(true)
    }
}

/// `render_line`.
fn line(x0: i32, y0: i32, x1: i32, y1: i32, buf: &mut [f32]) {
    let (dy, adx) = (y1 - y0, x1 - x0);
    let base = dy / adx;
    let ady = dy.abs() - base.abs() * adx;
    let sy = if dy < 0 { -1 } else { 1 };
    let (mut y, mut err) = (y0, -adx);
    for b in &mut buf[x0 as usize..x1 as usize] {
        *b = INVERSE_DB[y.clamp(0, 255) as usize];
        y += base;
        err += ady;
        if err >= 0 {
            err -= adx;
            y += sy;
        }
    }
}

impl Residue {
    /// `setup_classifs`: the classes of the next partitions of each channel.
    fn classes(&mut self, g: &mut Bits, books: &[Codebook], skip: &[bool], at: usize, partitions: usize) -> Result<()> {
        let book = &books[self.classbook];
        for (row, _) in self.classifs.chunks_exact_mut(partitions).zip(skip).filter(|(_, s)| !**s) {
            let mut v = book.vlc.read(g);
            if v < 0 {
                bail!("no such code");
            }
            for i in (at..at + book.dimensions).rev() {
                if i < partitions {
                    row[i] = (v % self.classifications) as u8;
                }
                v /= self.classifications;
            }
        }
        Ok(())
    }

    /// `vorbis_residue_decode`: adds it to the channels in `vec`, `len` values each. `skip`:
    /// those without sound.
    fn decode(&mut self, g: &mut Bits, books: &[Codebook], skip: &mut [bool], vec: &mut [f32], len: usize) -> Result<()> {
        let ch = skip.len();
        let mut most = (ch - 1) * len;
        let channels = match self.kind {
            0 | 1 => {
                most += self.end;
                ch
            }
            2 => {
                skip[0] = skip.iter().all(|s| *s);
                if skip[0] {
                    return Ok(());
                }
                most += self.end / ch;
                1
            }
            n => bail!("residue type {n}"),
        };
        let mut partitions = self.partitions;
        // Old versions of libvorbis wrote the classes of one partition too many.
        let mut beyond = false;
        if most > vec.len() {
            if most > vec.len() + self.partition_size * channels / ch {
                bail!("a residue is longer than its block");
            }
            partitions = partitions.saturating_sub(1);
            beyond = true;
        }
        let at_once = books[self.classbook].dimensions;
        for pass in 0..=self.maxpass {
            let mut voffset = self.begin;
            let mut part = 0;
            while part < partitions {
                if pass == 0 {
                    self.classes(g, books, &skip[..channels], part, partitions)?;
                }
                for _ in 0..at_once.min(partitions - part) {
                    for j in (0..channels).filter(|j| !skip[*j]) {
                        let class = self.classifs[j * partitions + part] as usize;
                        let Ok(book) = usize::try_from(self.books[class][pass]) else { continue };
                        let book = &books[book];
                        if book.vectors.is_empty() {
                            continue;
                        }
                        // FFmpeg plays what there was.
                        if g.over() {
                            return Ok(());
                        }
                        let dim = book.dimensions;
                        let step = self.partition_size / dim;
                        let mut read = || match book.vlc.read(g) {
                            c if c < 0 => Err(anyhow!("no such code")),
                            c => Ok(&book.vectors[c as usize * dim..][..dim]),
                        };
                        match self.kind {
                            0 => {
                                let to = &mut vec[voffset + j * len..];
                                for k in 0..step {
                                    for (l, v) in read()?.iter().enumerate() {
                                        to[k + l * step] += v;
                                    }
                                }
                            }
                            1 => {
                                for to in vec[voffset + j * len..][..step * dim].chunks_exact_mut(dim) {
                                    to.iter_mut().zip(read()?).for_each(|(t, v)| *t += v);
                                }
                            }
                            // (One of an odd length goes on in the next channel.)
                            _ => {
                                let (mut at, mut c) = (voffset / ch, voffset % ch);
                                for _ in 0..step {
                                    for v in read()? {
                                        vec[at + c * len] += v;
                                        c += 1;
                                        if c == ch {
                                            (at, c) = (at + 1, 0);
                                        }
                                    }
                                }
                            }
                        }
                    }
                    part += 1;
                    voffset += self.partition_size;
                }
            }
            if beyond && pass == 0 {
                for _ in skip[..channels].iter().filter(|s| !**s) {
                    books[self.classbook].vlc.read(g);
                }
            }
        }
        Ok(())
    }
}

/// `vorbis_inverse_coupling`.
fn uncouple(mag: &mut [f32], ang: &mut [f32]) {
    for (m, a) in mag.iter_mut().zip(ang) {
        let (mv, av) = (*m, *a);
        (*m, *a) = match (mv > 0.0, av > 0.0) {
            (true, true) => (mv, mv - av),
            (true, false) => (mv + av, mv),
            (false, true) => (mv, mv + av),
            (false, false) => (mv - av, mv),
        };
    }
}

/// `vector_fmul_window`.
fn overlap(dst: &mut [f32], before: &[f32], now: &[f32], win: &[f32]) {
    let len = win.len() / 2;
    let (first, last) = dst[..2 * len].split_at_mut(len);
    let sides = before[..len].iter().zip(now[..len].iter().rev());
    let pairs = first.iter_mut().zip(last.iter_mut().rev()).zip(sides).zip(win.iter().zip(win.iter().rev()));
    for (((di, dj), (s0, s1)), (wi, wj)) in pairs {
        *di = s0 * wj - s1 * wi;
        *dj = s0 * wi + s1 * wj;
    }
}

/// `ff_vorbis_channel_layout_offsets`: which of Vorbis' channels each of FFmpeg's is.
const PLACES: [&[usize]; 8] = [&[0], &[0, 1], &[0, 2, 1], &[0, 1, 2, 3], &[0, 2, 1, 3, 4], &[0, 2, 1, 5, 3, 4], &[0, 2, 1, 6, 5, 3, 4], &[0, 2, 1, 7, 5, 6, 3, 4]];

impl Decoder {
    /// From the stream's three headers ([`super::headers`]).
    pub fn new(headers: [&[u8]; 3]) -> Result<Decoder> {
        let (Some((1, first)), Some((5, third))) = (headers[0].split_first(), headers[2].split_first()) else { bail!("no Vorbis headers") };
        let stream = Stream::new(first)?;
        let setup = Setup::new(third, &stream)?;
        Ok(Decoder { stream, setup, sizes: Sizes::new(headers), given: false, decoded: false })
    }

    pub fn sample_rate(&self) -> u32 {
        self.stream.rate
    }

    pub fn channels(&self) -> u16 {
        self.stream.channels as u16
    }

    pub fn channel_mask(&self) -> u64 {
        match self.stream.channels {
            n @ 1..=8 => crate::audio::resample::ch::vorbis_layout(n),
            _ => 0,
        }
    }

    /// After a seek.
    pub fn flush(&mut self) {
        self.stream.saved.fill(0.0);
        self.stream.before = None;
        if let Some(s) = &mut self.sizes {
            s.reset();
        }
        (self.given, self.decoded) = (false, false);
    }

    /// The packet's samples, interleaved. The first one after the start or a seek gives none;
    /// in place of a broken one there is silence.
    pub fn decode(&mut self, data: &[u8]) -> Vec<f32> {
        let samples = self.sizes.as_mut().map_or(0, |s| s.packet(data)) as usize;
        let first = !std::mem::replace(&mut self.given, true);
        match self.packet(data) {
            // What the first decoded one has is not whole: FFmpeg leaves it out.
            Ok(s) => match (first, std::mem::replace(&mut self.decoded, true)) {
                (true, _) => Vec::new(),
                (_, false) => vec![0.0; s.len()],
                _ => s,
            },
            Err(e) => {
                log::debug!("Vorbis: {e:#}");
                if first { Vec::new() } else { vec![0.0; samples * self.stream.channels] }
            }
        }
    }

    /// `vorbis_parse_audio_packet`.
    pub(super) fn packet(&mut self, data: &[u8]) -> Result<Vec<f32>> {
        let (s, setup) = (&mut self.stream, &mut self.setup);
        let g = &mut Bits::new(data);
        if data.is_empty() || g.get(1) == 1 {
            bail!("not a packet of sound");
        }
        let modes = setup.modes.len();
        let mode = if modes == 1 { 0 } else { g.index(ilog(modes as u32 - 1), modes)? };
        let (long, mapping) = setup.modes[mode];
        let mapping = &setup.mappings[mapping];
        let [short, longer] = s.blocks;
        let block = s.blocks[long as usize];
        let len = block / 2;
        let code = if long { g.get(2) } else { 0 };
        let before = s.before.unwrap_or(code >> 1 == 1);
        let n = s.channels;

        s.residues[..n * len].fill(0.0);
        // (A floor may be wider than a short block.)
        let mut floors = vec![0.0f32; n * longer / 2];
        let mut silent = vec![false; n];
        for ((f, silent), mux) in floors.chunks_exact_mut(longer / 2).zip(&mut silent).zip(&mapping.mux) {
            *silent = !match &mut setup.floors[mapping.floor[*mux as usize]] {
                Floor::Zero(z) => z.decode(g, &setup.books, long, f)?,
                Floor::One(o) => o.decode(g, &setup.books, f)?,
            };
        }
        for &(m, a) in mapping.coupling.iter().rev() {
            if !(silent[m] && silent[a]) {
                (silent[m], silent[a]) = (false, false);
            }
        }

        // The residues stand submap by submap.
        let mut place = vec![0; n];
        let mut at = 0;
        for i in 0..mapping.submaps {
            let mut skip = Vec::new();
            for j in (0..n).filter(|j| mapping.mux[*j] as usize == i) {
                place[j] = at + skip.len();
                skip.push(silent[j]);
            }
            let count = skip.len();
            if count > 0 {
                setup.residues[mapping.residue[i]].decode(g, &setup.books, &mut skip, &mut s.residues[at * len..n * len], len)?;
            }
            at += count;
        }
        if at < n {
            bail!("a channel belongs to no residue");
        }

        for &(m, a) in mapping.coupling.iter().rev() {
            let (m, a) = (place[m] * len, place[a] * len);
            match m.cmp(&a) {
                std::cmp::Ordering::Less => {
                    let (x, y) = s.residues.split_at_mut(a);
                    uncouple(&mut x[m..m + len], &mut y[..len]);
                }
                std::cmp::Ordering::Greater => {
                    let (x, y) = s.residues.split_at_mut(m);
                    uncouple(&mut y[..len], &mut x[a..a + len]);
                }
                // A channel and itself: nothing is left of it.
                std::cmp::Ordering::Equal => s.residues[m..m + len].fill(0.0),
            }
        }

        for (j, f) in floors.chunks_exact_mut(longer / 2).enumerate() {
            let r = &mut s.residues[place[j] * len..][..len];
            if silent[j] {
                r.fill(0.0);
                continue;
            }
            f.iter_mut().zip(&*r).for_each(|(f, r)| *f *= r);
            s.mdct[long as usize].inverse(r, &f[..len]);
        }

        let samples = (block + s.blocks[before as usize]) / 4;
        let win = &s.win[(long && before) as usize];
        let order = PLACES.get(n - 1);
        let mut out = vec![0.0f32; samples * n];
        let mut one = vec![0.0f32; samples];
        for c in 0..n {
            let j = order.map_or(c, |o| o[c]);
            let now = &s.residues[place[j] * len..][..len];
            let saved = &mut s.saved[j * longer / 4..][..longer / 4];
            let flat = (longer - short) / 4;
            if long == before {
                overlap(&mut one, saved, now, win);
            } else if long {
                overlap(&mut one, saved, now, win);
                one[short / 2..].copy_from_slice(&now[short / 4..longer / 4]);
            } else {
                one[..flat].copy_from_slice(&saved[..flat]);
                overlap(&mut one[flat..], &saved[flat..], now, win);
            }
            saved[..block / 4].copy_from_slice(&now[block / 4..]);
            for (o, v) in out[c..].iter_mut().step_by(n).zip(&one) {
                // (No -0, as in FFmpeg's builds: see `aac::dec::tx`.)
                *o = v + 0.0;
            }
        }
        s.before = Some(long);
        Ok(out)
    }
}

/// `ff_vorbis_floor1_inverse_db_table`.
#[rustfmt::skip]
#[allow(clippy::excessive_precision)]
const INVERSE_DB: [f32; 256] = [
    1.0649863e-07, 1.1341951e-07, 1.2079015e-07, 1.2863978e-07, 1.3699951e-07, 1.4590251e-07, 1.5538408e-07, 1.6548181e-07,
    1.7623575e-07, 1.8768855e-07, 1.9988561e-07, 2.128753e-07, 2.2670913e-07, 2.4144197e-07, 2.5713223e-07, 2.7384213e-07,
    2.9163793e-07, 3.1059021e-07, 3.3077411e-07, 3.5226968e-07, 3.7516214e-07, 3.9954229e-07, 4.255068e-07, 4.5315863e-07,
    4.8260743e-07, 5.1396998e-07, 5.4737065e-07, 5.8294187e-07, 6.2082472e-07, 6.6116941e-07, 7.0413592e-07, 7.4989464e-07,
    7.9862701e-07, 8.505263e-07, 9.0579828e-07, 9.6466216e-07, 1.0273513e-06, 1.0941144e-06, 1.1652161e-06, 1.2409384e-06,
    1.3215816e-06, 1.4074654e-06, 1.4989305e-06, 1.5963394e-06, 1.7000785e-06, 1.8105592e-06, 1.9282195e-06, 2.0535261e-06,
    2.1869758e-06, 2.3290978e-06, 2.4804557e-06, 2.6416497e-06, 2.813319e-06, 2.9961443e-06, 3.1908506e-06, 3.3982101e-06,
    3.6190449e-06, 3.8542308e-06, 4.1047004e-06, 4.371447e-06, 4.6555282e-06, 4.9580707e-06, 5.280274e-06, 5.623416e-06,
    5.9888572e-06, 6.3780469e-06, 6.7925283e-06, 7.2339451e-06, 7.7040476e-06, 8.2047e-06, 8.7378876e-06, 9.3057248e-06,
    9.9104632e-06, 1.0554501e-05, 1.1240392e-05, 1.1970856e-05, 1.2748789e-05, 1.3577278e-05, 1.4459606e-05, 1.5399272e-05,
    1.6400004e-05, 1.7465768e-05, 1.8600792e-05, 1.9809576e-05, 2.1096914e-05, 2.2467911e-05, 2.3928002e-05, 2.5482978e-05,
    2.7139006e-05, 2.8902651e-05, 3.0780908e-05, 3.2781225e-05, 3.4911534e-05, 3.7180282e-05, 3.9596466e-05, 4.2169667e-05,
    4.491009e-05, 4.7828601e-05, 5.0936773e-05, 5.4246931e-05, 5.7772202e-05, 6.1526565e-05, 6.5524908e-05, 6.9783085e-05,
    7.4317983e-05, 7.9147585e-05, 8.429104e-05, 8.9768747e-05, 9.5602426e-05, 0.00010181521, 0.00010843174, 0.00011547824,
    0.00012298267, 0.00013097477, 0.00013948625, 0.00014855085, 0.00015820453, 0.00016848555, 0.00017943469, 0.00019109536,
    0.00020351382, 0.00021673929, 0.00023082423, 0.00024582449, 0.00026179955, 0.00027881276, 0.00029693158, 0.00031622787,
    0.00033677814, 0.00035866388, 0.00038197188, 0.00040679456, 0.00043323036, 0.00046138411, 0.00049136745, 0.00052329927,
    0.00055730621, 0.00059352311, 0.00063209358, 0.00067317058, 0.000716917, 0.0007635063, 0.00081312324, 0.00086596457,
    0.00092223983, 0.00098217216, 0.0010459992, 0.0011139742, 0.0011863665, 0.0012634633, 0.0013455702, 0.0014330129,
    0.0015261382, 0.0016253153, 0.0017309374, 0.0018434235, 0.0019632195, 0.0020908006, 0.0022266726, 0.0023713743,
    0.0025254795, 0.0026895994, 0.0028643847, 0.0030505286, 0.0032487691, 0.0034598925, 0.0036847358, 0.0039241906,
    0.0041792066, 0.004450795, 0.0047400328, 0.0050480668, 0.0053761186, 0.0057254891, 0.0060975636, 0.0064938176,
    0.0069158225, 0.0073652516, 0.0078438871, 0.0083536271, 0.0088964928, 0.009474637, 0.010090352, 0.01074608,
    0.011444421, 0.012188144, 0.012980198, 0.013823725, 0.014722068, 0.015678791, 0.016697687, 0.017782797,
    0.018938423, 0.020169149, 0.021479854, 0.022875735, 0.02436233, 0.025945531, 0.027631618, 0.029427276,
    0.031339626, 0.033376252, 0.035545228, 0.037855157, 0.040315199, 0.042935108, 0.045725273, 0.048696758,
    0.051861348, 0.055231591, 0.05882085, 0.062643361, 0.066714279, 0.071049749, 0.075666962, 0.080584227,
    0.085821044, 0.091398179, 0.097337747, 0.1036633, 0.11039993, 0.11757434, 0.12521498, 0.13335215,
    0.14201813, 0.15124727, 0.16107617, 0.1715438, 0.18269168, 0.19456402, 0.20720788, 0.22067342,
    0.23501402, 0.25028656, 0.26655159, 0.28387361, 0.30232132, 0.32196786, 0.34289114, 0.36517414,
    0.38890521, 0.41417847, 0.44109412, 0.4697589, 0.50028648, 0.53279791, 0.56742212, 0.6042964,
    0.64356699, 0.68538959, 0.72993007, 0.77736504, 0.8278826, 0.88168307, 0.9389798, 1.0,
];
