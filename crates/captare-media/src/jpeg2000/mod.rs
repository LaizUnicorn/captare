//! Rust port of OpenJPEG 2.5.3 (BSD-2-Clause, Copyright (c) 2002-2014 Universite catholique de Louvain (UCL), Belgium; Copyright (c) 2002-2014 Professor Benoit Macq; and the other OpenJPEG authors), see NOTICE.
//! JPEG 2000 decoder entry point: the public image types, input detection and the byte stream.
//!
//! The decoder follows OpenJPEG's decode path (`opj_read_header` + `opj_decode` +
//! `opj_end_decompress` with default parameters) closely enough that the decoded samples are
//! bit-for-bit the same as OpenJPEG's on x86-64 (SSE2 code paths, MSVC float conversions).
//! It covers all of Part 1; HTJ2K code blocks (Part 15) are refused.

use anyhow::{bail, Result};

mod codestream;
mod dwt;
mod jp2;
mod mct;
mod pi;
mod t1;
mod t1_luts;
mod t2;
mod tcd;

#[cfg(test)]
mod tests;

/// Colour space of a decoded image, as OpenJPEG's `OPJ_COLOR_SPACE`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColorSpace {
    /// -1: not supported by the library (also JP2 files without a usable `colr` box).
    Unknown,
    /// 0: not specified in the codestream (raw J2K codestreams).
    Unspecified,
    /// 1: sRGB.
    Srgb,
    /// 2: greyscale.
    Gray,
    /// 3: sYCC.
    Sycc,
    /// 4: e-YCC.
    Eycc,
    /// 5: CMYK.
    Cmyk,
}

impl ColorSpace {
    /// The numeric value OpenJPEG uses for this colour space.
    pub fn to_i32(self) -> i32 {
        match self {
            ColorSpace::Unknown => -1,
            ColorSpace::Unspecified => 0,
            ColorSpace::Srgb => 1,
            ColorSpace::Gray => 2,
            ColorSpace::Sycc => 3,
            ColorSpace::Eycc => 4,
            ColorSpace::Cmyk => 5,
        }
    }
}

/// One decoded image component (`opj_image_comp_t`).
#[derive(Debug, Clone)]
pub struct Component {
    /// Horizontal subsampling factor.
    pub dx: u32,
    /// Vertical subsampling factor.
    pub dy: u32,
    /// Width in samples.
    pub w: u32,
    /// Height in samples.
    pub h: u32,
    /// Horizontal offset on the component grid.
    pub x0: u32,
    /// Vertical offset on the component grid.
    pub y0: u32,
    /// Bit depth.
    pub prec: u32,
    /// Whether the samples are signed.
    pub sgnd: bool,
    /// Alpha channel type from the JP2 `cdef` box (0: colour, 1: opacity, 2: premultiplied).
    pub alpha: u16,
    /// `w * h` samples, row by row.
    pub data: Vec<i32>,
}

/// A decoded image (`opj_image_t`).
#[derive(Debug, Clone)]
pub struct Image {
    /// Left edge of the image area on the reference grid.
    pub x0: u32,
    /// Top edge of the image area on the reference grid.
    pub y0: u32,
    /// Right edge (exclusive) of the image area on the reference grid.
    pub x1: u32,
    /// Bottom edge (exclusive) of the image area on the reference grid.
    pub y1: u32,
    /// Colour space.
    pub color_space: ColorSpace,
    /// The components.
    pub comps: Vec<Component>,
    /// The ICC profile from a JP2 `colr` box (method 2), if any.
    pub icc: Option<Vec<u8>>,
}

/// JP2 file or raw J2K codestream (detected from the first bytes). `max_pixels` limits the image
/// (x1-x0)*(y1-y0) and every component's w*h BEFORE any sample memory is taken; refuse with an
/// error above it.
pub fn decode(data: &[u8], max_pixels: u64) -> Result<Image> {
    if data.len() >= 4 && data[0] == 0xFF && data[1] == 0x4F {
        let mut stream = Stream::new(data);
        let mut cs = codestream::Codestream::new(max_pixels);
        cs.read_header(&mut stream)?;
        let mut image = cs.decode(&mut stream)?;
        image.color_space = ColorSpace::Unspecified;
        Ok(image)
    } else {
        jp2::decode_jp2(data, max_pixels)
    }
}

/// The input stream, with the semantics of OpenJPEG's file stream over a fixed buffer.
pub(crate) struct Stream<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Stream<'a> {
    pub(crate) fn new(data: &'a [u8]) -> Self {
        Stream { data, pos: 0 }
    }

    /// `opj_stream_get_number_byte_left`.
    pub(crate) fn bytes_left(&self) -> u64 {
        (self.data.len() - self.pos) as u64
    }

    /// `opj_stream_tell`.
    pub(crate) fn tell(&self) -> u64 {
        self.pos as u64
    }

    /// `opj_stream_read_data`: up to `n` bytes; `None` stands for OpenJPEG's `(size_t)-1`
    /// (nothing left while bytes were asked for).
    pub(crate) fn read(&mut self, n: usize) -> Option<&'a [u8]> {
        let left = self.data.len() - self.pos;
        if n == 0 {
            return Some(&self.data[self.pos..self.pos]);
        }
        if left == 0 {
            return None;
        }
        let take = n.min(left);
        let out = &self.data[self.pos..self.pos + take];
        self.pos += take;
        Some(out)
    }

    /// A read that must return exactly `n` bytes (`opj_stream_read_data(..) != n` is a failure).
    pub(crate) fn read_exact(&mut self, n: usize) -> Option<&'a [u8]> {
        match self.read(n) {
            Some(s) if s.len() == n => Some(s),
            _ => None,
        }
    }

    /// `opj_stream_skip` forwards: returns the number of bytes skipped, or -1 when nothing could
    /// be skipped although bytes were asked for. A short skip stops at the end.
    pub(crate) fn skip(&mut self, n: u64) -> i64 {
        let left = (self.data.len() - self.pos) as u64;
        if n == 0 {
            return 0;
        }
        if left == 0 {
            return -1;
        }
        let take = n.min(left);
        self.pos += take as usize;
        take as i64
    }

    /// `opj_stream_seek` (absolute).
    pub(crate) fn seek(&mut self, pos: u64) -> bool {
        if pos > self.data.len() as u64 {
            self.pos = self.data.len();
            return false;
        }
        self.pos = pos as usize;
        true
    }
}

/// Big-endian read of `n` (1..=4) bytes, as `opj_read_bytes`. Bytes past the slice read as 0.
pub(crate) fn read_be(data: &[u8], off: usize, n: usize) -> u32 {
    let mut v = 0u32;
    for i in 0..n {
        v = (v << 8) | u32::from(data.get(off + i).copied().unwrap_or(0));
    }
    v
}

/// Checks a pixel count against the caller's limit.
pub(crate) fn check_pixels(what: &str, w: u64, h: u64, max_pixels: u64) -> Result<()> {
    match w.checked_mul(h) {
        Some(n) if n <= max_pixels => Ok(()),
        _ => bail!("the picture is too large: JPEG 2000 {what} of {w}x{h} (at most {max_pixels} pixels)"),
    }
}

/// A zeroed sample buffer, failing with an error instead of aborting when memory runs out.
pub(crate) fn zeroed_samples(n: usize) -> Result<Vec<i32>> {
    let mut v = Vec::new();
    if v.try_reserve_exact(n).is_err() {
        bail!("JPEG 2000: not enough memory for {n} samples");
    }
    v.resize(n, 0);
    Ok(v)
}
