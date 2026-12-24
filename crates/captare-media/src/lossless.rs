//! Captare's own lossless recording file, kept while an animated GIF / APNG / WebP is being
//! recorded and turned into the final picture afterwards (FFmpeg used x264 in lossless 4:4:4
//! mode for this; Media Foundation cannot decode that, and an exact copy of the screen is
//! simpler and smaller to keep here).
//!
//! Layout, all little-endian:
//! - `CAPTLSS1`, width u32, height u32, frame rate numerator u32, denominator u32;
//! - per frame: pts i64 (in frames), compressed length u32, zstd of the frame's BGRA bytes
//!   XOR the previous frame's (the first frame XOR zeros). Unchanged screens compress to
//!   almost nothing.

use std::io::{BufReader, BufWriter, Read, Write};
use std::path::Path;

use anyhow::{Context, Result, bail};

use crate::types::{Rational, VideoFrame};

const MAGIC: &[u8; 8] = b"CAPTLSS1";
/// Fast: recording must keep up with the screen.
const LEVEL: i32 = 1;

pub struct LosslessWriter<W: Write> {
    out: W,
    width: u32,
    height: u32,
    prev: Vec<u8>,
    delta: Vec<u8>,
    zstd: zstd::bulk::Compressor<'static>,
    frames: u64,
}

impl LosslessWriter<BufWriter<std::fs::File>> {
    pub fn create(path: &Path, width: u32, height: u32, rate: Rational) -> Result<Self> {
        let f = std::fs::File::create(path).with_context(|| format!("creating {}", path.display()))?;
        LosslessWriter::new(BufWriter::with_capacity(1 << 20, f), width, height, rate)
    }
}

impl<W: Write> LosslessWriter<W> {
    pub fn new(mut out: W, width: u32, height: u32, rate: Rational) -> Result<Self> {
        if width == 0 || height == 0 || rate.num <= 0 || rate.den <= 0 {
            bail!("bad picture size or frame rate");
        }
        out.write_all(MAGIC)?;
        for v in [width, height, rate.num as u32, rate.den as u32] {
            out.write_all(&v.to_le_bytes())?;
        }
        let n = (width as usize).checked_mul(height as usize).and_then(|p| p.checked_mul(4)).ok_or_else(|| anyhow::anyhow!("bad picture size"))?;
        let mut prev = Vec::new();
        prev.try_reserve_exact(n).map_err(|_| anyhow::anyhow!("not enough memory for the lossless recording"))?;
        prev.resize(n, 0);
        let mut delta = Vec::new();
        delta.try_reserve_exact(n).map_err(|_| anyhow::anyhow!("not enough memory for the lossless recording"))?;
        delta.resize(n, 0);
        Ok(LosslessWriter { out, width, height, prev, delta, zstd: zstd::bulk::Compressor::new(LEVEL)?, frames: 0 })
    }

    /// One BGRA picture (`width * height * 4` bytes, rows packed) shown at frame `pts`.
    pub fn write(&mut self, bgra: &[u8], pts: i64) -> Result<()> {
        if bgra.len() != self.prev.len() {
            bail!("a picture of {} bytes, {} expected", bgra.len(), self.prev.len());
        }
        for ((d, a), b) in self.delta.iter_mut().zip(bgra).zip(&self.prev) {
            *d = a ^ b;
        }
        let packed = self.zstd.compress(&self.delta)?;
        self.out.write_all(&pts.to_le_bytes())?;
        self.out.write_all(&(packed.len() as u32).to_le_bytes())?;
        self.out.write_all(&packed)?;
        self.prev.copy_from_slice(bgra);
        self.frames += 1;
        Ok(())
    }

    pub fn frames(&self) -> u64 {
        self.frames
    }

    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    pub fn finish(mut self) -> Result<W> {
        self.out.flush()?;
        Ok(self.out)
    }
}

pub struct LosslessReader<R: Read> {
    input: R,
    pub width: u32,
    pub height: u32,
    pub rate: Rational,
    cur: Vec<u8>,
    packed: Vec<u8>,
    zstd: zstd::bulk::Decompressor<'static>,
}

impl LosslessReader<BufReader<std::fs::File>> {
    pub fn open(path: &Path) -> Result<Self> {
        let f = std::fs::File::open(path).with_context(|| format!("opening {}", path.display()))?;
        LosslessReader::new(BufReader::with_capacity(1 << 20, f))
    }
}

/// Whether `path` starts like a lossless recording.
pub fn is_lossless(path: &Path) -> bool {
    let mut m = [0u8; 8];
    std::fs::File::open(path).and_then(|mut f| f.read_exact(&mut m)).is_ok() && &m == MAGIC
}

impl<R: Read> LosslessReader<R> {
    pub fn new(mut input: R) -> Result<Self> {
        let mut h = [0u8; 24];
        input.read_exact(&mut h).context("not a Captare lossless recording")?;
        if &h[..8] != MAGIC {
            bail!("not a Captare lossless recording");
        }
        let v = |i: usize| u32::from_le_bytes(h[i..i + 4].try_into().unwrap());
        let (width, height, num, den) = (v(8), v(12), v(16), v(20));
        // Cap pixel count to avoid OOM aborts from crafted headers (16384x8192 BGRA ~ 512 MiB).
        const MAX_PIXELS: u64 = 128 * 1024 * 1024;
        if width == 0 || height == 0 || width > 32768 || height > 32768 || u64::from(width) * u64::from(height) > MAX_PIXELS || num == 0 || den == 0 {
            bail!("a damaged lossless recording");
        }
        let bytes = (width as usize).checked_mul(height as usize).and_then(|p| p.checked_mul(4)).ok_or_else(|| anyhow::anyhow!("a damaged lossless recording"))?;
        let mut cur = Vec::new();
        cur.try_reserve_exact(bytes).map_err(|_| anyhow::anyhow!("not enough memory for the lossless recording"))?;
        cur.resize(bytes, 0);
        Ok(LosslessReader {
            input,
            width,
            height,
            rate: Rational::new(num as i64, den as i64),
            cur,
            packed: Vec::new(),
            zstd: zstd::bulk::Decompressor::new()?,
        })
    }

    /// The next picture and its frame number; `None` at the end. A recording cut short (the
    /// program was stopped mid-write) ends at its last whole picture.
    #[allow(clippy::should_implement_trait)] // fallible, and lends its buffer: not an Iterator
    pub fn next(&mut self) -> Result<Option<(&[u8], i64)>> {
        let mut h = [0u8; 12];
        match self.input.read_exact(&mut h) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
            Err(e) => return Err(e.into()),
        }
        let pts = i64::from_le_bytes(h[..8].try_into().unwrap());
        let len = u32::from_le_bytes(h[8..].try_into().unwrap()) as usize;
        if len > self.cur.len() + (self.cur.len() >> 4) + 1024 {
            bail!("a damaged lossless recording");
        }
        self.packed.resize(len, 0);
        match self.input.read_exact(&mut self.packed) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
            Err(e) => return Err(e.into()),
        }
        let delta = self.zstd.decompress(&self.packed, self.cur.len()).context("a damaged lossless recording")?;
        if delta.len() != self.cur.len() {
            bail!("a damaged lossless recording");
        }
        for (c, d) in self.cur.iter_mut().zip(&delta) {
            *c ^= d;
        }
        Ok(Some((&self.cur, pts)))
    }

    /// The next picture as a frame (pts in frames of [`LosslessReader::rate`]).
    pub fn next_frame(&mut self) -> Result<Option<VideoFrame>> {
        let (w, h) = (self.width, self.height);
        Ok(self.next()?.map(|(px, pts)| VideoFrame::bgra(w, h, px.to_vec(), pts)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_exactly_and_survives_a_cut() {
        let (w, h) = (37u32, 21u32);
        let mut frames = Vec::new();
        let mut px = vec![0u8; (w * h * 4) as usize];
        for i in 0..10u32 {
            for (j, b) in px.iter_mut().enumerate() {
                if (j as u32 + i * 7).is_multiple_of(13) {
                    *b = b.wrapping_add((i * 31 + 1) as u8);
                }
            }
            frames.push(px.clone());
        }
        let mut wr = LosslessWriter::new(Vec::new(), w, h, Rational::new(15, 1)).unwrap();
        for (i, f) in frames.iter().enumerate() {
            wr.write(f, i as i64 * 2).unwrap();
        }
        assert!(wr.write(&[0; 3], 99).is_err());
        let bytes = wr.finish().unwrap();
        let mut rd = LosslessReader::new(&bytes[..]).unwrap();
        assert_eq!((rd.width, rd.height, rd.rate), (w, h, Rational::new(15, 1)));
        for (i, f) in frames.iter().enumerate() {
            let (got, pts) = rd.next().unwrap().unwrap();
            assert_eq!(got, &f[..]);
            assert_eq!(pts, i as i64 * 2);
        }
        assert!(rd.next().unwrap().is_none());
        // Cut mid-frame: the whole frames before it still read.
        let cut = &bytes[..bytes.len() - 5];
        let mut rd = LosslessReader::new(cut).unwrap();
        let mut n = 0;
        while rd.next().unwrap().is_some() {
            n += 1;
        }
        assert_eq!(n, 9);
        assert!(LosslessReader::new(&b"nonsense nonsense nonsense"[..]).is_err());
    }
}
