//! The LZW encoder in GIF mode (12-bit codes, little-endian bit packing).
//!
//! Follows FFmpeg's libavcodec/lzwenc.c (with put_bits.h's little-endian writer).
//! Rust port of FFmpeg (LGPL-2.1-or-later), see NOTICE.

const LZW_MAXBITS: u32 = 12;
const LZW_HASH_SIZE: usize = 16411;
const LZW_HASH_SHIFT: i32 = 6;
const LZW_PREFIX_EMPTY: i32 = -1;
const LZW_PREFIX_FREE: i32 = -2;

#[derive(Clone, Copy)]
struct Code {
    /// The table generation this slot was filled in; older ones count as free.
    generation: u32,
    hash_prefix: i32,
    code: i32,
    suffix: u8,
}

/// One GIF image's LZW stream (`ff_lzw_encode_init(.., 12, FF_LZW_GIF, 1)`).
pub struct LzwEncoder {
    tab: Vec<Code>,
    generation: u32,
    tabsize: i32,
    bits: u32,
    maxcode: i32,
    last_code: i32,
    out: Vec<u8>,
    bit_buf: u64,
    bit_count: u32,
}

const CLEAR_CODE: i32 = 256;
const END_CODE: i32 = 257;

#[inline]
fn hash(head: i32, add: i32) -> usize {
    let mut head = head ^ (add << LZW_HASH_SHIFT);
    if head >= LZW_HASH_SIZE as i32 {
        head -= LZW_HASH_SIZE as i32;
    }
    head as usize
}

#[inline]
fn hash_next(head: usize, offset: usize) -> usize {
    if head >= offset { head - offset } else { head + LZW_HASH_SIZE - offset }
}

#[inline]
fn hash_offset(head: usize) -> usize {
    if head != 0 { LZW_HASH_SIZE - head } else { 1 }
}

impl Default for LzwEncoder {
    fn default() -> Self {
        Self::new()
    }
}

impl LzwEncoder {
    pub fn new() -> LzwEncoder {
        LzwEncoder {
            tab: vec![Code { generation: 0, hash_prefix: LZW_PREFIX_FREE, code: 0, suffix: 0 }; LZW_HASH_SIZE],
            generation: 0,
            tabsize: 0,
            bits: 9,
            maxcode: 1 << LZW_MAXBITS,
            last_code: LZW_PREFIX_EMPTY,
            out: Vec::new(),
            bit_buf: 0,
            bit_count: 0,
        }
    }

    /// `ff_lzw_encode_init`: starts a new stream; `out` is cleared.
    pub fn init(&mut self) {
        self.maxcode = 1 << LZW_MAXBITS;
        self.last_code = LZW_PREFIX_EMPTY;
        self.bits = 9;
        self.out.clear();
        self.bit_buf = 0;
        self.bit_count = 0;
    }

    #[inline]
    fn write_code(&mut self, c: i32) {
        self.bit_buf |= (c as u64) << self.bit_count;
        self.bit_count += self.bits;
        while self.bit_count >= 8 {
            self.out.push(self.bit_buf as u8);
            self.bit_buf >>= 8;
            self.bit_count -= 8;
        }
    }

    #[inline]
    fn find_code(&self, c: u8, hash_prefix: i32) -> usize {
        let mut h = hash(hash_prefix.max(0), c as i32);
        let off = hash_offset(h);
        loop {
            let t = &self.tab[h];
            if t.generation != self.generation {
                return h;
            }
            if t.suffix == c && t.hash_prefix == hash_prefix {
                return h;
            }
            h = hash_next(h, off);
        }
    }

    #[inline]
    fn add_code(&mut self, c: u8, hash_prefix: i32, hash_code: usize) {
        self.tab[hash_code] = Code { generation: self.generation, hash_prefix, code: self.tabsize, suffix: c };
        self.tabsize += 1;
        // GIF mode: the code size grows one code late.
        if self.tabsize > (1 << self.bits) {
            self.bits += 1;
        }
    }

    fn clear_table(&mut self) {
        self.write_code(CLEAR_CODE);
        self.bits = 9;
        // Marking every slot free, as FFmpeg does, by moving to a new generation.
        self.generation = self.generation.wrapping_add(1);
        if self.generation == 0 {
            for t in self.tab.iter_mut() {
                t.generation = u32::MAX;
            }
        }
        for i in 0..256 {
            let h = hash(0, i);
            self.tab[h] = Code { generation: self.generation, hash_prefix: LZW_PREFIX_EMPTY, code: i, suffix: i as u8 };
        }
        self.tabsize = 258;
    }

    /// `ff_lzw_encode`.
    pub fn encode(&mut self, input: &[u8]) {
        if self.last_code == LZW_PREFIX_EMPTY {
            self.clear_table();
        }
        for &c in input {
            let mut code = self.find_code(c, self.last_code);
            if self.tab[code].generation != self.generation {
                self.write_code(self.last_code);
                self.add_code(c, self.last_code, code);
                code = hash(0, c as i32);
            }
            self.last_code = self.tab[code].code;
            if self.tabsize >= self.maxcode - 1 {
                self.clear_table();
            }
        }
    }

    /// `ff_lzw_encode_flush`: ends the stream and returns its bytes.
    pub fn flush(&mut self) -> &[u8] {
        if self.last_code != -1 {
            self.write_code(self.last_code);
        }
        self.write_code(END_CODE);
        // GIF mode writes one more zero bit before padding to a byte.
        self.bit_count += 1;
        while self.bit_count >= 8 {
            self.out.push(self.bit_buf as u8);
            self.bit_buf >>= 8;
            self.bit_count -= 8;
        }
        if self.bit_count > 0 {
            self.out.push(self.bit_buf as u8);
            self.bit_buf = 0;
            self.bit_count = 0;
        }
        self.last_code = -1;
        &self.out
    }
}
