//! MSB-first bit writer for the AAC bitstream.
//!
//! Follows FFmpeg n9.1 libavcodec/put_bits.h (put_bits, put_sbits, align_put_bits,
//! flush_put_bits, put_bits_count). Rust port of FFmpeg (LGPL-2.1-or-later), see NOTICE.

#[derive(Debug, Default, Clone)]
pub(crate) struct BitWriter {
    data: Vec<u8>,
    acc: u64,
    acc_bits: u32,
}

impl BitWriter {
    pub(crate) fn with_capacity(bytes: usize) -> BitWriter {
        BitWriter { data: Vec::with_capacity(bytes), acc: 0, acc_bits: 0 }
    }

    /// Start over, keeping the allocation (FFmpeg's init_put_bits).
    pub(crate) fn reset(&mut self) {
        self.data.clear();
        self.acc = 0;
        self.acc_bits = 0;
    }

    /// Write the low `n` bits of `v` (n <= 32).
    #[inline]
    pub(crate) fn put(&mut self, n: u32, v: u32) {
        if n == 0 {
            return;
        }
        debug_assert!(n <= 32);
        let mask = if n == 32 { u32::MAX as u64 } else { (1u64 << n) - 1 };
        self.acc = (self.acc << n) | (v as u64 & mask);
        self.acc_bits += n;
        while self.acc_bits >= 8 {
            self.acc_bits -= 8;
            self.data.push((self.acc >> self.acc_bits) as u8);
        }
        self.acc &= (1u64 << self.acc_bits) - 1;
    }

    /// put_sbits: the low `n` bits of a signed value.
    #[inline]
    pub(crate) fn put_signed(&mut self, n: u32, v: i32) {
        self.put(n, v as u32);
    }

    /// Bits written so far.
    #[inline]
    pub(crate) fn count(&self) -> usize {
        self.data.len() * 8 + self.acc_bits as usize
    }

    /// Pad with zero bits to the next byte boundary.
    pub(crate) fn align(&mut self) {
        let pad = (8 - self.acc_bits % 8) % 8;
        self.put(pad, 0);
    }

    /// The bytes written, padded to a whole byte.
    pub(crate) fn bytes(&mut self) -> &[u8] {
        self.align();
        &self.data
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_msb_first() {
        let mut b = BitWriter::with_capacity(4);
        b.put(3, 0b101);
        b.put(5, 0b10011);
        b.put(4, 0xF);
        assert_eq!(b.count(), 12);
        assert_eq!(b.bytes(), &[0b1011_0011, 0xF0]);
        b.reset();
        b.put_signed(4, -1);
        assert_eq!(b.bytes(), &[0xF0]);
    }
}
