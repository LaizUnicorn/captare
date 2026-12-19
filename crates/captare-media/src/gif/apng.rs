//! Animated PNG: FFmpeg's APNG encoder (RGBA, or RGB24 for pictures without alpha, Paeth
//! prediction, the dispose/blend search per frame) and APNG muxer (acTL with frame count and plays, fcTL delays from pts).
//!
//! Follows FFmpeg's libavcodec/pngenc.c (APNG parts), libavcodec/apng.h and
//! libavformat/apngenc.c, with av_reduce from libavutil/rational.c.
//! Rust port of FFmpeg (LGPL-2.1-or-later), see NOTICE.
//!
//! Defaults ported: `pred=paeth`, zlib's default compression level, no interlacing, sample
//! aspect ratio unknown (pHYs 0/1, unit 0), no colour chunks (the frames carry none);
//! muxer `final_delay=0` (the last frame repeats the previous delay). Deflate is flate2's,
//! not zlib's, so the compressed bytes (and where sizes tie closely, the dispose/blend
//! choice) can differ from FFmpeg's while the decoded frames are the same.

use crate::types::{PixelFormat, Rational, VideoFrame};
use flate2::Compression;
use flate2::write::ZlibEncoder;
use std::io::{Seek, SeekFrom, Write};

const IOBUF_SIZE: usize = 4096;
const PNGSIG: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];

const DISPOSE_NONE: u8 = 0;
const DISPOSE_BACKGROUND: u8 = 1;
const DISPOSE_PREVIOUS: u8 = 2;
const BLEND_SOURCE: u8 = 0;
const BLEND_OVER: u8 = 1;

#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct Fctl {
    sequence_number: u32,
    width: u32,
    height: u32,
    x_offset: u32,
    y_offset: u32,
    delay_num: u16,
    delay_den: u16,
    dispose_op: u8,
    blend_op: u8,
}

fn chunk(out: &mut Vec<u8>, tag: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(tag);
    out.extend_from_slice(data);
    let mut h = crc32fast::Hasher::new();
    h.update(tag);
    h.update(data);
    out.extend_from_slice(&h.finalize().to_be_bytes());
}

fn fctl_bytes(f: &Fctl) -> [u8; 26] {
    let mut b = [0u8; 26];
    b[0..4].copy_from_slice(&f.sequence_number.to_be_bytes());
    b[4..8].copy_from_slice(&f.width.to_be_bytes());
    b[8..12].copy_from_slice(&f.height.to_be_bytes());
    b[12..16].copy_from_slice(&f.x_offset.to_be_bytes());
    b[16..20].copy_from_slice(&f.y_offset.to_be_bytes());
    b[20..22].copy_from_slice(&f.delay_num.to_be_bytes());
    b[22..24].copy_from_slice(&f.delay_den.to_be_bytes());
    b[24] = f.dispose_op;
    b[25] = f.blend_op;
    b
}

fn gcd(a: i64, b: i64) -> i64 {
    let (mut a, mut b) = (a.abs(), b.abs());
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a
}

/// `av_reduce`: the closest fraction with both terms at most `max`.
pub(crate) fn av_reduce(num: i64, den: i64, max: i64) -> (i64, i64, bool) {
    let (mut a0n, mut a0d) = (0i64, 1i64);
    let (mut a1n, mut a1d) = (1i64, 0i64);
    let sign = (num < 0) ^ (den < 0);
    let g = gcd(num, den);
    let (mut num, mut den) = (num.abs(), den.abs());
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
        let a2n = x * a1n + a0n;
        let a2d = x * a1d + a0d;
        if a2n > max || a2d > max {
            let mut x = x;
            if a1n != 0 {
                x = (max - a0n) / a1n;
            }
            if a1d != 0 {
                x = x.min((max - a0d) / a1d);
            }
            if den * (2 * x * a1d + a0d) > num * a1d {
                a1n = x * a1n + a0n;
                a1d = x * a1d + a0d;
            }
            break;
        }
        (a0n, a0d) = (a1n, a1d);
        (a1n, a1d) = (a2n, a2d);
        num = den;
        den = next_den;
    }
    (if sign { -a1n } else { a1n }, a1d, den == 0)
}

/// A frame's RGBA (or RGB) rows, `width * bpp` bytes each.
#[derive(Clone)]
struct Rgba {
    width: usize,
    height: usize,
    /// Bytes per pixel: 4 (RGBA) or 3 (RGB24).
    bpp: usize,
    data: Vec<u8>,
}

impl Rgba {
    fn from_bgra(f: &VideoFrame, bpp: usize) -> Rgba {
        assert_eq!(f.format, PixelFormat::Bgra, "APNG takes BGRA frames");
        let (w, h) = (f.width as usize, f.height as usize);
        let mut data = vec![0u8; w * h * bpp];
        for y in 0..h {
            let src = &f.planes[0][y * f.strides[0]..y * f.strides[0] + w * 4];
            for (d, s) in data[y * w * bpp..(y + 1) * w * bpp].chunks_exact_mut(bpp).zip(src.as_chunks::<4>().0) {
                d.copy_from_slice(&[s[2], s[1], s[0], s[3]][..bpp]);
            }
        }
        Rgba { width: w, height: h, bpp, data }
    }
}

/// `png_choose_filter` + `png_filter_row` for 8-bit RGBA / RGB (`bpp` 4 / 3) with Paeth (SUB on
/// the first row): `dst` gets the filter byte and `src.len()` filtered bytes.
fn filter_row(dst: &mut [u8], src: &[u8], top: Option<&[u8]>, bpp: usize) {
    #[allow(non_snake_case)]
    let BPP = bpp;
    let n = src.len();
    let (head, out) = dst.split_at_mut(1);
    match top {
        None => {
            head[0] = 1; // PNG_FILTER_VALUE_SUB
            out[..BPP.min(n)].copy_from_slice(&src[..BPP.min(n)]);
            for i in BPP..n {
                out[i] = src[i].wrapping_sub(src[i - BPP]);
            }
        }
        Some(top) => {
            head[0] = 4; // PNG_FILTER_VALUE_PAETH
            for i in 0..BPP.min(n) {
                out[i] = src[i].wrapping_sub(top[i]);
            }
            for i in BPP..n {
                let a = src[i - BPP] as i32;
                let b = top[i] as i32;
                let c = top[i - BPP] as i32;
                let p = b - c;
                let pc = a - c;
                let pa = p.abs();
                let pb = pc.abs();
                let pc = (p + pc).abs();
                let pred = if pa <= pb && pa <= pc {
                    a
                } else if pb <= pc {
                    b
                } else {
                    c
                };
                out[i] = src[i].wrapping_sub(pred as u8);
            }
        }
    }
}

/// `encode_frame`: the zlib stream of a picture (`w x h` at `stride` bytes per row).
fn deflate_image(data: &[u8], w: usize, h: usize, bpp: usize, level: u32, scratch: &mut Vec<u8>) -> Vec<u8> {
    deflate_image_capped(data, w, h, bpp, level, usize::MAX, scratch).expect("no size cap")
}

/// [`deflate_image`], given up (`None`) as soon as the stream reaches `cap` bytes: such a
/// candidate can't be the smallest any more, so its exact size doesn't matter.
fn deflate_image_capped(data: &[u8], w: usize, h: usize, bpp: usize, level: u32, cap: usize, scratch: &mut Vec<u8>) -> Option<Vec<u8>> {
    let row = w * bpp;
    let stride = row;
    scratch.clear();
    scratch.resize(h * (row + 1), 0);
    for (y, dst) in scratch.chunks_exact_mut(row + 1).enumerate() {
        let src = &data[y * stride..y * stride + row];
        let top = if y > 0 { Some(&data[(y - 1) * stride..(y - 1) * stride + row]) } else { None };
        filter_row(dst, src, top, bpp);
    }
    let mut z = ZlibEncoder::new(Vec::with_capacity((scratch.len() / 2 + 64).min(cap.saturating_add(64))), Compression::new(level));
    for piece in scratch.chunks(1 << 16) {
        z.write_all(piece).expect("deflate into memory");
        if z.get_ref().len() >= cap {
            return None;
        }
    }
    let out = z.finish().expect("deflate into memory");
    (out.len() < cap).then_some(out)
}

/// Writes the image data chunks as `png_write_image_data` does: IOBUF_SIZE pieces, IDAT for
/// the first frame and fdAT (with a sequence number) after it.
fn image_chunks(out: &mut Vec<u8>, z: &[u8], first: bool, seq: &mut u32) {
    for piece in z.chunks(IOBUF_SIZE) {
        if first {
            chunk(out, b"IDAT", piece);
        } else {
            let mut d = Vec::with_capacity(piece.len() + 4);
            d.extend_from_slice(&seq.to_be_bytes());
            d.extend_from_slice(piece);
            chunk(out, b"fdAT", &d);
            *seq += 1;
        }
    }
}

/// `apng_do_inverse_blend`: the part of `input` to encode over the disposed canvas `bg`, as
/// a tight RGBA picture, or `None` when the blend mode can't express it.
fn inverse_blend(bg: &Rgba, input: &Rgba, fctl: &mut Fctl) -> Option<Rgba> {
    let (w, h) = (input.width, input.height);
    let n = input.bpp;
    if fctl.blend_op != BLEND_SOURCE && n != 4 {
        return None; // "No alpha, so blending not possible"
    }
    let (mut lx, mut rx, mut ty, mut by) = (w, 0usize, h, 0usize);
    for y in 0..h {
        let a = &input.data[y * w * n..(y + 1) * w * n];
        let b = &bg.data[y * w * n..(y + 1) * w * n];
        if a == b {
            continue;
        }
        for x in 0..w {
            if a[x * n..x * n + n] == b[x * n..x * n + n] {
                continue;
            }
            lx = lx.min(x);
            if x >= rx {
                rx = x + 1;
            }
            ty = ty.min(y);
            if y >= by {
                by = y + 1;
            }
        }
    }
    if lx == w && rx == 0 {
        // APNG has no empty frames: a 1x1 one at the corner
        lx = 0;
        ty = 0;
        rx = 1;
        by = 1;
    }
    let ow = rx - lx;
    let oh = by - ty;
    let mut out = vec![0u8; ow * oh * n];
    for y in ty..by {
        let fg = &input.data[(y * w + lx) * n..(y * w + rx) * n];
        let o = &mut out[(y - ty) * ow * n..(y - ty + 1) * ow * n];
        if fctl.blend_op == BLEND_SOURCE {
            o.copy_from_slice(fg);
        } else {
            let bgr = &bg.data[(y * w + lx) * n..(y * w + rx) * n];
            for x in 0..ow {
                let f = &fg[x * n..x * n + n];
                let b = &bgr[x * n..x * n + n];
                if f == b {
                    o[x * n..x * n + n].fill(0);
                    continue;
                }
                if f[3] == 0xff || b[3] == 0 {
                    o[x * n..x * n + n].copy_from_slice(f);
                } else {
                    return None;
                }
            }
        }
    }
    fctl.width = ow as u32;
    fctl.height = oh as u32;
    fctl.x_offset = lx as u32;
    fctl.y_offset = ty as u32;
    Some(Rgba { width: ow, height: oh, bpp: n, data: out })
}

fn clear_rect(c: &mut Rgba, f: &Fctl) {
    let w = c.width;
    for y in f.y_offset as usize..(f.y_offset + f.height) as usize {
        let s = (y * w + f.x_offset as usize) * c.bpp;
        c.data[s..s + f.width as usize * c.bpp].fill(0);
    }
}

/// Writes an animated PNG frame by frame, as `-c:v apng -f apng -plays N` does.
pub struct ApngWriter<W: Write + Seek> {
    out: W,
    width: u32,
    height: u32,
    plays: u32,
    /// Bytes per pixel written: 4 (RGBA) or 3 (RGB24).
    bpp: usize,
    level: u32,
    // encoder (pngenc.c)
    frame_num: u64,
    sequence_number: u32,
    last_frame: Option<Rgba>,
    prev_frame: Option<Rgba>,
    last_frame_fctl: Fctl,
    /// The pending packet: its image data (after the fcTL), pts, duration.
    last_packet: Option<(Vec<u8>, i64, i64)>,
    scratch: Vec<u8>,
    // muxer (apngenc.c)
    extradata: Vec<u8>,
    actl_offset: Option<u64>,
    mux_frames: u32,
    prev_pkt: Option<(Fctl, Vec<u8>, i64)>,
    prev_delay: (u16, u16),
    time_base: Rational,
}

impl<W: Write + Seek> ApngWriter<W> {
    /// `plays`: 0 loops forever. The output must be seekable: the frame count in acTL is
    /// written at the end, as FFmpeg does on seekable outputs.
    pub fn new(mut out: W, width: u32, height: u32, plays: u32) -> anyhow::Result<ApngWriter<W>> {
        anyhow::ensure!(width > 0 && height > 0, "APNG of size {width}x{height}");
        out.write_all(&PNGSIG)?;
        Ok(ApngWriter {
            out,
            width,
            height,
            plays: plays.min(65535),
            bpp: 4,
            level: 6,
            frame_num: 0,
            sequence_number: 0,
            last_frame: None,
            prev_frame: None,
            last_frame_fctl: Fctl::default(),
            last_packet: None,
            scratch: Vec::new(),
            extradata: Vec::new(),
            actl_offset: None,
            mux_frames: 0,
            prev_pkt: None,
            prev_delay: (0, 0),
            time_base: Rational::new(1, 1),
        })
    }

    /// Writes RGB24 (PNG colour type 2) instead of RGBA: what FFmpeg's apng encoder gets for
    /// pictures without alpha. The frames' alpha is then ignored. Call before the first frame.
    pub fn rgb24(mut self) -> ApngWriter<W> {
        self.bpp = 3;
        self
    }

    /// One BGRA frame; `pts` and `duration` in `time_base` (the stream's, constant).
    pub fn write_frame(&mut self, frame: &VideoFrame, pts: i64, duration: i64, time_base: Rational) -> anyhow::Result<()> {
        anyhow::ensure!(frame.width == self.width && frame.height == self.height, "APNG frame size changed");
        self.time_base = time_base;
        let rgba = Rgba::from_bgra(frame, self.bpp);
        self.encode(Some((rgba, pts, duration)))
    }

    /// Writes the last frame, IEND and the final acTL; returns the output.
    pub fn finish(mut self) -> anyhow::Result<W> {
        anyhow::ensure!(self.frame_num > 0, "APNG without frames");
        self.encode(None)?;
        if self.prev_pkt.is_some() {
            self.flush_packet(None)?;
        }
        let mut iend = Vec::new();
        chunk(&mut iend, b"IEND", &[]);
        self.out.write_all(&iend)?;
        if let Some(off) = self.actl_offset {
            let end = self.out.stream_position()?;
            self.out.seek(SeekFrom::Start(off))?;
            let mut b = Vec::new();
            let mut d = [0u8; 8];
            d[..4].copy_from_slice(&self.mux_frames.to_be_bytes());
            d[4..].copy_from_slice(&self.plays.to_be_bytes());
            chunk(&mut b, b"acTL", &d);
            self.out.write_all(&b)?;
            self.out.seek(SeekFrom::Start(end))?;
        }
        self.out.flush()?;
        Ok(self.out)
    }

    /// `encode_headers` (the encoder's extradata).
    fn headers(&self) -> Vec<u8> {
        let mut o = Vec::new();
        let mut ihdr = [0u8; 13];
        ihdr[..4].copy_from_slice(&self.width.to_be_bytes());
        ihdr[4..8].copy_from_slice(&self.height.to_be_bytes());
        ihdr[8] = 8; // bit depth
        ihdr[9] = if self.bpp == 3 { 2 } else { 6 }; // PNG_COLOR_TYPE_RGB / _RGB_ALPHA
        chunk(&mut o, b"IHDR", &ihdr);
        let mut phys = [0u8; 9];
        phys[4..8].copy_from_slice(&1u32.to_be_bytes()); // sar 0/1, unit unknown
        chunk(&mut o, b"pHYs", &phys);
        o
    }

    /// `apng_encode_frame`: the image data chunks of `pict`; fills `fctl`, and picks the
    /// previous frame's dispose op into `self.last_frame_fctl`.
    fn encode_image(&mut self, pict: &Rgba, fctl: &mut Fctl) -> Vec<u8> {
        if self.frame_num == 0 {
            fctl.width = pict.width as u32;
            fctl.height = pict.height as u32;
            fctl.x_offset = 0;
            fctl.y_offset = 0;
            fctl.blend_op = BLEND_SOURCE;
            let z = deflate_image(&pict.data, pict.width, pict.height, pict.bpp, self.level, &mut self.scratch);
            let mut o = Vec::new();
            image_chunks(&mut o, &z, true, &mut self.sequence_number);
            return o;
        }
        let last = self.last_frame.as_ref().expect("last frame");
        let mut last_fctl = self.last_frame_fctl;
        let mut cand = *fctl;
        // (chunks, fctl, previous frame's fctl, sequence number after, zlib stream length)
        let mut best: Option<(Vec<u8>, Fctl, Fctl, u32, usize)> = None;
        let mut tried: Vec<Rgba> = Vec::new();
        for dispose in [DISPOSE_NONE, DISPOSE_BACKGROUND, DISPOSE_PREVIOUS] {
            last_fctl.dispose_op = dispose;
            // Only with alpha (RGBA) is APNG_DISPOSE_OP_BACKGROUND tried.
            if dispose == DISPOSE_BACKGROUND && pict.bpp != 4 {
                continue;
            }
            let canvas = if dispose != DISPOSE_PREVIOUS {
                let mut c = last.clone();
                if dispose == DISPOSE_BACKGROUND {
                    clear_rect(&mut c, &last_fctl);
                }
                c
            } else {
                match &self.prev_frame {
                    Some(p) => p.clone(),
                    None => continue,
                }
            };
            for blend in [BLEND_SOURCE, BLEND_OVER] {
                cand.blend_op = blend;
                let Some(diff) = inverse_blend(&canvas, pict, &mut cand) else { continue };
                // A picture already tried compresses to the same size, which never wins
                // (FFmpeg keeps the first of equal sizes).
                if tried.iter().any(|t| t.width == diff.width && t.height == diff.height && t.data == diff.data) {
                    continue;
                }
                // Only a stream shorter than the best one so far can win.
                let cap = best.as_ref().map_or(usize::MAX, |b| b.4);
                let z = deflate_image_capped(&diff.data, diff.width, diff.height, diff.bpp, self.level, cap, &mut self.scratch);
                tried.push(diff);
                let Some(z) = z else { continue };
                let zlen = z.len();
                let mut seq = self.sequence_number;
                let mut o = Vec::new();
                image_chunks(&mut o, &z, false, &mut seq);
                if best.as_ref().is_none_or(|b| o.len() < b.0.len()) {
                    best = Some((o, cand, last_fctl, seq, zlen));
                }
            }
        }
        let (o, f, lf, seq, _) = best.expect("APNG_DISPOSE_OP_NONE with BLEND_OP_SOURCE always works");
        *fctl = f;
        self.last_frame_fctl = lf;
        self.sequence_number = seq;
        o
    }

    /// `encode_apng`: `None` flushes the delayed last frame.
    fn encode(&mut self, pict: Option<(Rgba, i64, i64)>) -> anyhow::Result<()> {
        if self.frame_num == 0 {
            if pict.is_none() {
                return Ok(());
            }
            self.extradata = self.headers();
        }
        let mut fctl = Fctl::default();
        let mut new_packet = None;
        if let Some((pict, pts, dur)) = &pict {
            fctl.sequence_number = self.sequence_number;
            self.sequence_number += 1;
            let data = self.encode_image(pict, &mut fctl);
            fctl.delay_num = 0;
            fctl.delay_den = 0;
            new_packet = Some((data, *pts, *dur));
        } else {
            self.last_frame_fctl.dispose_op = DISPOSE_NONE;
        }
        if let Some((data, pts, _dur)) = self.last_packet.take() {
            // the packet of the previous frame, now that its dispose op is known
            self.mux_packet(self.last_frame_fctl, data, pts)?;
        }
        if let Some((pict, _, _)) = pict {
            if self.last_frame.is_some() && self.last_frame_fctl.dispose_op != DISPOSE_PREVIOUS {
                let mut p = self.last_frame.clone().unwrap();
                if self.last_frame_fctl.dispose_op == DISPOSE_BACKGROUND {
                    clear_rect(&mut p, &self.last_frame_fctl);
                }
                self.prev_frame = Some(p);
            }
            self.last_frame = Some(pict);
            self.last_frame_fctl = fctl;
            self.last_packet = new_packet;
            self.frame_num += 1;
        } else {
            self.last_frame = None;
        }
        Ok(())
    }

    // ----- muxer -----

    fn mux_packet(&mut self, fctl: Fctl, data: Vec<u8>, pts: i64) -> anyhow::Result<()> {
        if self.prev_pkt.is_none() {
            self.prev_pkt = Some((fctl, data, pts));
            return Ok(());
        }
        self.flush_packet(Some(pts))?;
        self.prev_pkt = Some((fctl, data, pts));
        Ok(())
    }

    /// `flush_packet` for the held packet; `next_dts` is the following packet's.
    fn flush_packet(&mut self, next_dts: Option<i64>) -> anyhow::Result<()> {
        let (mut fctl, data, dts) = self.prev_pkt.take().expect("held packet");
        let mut o = Vec::new();
        if self.mux_frames == 0 {
            // the PNG headers (the encoder's extradata)
            o.extend_from_slice(&self.extradata);
        }
        if self.mux_frames == 0 && next_dts.is_none() {
            // A single frame: a plain PNG, without acTL and fcTL.
            o.extend_from_slice(&data);
        } else {
            if self.mux_frames == 0 {
                let pos = self.out.stream_position()? + o.len() as u64;
                self.actl_offset = Some(pos);
                let mut d = [0u8; 8];
                d[..4].copy_from_slice(&u32::MAX.to_be_bytes());
                d[4..].copy_from_slice(&self.plays.to_be_bytes());
                chunk(&mut o, b"acTL", &d);
            }
            let delay = if let Some(next) = next_dts {
                let (n, d, _) = av_reduce((next - dts) * self.time_base.num, self.time_base.den, 65535);
                (n as u16, d as u16)
            } else {
                self.prev_delay
            };
            fctl.delay_num = delay.0;
            fctl.delay_den = delay.1;
            chunk(&mut o, b"fcTL", &fctl_bytes(&fctl));
            self.prev_delay = delay;
            o.extend_from_slice(&data);
        }
        self.out.write_all(&o)?;
        self.mux_frames += 1;
        Ok(())
    }
}
