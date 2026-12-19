//! EBML (the binary format under Matroska and WebM): element IDs, variable-length numbers and
//! the small writing helpers the Matroska muxer and demuxer share.
//!
//! Follows FFmpeg's libavformat/matroska.h (the IDs), the `put_ebml_*` helpers of
//! libavformat/matroskaenc.c and the `ebml_read_*` functions of libavformat/matroskadec.c.
//! Rust port of FFmpeg (LGPL-2.1-or-later), see NOTICE.

#![allow(dead_code)]

// EBML header.
pub const EBML_ID_HEADER: u32 = 0x1A45DFA3;
pub const EBML_ID_EBMLVERSION: u32 = 0x4286;
pub const EBML_ID_EBMLREADVERSION: u32 = 0x42F7;
pub const EBML_ID_EBMLMAXIDLENGTH: u32 = 0x42F2;
pub const EBML_ID_EBMLMAXSIZELENGTH: u32 = 0x42F3;
pub const EBML_ID_DOCTYPE: u32 = 0x4282;
pub const EBML_ID_DOCTYPEVERSION: u32 = 0x4287;
pub const EBML_ID_DOCTYPEREADVERSION: u32 = 0x4285;
pub const EBML_ID_VOID: u32 = 0xEC;
pub const EBML_ID_CRC32: u32 = 0xBF;

// Level 0 and 1.
pub const ID_SEGMENT: u32 = 0x18538067;
pub const ID_INFO: u32 = 0x1549A966;
pub const ID_TRACKS: u32 = 0x1654AE6B;
pub const ID_CUES: u32 = 0x1C53BB6B;
pub const ID_TAGS: u32 = 0x1254C367;
pub const ID_SEEKHEAD: u32 = 0x114D9B74;
pub const ID_ATTACHMENTS: u32 = 0x1941A469;
pub const ID_CLUSTER: u32 = 0x1F43B675;
pub const ID_CHAPTERS: u32 = 0x1043A770;

// Info.
pub const ID_TIMECODESCALE: u32 = 0x2AD7B1;
pub const ID_DURATION: u32 = 0x4489;
pub const ID_TITLE: u32 = 0x7BA9;
pub const ID_WRITINGAPP: u32 = 0x5741;
pub const ID_MUXINGAPP: u32 = 0x4D80;
pub const ID_DATEUTC: u32 = 0x4461;
pub const ID_SEGMENTUID: u32 = 0x73A4;

// Tracks.
pub const ID_TRACKENTRY: u32 = 0xAE;
pub const ID_TRACKNUMBER: u32 = 0xD7;
pub const ID_TRACKUID: u32 = 0x73C5;
pub const ID_TRACKTYPE: u32 = 0x83;
pub const ID_TRACKVIDEO: u32 = 0xE0;
pub const ID_TRACKAUDIO: u32 = 0xE1;
pub const ID_CODECID: u32 = 0x86;
pub const ID_CODECPRIVATE: u32 = 0x63A2;
pub const ID_CODECNAME: u32 = 0x258688;
pub const ID_CODECDELAY: u32 = 0x56AA;
pub const ID_SEEKPREROLL: u32 = 0x56BB;
pub const ID_TRACKNAME: u32 = 0x536E;
pub const ID_TRACKLANGUAGE: u32 = 0x22B59C;
pub const ID_TRACKFLAGENABLED: u32 = 0xB9;
pub const ID_TRACKFLAGDEFAULT: u32 = 0x88;
pub const ID_TRACKFLAGFORCED: u32 = 0x55AA;
pub const ID_TRACKFLAGLACING: u32 = 0x9C;
pub const ID_TRACKDEFAULTDURATION: u32 = 0x23E383;
pub const ID_TRACKCONTENTENCODINGS: u32 = 0x6D80;
pub const ID_TRACKCONTENTENCODING: u32 = 0x6240;
pub const ID_TRACKTIMECODESCALE: u32 = 0x23314F;
pub const ID_TRACKMAXBLKADDID: u32 = 0x55EE;
pub const ID_TRACKBLKADDMAPPING: u32 = 0x41E4;

// Video.
pub const ID_VIDEOFRAMERATE: u32 = 0x2383E3;
pub const ID_VIDEODISPLAYWIDTH: u32 = 0x54B0;
pub const ID_VIDEODISPLAYHEIGHT: u32 = 0x54BA;
pub const ID_VIDEOPIXELWIDTH: u32 = 0xB0;
pub const ID_VIDEOPIXELHEIGHT: u32 = 0xBA;
pub const ID_VIDEOPIXELCROPB: u32 = 0x54AA;
pub const ID_VIDEOPIXELCROPT: u32 = 0x54BB;
pub const ID_VIDEOPIXELCROPL: u32 = 0x54CC;
pub const ID_VIDEOPIXELCROPR: u32 = 0x54DD;
pub const ID_VIDEODISPLAYUNIT: u32 = 0x54B2;
pub const ID_VIDEOFLAGINTERLACED: u32 = 0x9A;
pub const ID_VIDEOFIELDORDER: u32 = 0x9D;
pub const ID_VIDEOSTEREOMODE: u32 = 0x53B8;
pub const ID_VIDEOALPHAMODE: u32 = 0x53C0;
pub const ID_VIDEOCOLORSPACE: u32 = 0x2EB524;
pub const ID_VIDEOCOLOR: u32 = 0x55B0;
pub const ID_VIDEOCOLORMATRIXCOEFF: u32 = 0x55B1;
pub const ID_VIDEOCOLORBITSPERCHANNEL: u32 = 0x55B2;
pub const ID_VIDEOCOLORCHROMASITINGHORZ: u32 = 0x55B7;
pub const ID_VIDEOCOLORCHROMASITINGVERT: u32 = 0x55B8;
pub const ID_VIDEOCOLORRANGE: u32 = 0x55B9;
pub const ID_VIDEOCOLORTRANSFERCHARACTERISTICS: u32 = 0x55BA;
pub const ID_VIDEOCOLORPRIMARIES: u32 = 0x55BB;
pub const ID_VIDEOCOLORMAXCLL: u32 = 0x55BC;
pub const ID_VIDEOCOLORMAXFALL: u32 = 0x55BD;

// Audio.
pub const ID_AUDIOSAMPLINGFREQ: u32 = 0xB5;
pub const ID_AUDIOOUTSAMPLINGFREQ: u32 = 0x78B5;
pub const ID_AUDIOBITDEPTH: u32 = 0x6264;
pub const ID_AUDIOCHANNELS: u32 = 0x9F;

// ContentEncoding.
pub const ID_ENCODINGORDER: u32 = 0x5031;
pub const ID_ENCODINGSCOPE: u32 = 0x5032;
pub const ID_ENCODINGTYPE: u32 = 0x5033;
pub const ID_ENCODINGCOMPRESSION: u32 = 0x5034;
pub const ID_ENCODINGCOMPALGO: u32 = 0x4254;
pub const ID_ENCODINGCOMPSETTINGS: u32 = 0x4255;
pub const ID_ENCODINGENCRYPTION: u32 = 0x5035;

// Cues.
pub const ID_POINTENTRY: u32 = 0xBB;
pub const ID_CUETIME: u32 = 0xB3;
pub const ID_CUETRACKPOSITION: u32 = 0xB7;
pub const ID_CUETRACK: u32 = 0xF7;
pub const ID_CUECLUSTERPOSITION: u32 = 0xF1;
pub const ID_CUERELATIVEPOSITION: u32 = 0xF0;
pub const ID_CUEDURATION: u32 = 0xB2;

// Tags.
pub const ID_TAG: u32 = 0x7373;
pub const ID_SIMPLETAG: u32 = 0x67C8;
pub const ID_TAGNAME: u32 = 0x45A3;
pub const ID_TAGSTRING: u32 = 0x4487;
pub const ID_TAGLANG: u32 = 0x447A;
pub const ID_TAGTARGETS: u32 = 0x63C0;
pub const ID_TAGTARGETS_TRACKUID: u32 = 0x63C5;

// SeekHead.
pub const ID_SEEKENTRY: u32 = 0x4DBB;
pub const ID_SEEKID: u32 = 0x53AB;
pub const ID_SEEKPOSITION: u32 = 0x53AC;

// Cluster.
pub const ID_CLUSTERTIMECODE: u32 = 0xE7;
pub const ID_CLUSTERPOSITION: u32 = 0xA7;
pub const ID_CLUSTERPREVSIZE: u32 = 0xAB;
pub const ID_BLOCKGROUP: u32 = 0xA0;
pub const ID_BLOCKADDITIONS: u32 = 0x75A1;
pub const ID_SIMPLEBLOCK: u32 = 0xA3;
pub const ID_BLOCK: u32 = 0xA1;
pub const ID_BLOCKDURATION: u32 = 0x9B;
pub const ID_BLOCKREFERENCE: u32 = 0xFB;
pub const ID_DISCARDPADDING: u32 = 0x75A2;

/// An EBML size meaning "unknown" (FFmpeg's `EBML_UNKNOWN_LENGTH`).
pub const UNKNOWN_SIZE: u64 = u64::MAX;

/// Bytes of an element ID (FFmpeg's `ebml_id_size`).
pub fn id_size(id: u32) -> usize {
    ((32 - id.max(1).leading_zeros()) as usize).div_ceil(8)
}

/// Bytes an EBML number needs (FFmpeg's `ebml_num_size`).
pub fn num_size(mut num: u64) -> usize {
    let mut bytes = 0;
    loop {
        bytes += 1;
        num >>= 7;
        if num == 0 {
            return bytes;
        }
    }
}

/// Bytes the size field of a `length`-byte payload needs (FFmpeg's `ebml_length_size`).
pub fn length_size(length: u64) -> usize {
    num_size(length + 1)
}

/// Bytes of an unsigned integer element's payload (FFmpeg's `uint_size`).
pub fn uint_size(mut val: u64) -> usize {
    let mut bytes = 0;
    loop {
        bytes += 1;
        val >>= 8;
        if val == 0 {
            return bytes;
        }
    }
}

/// Bytes of a signed integer element's payload (FFmpeg's `sint_size`).
pub fn sint_size(val: i64) -> usize {
    let tmp = 2u64.wrapping_mul(if val < 0 { (val ^ -1) as u64 } else { val as u64 });
    uint_size(tmp)
}

/// An in-memory EBML writer: FFmpeg's `put_ebml_*` on a dynamic buffer.
#[derive(Debug, Default, Clone)]
pub struct EbmlBuf {
    pub data: Vec<u8>,
}

/// An open master element ([`EbmlBuf::start_master`]).
#[derive(Debug, Clone, Copy)]
pub struct Master {
    /// Offset of the first byte of the master's payload.
    pub pos: usize,
    pub size_bytes: usize,
}

impl EbmlBuf {
    pub fn new() -> EbmlBuf {
        EbmlBuf::default()
    }

    pub fn len(&self) -> usize {
        self.data.len()
    }

    pub fn is_empty(&self) -> bool {
        self.data.is_empty()
    }

    pub fn put_u8(&mut self, b: u8) {
        self.data.push(b);
    }

    pub fn put_bytes(&mut self, b: &[u8]) {
        self.data.extend_from_slice(b);
    }

    pub fn put_id(&mut self, id: u32) {
        let n = id_size(id);
        for i in (0..n).rev() {
            self.data.push((id >> (i * 8)) as u8);
        }
    }

    /// `num` as an EBML number on exactly `bytes` bytes (FFmpeg's `put_ebml_num`).
    pub fn put_num(&mut self, num: u64, bytes: usize) {
        let num = num | (1u64 << (bytes * 7));
        for i in (0..bytes).rev() {
            self.data.push((num >> (i * 8)) as u8);
        }
    }

    /// A size field; `bytes == 0` means as few as possible (FFmpeg's `put_ebml_length`).
    pub fn put_length(&mut self, length: u64, bytes: usize) {
        let needed = length_size(length);
        let bytes = if bytes == 0 { needed } else { bytes.max(needed) };
        self.put_num(length, bytes);
    }

    /// An "unknown" size on `bytes` bytes (FFmpeg's `put_ebml_size_unknown`).
    pub fn put_size_unknown(&mut self, bytes: usize) {
        self.data.push((0x1ffu32 >> bytes) as u8);
        for _ in 1..bytes {
            self.data.push(0xff);
        }
    }

    pub fn put_uint(&mut self, id: u32, val: u64) {
        let bytes = uint_size(val);
        self.put_id(id);
        self.put_length(bytes as u64, 0);
        for i in (0..bytes).rev() {
            self.data.push((val >> (i * 8)) as u8);
        }
    }

    pub fn put_sint(&mut self, id: u32, val: i64) {
        let bytes = sint_size(val);
        self.put_id(id);
        self.put_length(bytes as u64, 0);
        for i in (0..bytes).rev() {
            self.data.push(((val as u64) >> (i * 8)) as u8);
        }
    }

    /// An 8-byte UID (FFmpeg's `put_ebml_uid`).
    pub fn put_uid(&mut self, id: u32, uid: u64) {
        self.put_id(id);
        self.put_length(8, 0);
        self.data.extend_from_slice(&uid.to_be_bytes());
    }

    pub fn put_float(&mut self, id: u32, val: f64) {
        self.put_id(id);
        self.put_length(8, 0);
        self.data.extend_from_slice(&val.to_bits().to_be_bytes());
    }

    pub fn put_binary(&mut self, id: u32, buf: &[u8]) {
        self.put_id(id);
        self.put_length(buf.len() as u64, 0);
        self.data.extend_from_slice(buf);
    }

    pub fn put_string(&mut self, id: u32, s: &str) {
        self.put_binary(id, s.as_bytes());
    }

    /// A Void element taking exactly `size` (>= 2) bytes (FFmpeg's `put_ebml_void`).
    pub fn put_void(&mut self, size: usize) {
        debug_assert!(size >= 2);
        self.put_id(EBML_ID_VOID);
        let size = if size < 10 {
            let s = size - 2;
            self.put_length(s as u64, 0);
            s
        } else {
            let s = size - 9;
            self.put_length(s as u64, 8);
            s
        };
        self.data.resize(self.data.len() + size, 0);
    }

    /// Opens a master whose size is patched in by [`EbmlBuf::end_master`]
    /// (FFmpeg's `start_ebml_master`).
    pub fn start_master(&mut self, id: u32, expected_size: u64) -> Master {
        let bytes = if expected_size != 0 { length_size(expected_size) } else { 8 };
        self.put_id(id);
        self.put_size_unknown(bytes);
        Master { pos: self.data.len(), size_bytes: bytes }
    }

    pub fn end_master(&mut self, m: Master) {
        let len = (self.data.len() - m.pos) as u64;
        self.patch_num(m.pos - m.size_bytes, len, m.size_bytes);
    }

    /// Overwrites an EBML number at `at`.
    pub fn patch_num(&mut self, at: usize, num: u64, bytes: usize) {
        let mut tmp = EbmlBuf::new();
        tmp.put_num(num, bytes);
        self.data[at..at + bytes].copy_from_slice(&tmp.data);
    }
}

/// Reads an EBML number from the start of `b`: `(value, bytes)`, the length marker removed.
/// `None` when `b` is too short or the first byte is invalid (0, or longer than `max_size`).
pub fn read_num(b: &[u8], max_size: usize) -> Option<(u64, usize)> {
    let first = *b.first()?;
    if first == 0 {
        return None;
    }
    let len = first.leading_zeros() as usize + 1;
    if len > max_size || b.len() < len {
        return None;
    }
    let mut v = (first as u64) & ((1u64 << (8 - len)) - 1);
    for &x in &b[1..len] {
        v = (v << 8) | x as u64;
    }
    Some((v, len))
}

/// Reads a size field: [`UNKNOWN_SIZE`] for the all-ones form (FFmpeg's `ebml_read_length`).
pub fn read_length(b: &[u8]) -> Option<(u64, usize)> {
    let (v, n) = read_num(b, 8)?;
    if v + 1 == 1u64 << (7 * n) { Some((UNKNOWN_SIZE, n)) } else { Some((v, n)) }
}

/// Reads an element ID (the length marker kept, up to 4 bytes).
pub fn read_id(b: &[u8]) -> Option<(u32, usize)> {
    let first = *b.first()?;
    if first == 0 {
        return None;
    }
    let len = first.leading_zeros() as usize + 1;
    if len > 4 || b.len() < len {
        return None;
    }
    let mut v = 0u32;
    for &x in &b[..len] {
        v = (v << 8) | x as u32;
    }
    Some((v, len))
}

/// A signed EBML number (EBML lacing; FFmpeg's `matroska_ebmlnum_sint`).
pub fn read_signed_num(b: &[u8]) -> Option<(i64, usize)> {
    let (unum, n) = read_num(b, 8)?;
    // Subtract half of the range: 2^(7n-1) - 1.
    let bias = (1i64 << (7 * n - 1)) - 1;
    Some((unum as i64 - bias, n))
}

/// The value of an unsigned integer element (big-endian, up to 8 bytes).
pub fn uint_value(b: &[u8]) -> Option<u64> {
    if b.len() > 8 {
        return None;
    }
    Some(b.iter().fold(0u64, |v, &x| (v << 8) | x as u64))
}

/// The value of a signed integer element.
pub fn sint_value(b: &[u8]) -> Option<i64> {
    if b.len() > 8 {
        return None;
    }
    if b.is_empty() {
        return Some(0);
    }
    let mut v = if b[0] & 0x80 != 0 { -1i64 } else { 0 };
    for &x in b {
        v = (v << 8) | x as i64;
    }
    Some(v)
}

/// The value of a float element (4 or 8 bytes; 0 bytes reads as 0).
pub fn float_value(b: &[u8]) -> Option<f64> {
    match b.len() {
        0 => Some(0.0),
        4 => Some(f32::from_bits(u32::from_be_bytes(b.try_into().ok()?)) as f64),
        8 => Some(f64::from_bits(u64::from_be_bytes(b.try_into().ok()?))),
        _ => None,
    }
}

/// A string element's value: up to the first NUL, invalid UTF-8 replaced.
pub fn string_value(b: &[u8]) -> String {
    let end = b.iter().position(|&c| c == 0).unwrap_or(b.len());
    String::from_utf8_lossy(&b[..end]).into_owned()
}

/// Iterates over the child elements of a master's payload: `(id, payload)`. Stops (and sets
/// `damaged`) at the first element that does not fit.
pub struct Children<'a> {
    data: &'a [u8],
    pos: usize,
    pub damaged: bool,
}

pub fn children(data: &[u8]) -> Children<'_> {
    Children { data, pos: 0, damaged: false }
}

impl<'a> Iterator for Children<'a> {
    type Item = (u32, &'a [u8]);

    fn next(&mut self) -> Option<(u32, &'a [u8])> {
        if self.pos >= self.data.len() {
            return None;
        }
        let rest = &self.data[self.pos..];
        let Some((id, il)) = read_id(rest) else {
            self.damaged = true;
            return None;
        };
        let Some((size, sl)) = read_length(&rest[il..]) else {
            self.damaged = true;
            return None;
        };
        let start = il + sl;
        let avail = (rest.len() - start) as u64;
        // An unknown size inside a master read whole means "to the end of the parent".
        let size = if size == UNKNOWN_SIZE { avail } else { size };
        if size > avail {
            self.damaged = true;
            return None;
        }
        let payload = &rest[start..start + size as usize];
        self.pos += start + size as usize;
        Some((id, payload))
    }
}

fn gcd(mut a: i64, mut b: i64) -> i64 {
    while b != 0 {
        let t = a % b;
        a = b;
        b = t;
    }
    a
}

/// The closest fraction to `num / den` with both terms at most `max` (FFmpeg's `av_reduce`,
/// libavutil/rational.c). Returns `(num, den)`.
pub fn av_reduce(num: i64, den: i64, max: i64) -> (i64, i64) {
    let (mut a0n, mut a0d) = (0i64, 1i64);
    let (mut a1n, mut a1d) = (1i64, 0i64);
    let sign = (num < 0) ^ (den < 0);
    let (mut num, mut den) = (num.unsigned_abs() as i64, den.unsigned_abs() as i64);
    let g = gcd(num, den);
    if g != 0 {
        num /= g;
        den /= g;
    }
    if num <= max && den <= max {
        a1n = num;
        a1d = den;
        den = 0;
    }
    while den != 0 {
        let x = num / den;
        let next_den = num - den * x;
        let a2n = x.saturating_mul(a1n).saturating_add(a0n);
        let a2d = x.saturating_mul(a1d).saturating_add(a0d);
        if a2n > max || a2d > max {
            let mut x = x;
            if a1n != 0 {
                x = (max - a0n) / a1n;
            }
            if a1d != 0 {
                x = x.min((max - a0d) / a1d);
            }
            if (den as i128) * (2 * x as i128 * a1d as i128 + a0d as i128) > num as i128 * a1d as i128 {
                a1n = x * a1n + a0n;
                a1d = x * a1d + a0d;
            }
            break;
        }
        a0n = a1n;
        a0d = a1d;
        a1n = a2n;
        a1d = a2d;
        num = den;
        den = next_den;
    }
    (if sign { -a1n } else { a1n }, a1d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mkv_ebml_reduce() {
        assert_eq!(av_reduce(1_000_000_000, 33_333_333, 30000), (30, 1));
        assert_eq!(av_reduce(1_000_000_000, 33_366_666, 30000), (30000, 1001));
        assert_eq!(av_reduce(1_000_000_000, 40_000_000, 30000), (25, 1));
        assert_eq!(av_reduce(6, 4, 100), (3, 2));
    }

    #[test]
    fn mkv_ebml_numbers() {
        assert_eq!(id_size(0xEC), 1);
        assert_eq!(id_size(0x1A45DFA3), 4);
        assert_eq!(length_size(126), 1);
        assert_eq!(length_size(127), 2);
        let mut b = EbmlBuf::new();
        b.put_uint(0xD7, 300);
        assert_eq!(b.data, [0xD7, 0x82, 0x01, 0x2C]);
        let mut b = EbmlBuf::new();
        b.put_void(11);
        assert_eq!(b.data.len(), 11);
        assert_eq!(read_length(&[0xFF]), Some((UNKNOWN_SIZE, 1)));
        assert_eq!(read_length(&[0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]), Some((UNKNOWN_SIZE, 8)));
        assert_eq!(read_num(&[0x40, 0x02], 8), Some((2, 2)));
        assert_eq!(read_num(&[0x00], 8), None);
        assert_eq!(sint_size(-1), 1);
        assert_eq!(sint_size(-129), 2);
        assert_eq!(sint_size(127), 1);
        assert_eq!(sint_size(128), 2);
        assert_eq!(sint_value(&[0xFF, 0x7F]), Some(-129));
        assert_eq!(read_signed_num(&[0xBF]), Some((0, 1)));
    }
}
