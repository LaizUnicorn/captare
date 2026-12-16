//! MSB-first bit reader with the semantics of FFmpeg's checked GetBitContext: bits past the
//! end read as zero (the zeroed input padding) and the position stops 8 bits past the end, so
//! `left()` never goes below -8, exactly as the decoder's overread checks see it.
//!
//! Follows FFmpeg n9.1 libavcodec/get_bits.h (get_bits, get_bits1, show_bits, skip_bits,
//! skip_bits_long, get_bits_left, get_bits_count, align_get_bits, the checked
//! `SKIP_COUNTER`) and libavcodec/vlc.c / GET_VLC for complete prefix codes.
//! Rust port of FFmpeg (LGPL-2.1-or-later), see NOTICE.

/// Zero bytes kept after the data, enough for a 64-bit read at the furthest position.
const PAD: usize = 16;

pub(in crate::audio) struct Bits {
    buf: Vec<u8>,
    size_bits: usize,
    pos: usize,
}

impl Bits {
    pub(in crate::audio) fn new(data: &[u8]) -> Bits {
        let mut buf = Vec::with_capacity(data.len() + PAD);
        buf.extend_from_slice(data);
        buf.resize(data.len() + PAD, 0);
        Bits { buf, size_bits: data.len() * 8, pos: 0 }
    }

    /// The first `size` bytes of `data`; what reads past them is the rest of `data`, as where
    /// FFmpeg reads from a buffer it uses again.
    pub(in crate::audio) fn within(data: &[u8], size: usize) -> Bits {
        let size = size.min(data.len());
        let mut buf = data[..data.len().min(size + PAD)].to_vec();
        buf.resize(size + PAD, 0);
        Bits { buf, size_bits: size * 8, pos: 0 }
    }

    /// The next 32 bits (zeros past the end), without moving.
    #[inline]
    pub(in crate::audio) fn peek32(&self) -> u32 {
        let b = self.pos >> 3;
        let w = u64::from_be_bytes(self.buf[b..b + 8].try_into().unwrap());
        ((w << (self.pos & 7)) >> 32) as u32
    }

    /// `show_bits(n)`, n <= 32.
    #[inline]
    pub(in crate::audio) fn show(&self, n: u32) -> u32 {
        if n == 0 { 0 } else { self.peek32() >> (32 - n) }
    }

    /// The checked skip: the position stops 8 bits past the end.
    #[inline]
    pub(in crate::audio) fn skip(&mut self, n: u32) {
        self.pos = (self.pos + n as usize).min(self.size_bits + 8);
    }

    /// `get_bits(n)`, n <= 32.
    #[inline]
    pub(in crate::audio) fn get(&mut self, n: u32) -> u32 {
        let v = self.show(n);
        self.skip(n);
        v
    }

    #[inline]
    pub(in crate::audio) fn get1(&mut self) -> u32 {
        self.get(1)
    }

    /// `skip_bits_long`: clipped to [0, end + 8].
    pub(in crate::audio) fn skip_long(&mut self, n: i64) {
        let p = (self.pos as i64 + n).clamp(0, self.size_bits as i64 + 8);
        self.pos = p as usize;
    }

    /// `get_bits_left`.
    #[inline]
    pub(in crate::audio) fn left(&self) -> i64 {
        self.size_bits as i64 - self.pos as i64
    }

    /// `get_bits_count`.
    #[inline]
    pub(in crate::audio) fn count(&self) -> usize {
        self.pos
    }

    /// `align_get_bits`.
    pub(in crate::audio) fn align(&mut self) {
        let n = (8 - (self.pos & 7)) & 7;
        self.skip(n as u32);
    }

    /// Back to a position `count` gave: reading ahead and coming back is what FFmpeg does by
    /// reading from a copy of the GetBitContext.
    pub(in crate::audio) fn set_pos(&mut self, pos: usize) {
        self.pos = pos.min(self.size_bits + 8);
    }
}

#[derive(Clone, Copy, Default)]
struct Entry {
    sym: u16,
    /// Code length; 0 for a pointer to a subtable.
    len: u8,
    sub_bits: u8,
    sub_off: u32,
}

/// A decoding table for a complete prefix code (every AAC codebook is complete, checked in
/// the tests), so every bit pattern decodes as FFmpeg's GET_VLC decodes it.
pub(in crate::audio) struct Vlc {
    root_bits: u32,
    max_len: u32,
    t: Vec<Entry>,
}

impl Vlc {
    /// `codes[i]` / `lens[i]` is the code of symbol `syms[i]`.
    pub(in crate::audio) fn new(codes: &[u32], lens: &[u8], syms: &[u16]) -> Vlc {
        let max_len = *lens.iter().max().unwrap() as u32;
        let root_bits = max_len.min(9);
        let mut t = vec![Entry::default(); 1 << root_bits];
        // subtable sizes per root prefix
        let mut sub_bits = vec![0u32; 1 << root_bits];
        for (&c, &l) in codes.iter().zip(lens) {
            let l = l as u32;
            if l > root_bits {
                let p = (c >> (l - root_bits)) as usize;
                sub_bits[p] = sub_bits[p].max(l - root_bits);
            }
        }
        for p in 0..1usize << root_bits {
            if sub_bits[p] > 0 {
                let off = t.len();
                t[p] = Entry { sym: 0, len: 0, sub_bits: sub_bits[p] as u8, sub_off: off as u32 };
                t.resize(off + (1 << sub_bits[p]), Entry::default());
            }
        }
        for ((&c, &l), &s) in codes.iter().zip(lens).zip(syms) {
            let l = l as u32;
            if l <= root_bits {
                let first = (c << (root_bits - l)) as usize;
                for e in &mut t[first..first + (1 << (root_bits - l))] {
                    *e = Entry { sym: s, len: l as u8, sub_bits: 0, sub_off: 0 };
                }
            } else {
                let p = (c >> (l - root_bits)) as usize;
                let sb = t[p].sub_bits as u32;
                let off = t[p].sub_off as usize;
                let rest = c & ((1 << (l - root_bits)) - 1);
                let first = off + ((rest << (sb - (l - root_bits))) as usize);
                for e in &mut t[first..first + (1 << (sb - (l - root_bits)))] {
                    *e = Entry { sym: s, len: l as u8, sub_bits: 0, sub_off: 0 };
                }
            }
        }
        Vlc { root_bits, max_len, t }
    }

    /// `ff_vlc_init_tables_from_lengths` with symbols: `entries` are (symbol, code length) in
    /// the order the codes are assigned (each code follows the previous one in tree order),
    /// `offset` is added to every symbol. Read with [`Vlc::read_signed`].
    pub(in crate::audio) fn from_lengths(entries: &[(u8, u8)], offset: i8) -> Vlc {
        let mut code = 0u64;
        let mut codes = Vec::with_capacity(entries.len());
        let mut lens = Vec::with_capacity(entries.len());
        let mut syms = Vec::with_capacity(entries.len());
        for &(sym, len) in entries {
            codes.push((code >> (32 - len)) as u32);
            lens.push(len);
            syms.push((sym as i16 + offset as i16) as u16);
            code += 1 << (32 - len);
        }
        Vlc::new(&codes, &lens, &syms)
    }

    /// `get_vlc2` of a table with signed symbols.
    #[inline]
    pub(in crate::audio) fn read_signed(&self, b: &mut Bits) -> i32 {
        self.read(b) as i16 as i32
    }

    /// Whether the code is complete (Kraft sum 1), so that every bit pattern decodes.
    #[cfg(test)]
    pub(in crate::audio) fn complete(lens: &[u8]) -> bool {
        lens.iter().map(|&l| 1u64 << (32 - l)).sum::<u64>() == 1 << 32
    }

    /// `get_vlc2`: the symbol of the next code.
    #[inline]
    pub(in crate::audio) fn read(&self, b: &mut Bits) -> u16 {
        let v = b.peek32();
        let e = self.t[(v >> (32 - self.root_bits)) as usize];
        if e.len > 0 {
            b.skip(e.len as u32);
            return e.sym;
        }
        let sb = e.sub_bits as u32;
        let i = (v << self.root_bits) >> (32 - sb);
        let e2 = self.t[e.sub_off as usize + i as usize];
        b.skip(e2.len as u32);
        debug_assert!(e2.len as u32 <= self.max_len);
        e2.sym
    }
}
