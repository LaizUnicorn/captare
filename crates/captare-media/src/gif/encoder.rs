//! Animated GIF: FFmpeg's GIF encoder (PAL8 input, global palette, offsetting and transdiff)
//! and GIF muxer (NETSCAPE loop block, frame delays from pts, trailer).
//!
//! Follows FFmpeg's libavcodec/gif.c, libavcodec/gif.h and libavformat/gif.c.
//! Rust port of FFmpeg (LGPL-2.1-or-later), see NOTICE.
//!
//! Encoder defaults ported: `gifflags=+offsetting+transdiff`, `gifimage=0`,
//! `global_palette=1`. Muxer: `final_delay=-1` (the last frame keeps its own duration).
//! The sample aspect ratio is unknown (0/1), so the header's aspect byte is 0.

use super::lzw::LzwEncoder;
use super::paletteuse::IndexedFrame;
use crate::types::{Rational, rescale_q};
use std::io::Write;

const DEFAULT_TRANSPARENCY_INDEX: u8 = 0x1f;
const GCE_DISPOSAL_INPLACE: u8 = 1;
const GCE_DISPOSAL_BACKGROUND: u8 = 2;
const GIF_TRAILER: u8 = 0x3b;
const GIF_EXTENSION_INTRODUCER: u8 = 0x21;
const GIF_IMAGE_SEPARATOR: u8 = 0x2c;
const GIF_GCE_EXT_LABEL: u8 = 0xf9;
const GIF_APP_EXT_LABEL: u8 = 0xff;

/// The GIF muxer's time base.
const GIF_TB: Rational = Rational::new(1, 100);

fn get_palette_transparency_index(palette: &[u32; 256]) -> i32 {
    let mut idx = -1i32;
    let mut smallest_alpha = 0xffu32;
    for (i, &v) in palette.iter().enumerate() {
        if v >> 24 < smallest_alpha {
            smallest_alpha = v >> 24;
            idx = i as i32;
        }
    }
    if smallest_alpha < 128 { idx } else { -1 }
}

/// Writes an animated GIF frame by frame, as `-c:v gif -f gif -loop N` does.
pub struct GifWriter<W: Write> {
    out: W,
    width: u32,
    height: u32,
    loop_count: i32,
    // encoder (libavcodec/gif.c)
    lzw: LzwEncoder,
    palette: [u32; 256],
    transparent_index: i32,
    last_frame: Option<Vec<u8>>,
    frame_num: u64,
    tmpl: Vec<u8>,
    // muxer (libavformat/gif.c)
    prev_pkt: Option<(Vec<u8>, i64, i64)>,
    written: u64,
    duration: i32,
    have_end: bool,
}

impl<W: Write> GifWriter<W> {
    /// `palette`: the global palette, which every frame indexes. `loop_count`: 0 loops
    /// forever, -1 writes no loop block, N repeats N times.
    pub fn new(out: W, width: u32, height: u32, palette: [u32; 256], loop_count: i32) -> anyhow::Result<GifWriter<W>> {
        anyhow::ensure!(width > 0 && height > 0, "GIF of size {width}x{height}");
        anyhow::ensure!(width <= 65535 && height <= 65535, "GIF does not support resolutions above 65535x65535");
        Ok(GifWriter {
            out,
            width,
            height,
            loop_count: loop_count.clamp(-1, 65535),
            lzw: LzwEncoder::new(),
            palette,
            transparent_index: get_palette_transparency_index(&palette),
            last_frame: None,
            frame_num: 0,
            tmpl: vec![0; width as usize],
            prev_pkt: None,
            written: 0,
            duration: 0,
            have_end: false,
        })
    }

    /// One PAL8 frame (`paletteuse`'s output). `pts` and `duration` are in `time_base`; the
    /// delays are rounded to the muxer's centiseconds the way FFmpeg does.
    pub fn write_frame(&mut self, frame: &IndexedFrame, pts: i64, duration: i64, time_base: Rational) -> anyhow::Result<()> {
        anyhow::ensure!(frame.width == self.width && frame.height == self.height, "GIF frame size changed");
        let pkt = self.encode_frame(&frame.pixels);
        let pts = rescale_q(pts, time_base, GIF_TB);
        let duration = rescale_q(duration, time_base, GIF_TB);
        self.write_packet(Some((pkt, pts, duration)))
    }

    /// Writes the last frame and the trailer; returns the output.
    pub fn finish(mut self) -> anyhow::Result<W> {
        anyhow::ensure!(self.prev_pkt.is_some(), "GIF without frames");
        self.write_packet(None)?;
        if !self.have_end {
            self.out.write_all(&[GIF_TRAILER])?;
        }
        self.out.flush()?;
        Ok(self.out)
    }

    // ----- encoder -----

    fn encode_frame(&mut self, buf: &[u8]) -> Vec<u8> {
        let mut pkt = Vec::with_capacity(buf.len() / 2 + 1024);
        self.write_image(&mut pkt, buf);
        self.last_frame = Some(buf.to_vec());
        self.frame_num += 1;
        pkt
    }

    fn is_image_translucent(&self, buf: &[u8]) -> bool {
        let trans = self.transparent_index;
        trans >= 0 && buf.contains(&(trans as u8))
    }

    fn crop_translucent(&self, buf: &[u8]) -> (usize, usize, usize, usize) {
        let (w, h) = (self.width as usize, self.height as usize);
        let trans = self.transparent_index as u8;
        let (mut x_start, mut y_start) = (0usize, 0usize);
        let (mut x_end, mut y_end) = (w - 1, h - 1);
        while y_start < y_end && buf[y_start * w..(y_start + 1) * w].iter().all(|&p| p == trans) {
            y_start += 1;
        }
        while y_end > y_start && buf[y_end * w..(y_end + 1) * w].iter().all(|&p| p == trans) {
            y_end -= 1;
        }
        // FFmpeg's column scans stop one row short (i < y_end); kept as is.
        while x_start < x_end && (y_start..y_end).all(|i| buf[w * i + x_start] == trans) {
            x_start += 1;
        }
        while x_end > x_start && (y_start..y_end).all(|i| buf[w * i + x_end] == trans) {
            x_end -= 1;
        }
        (x_start, y_start, x_end + 1 - x_start, y_end + 1 - y_start)
    }

    fn crop_opaque(&self, buf: &[u8]) -> (usize, usize, usize, usize) {
        let (w, h) = (self.width as usize, self.height as usize);
        let Some(r) = self.last_frame.as_deref() else {
            return (0, 0, w, h);
        };
        let (mut x_start, mut y_start) = (0usize, 0usize);
        let (mut x_end, mut y_end) = (w - 1, h - 1);
        while y_start < y_end && r[y_start * w..(y_start + 1) * w] == buf[y_start * w..(y_start + 1) * w] {
            y_start += 1;
        }
        while y_end > y_start && r[y_end * w..(y_end + 1) * w] == buf[y_end * w..(y_end + 1) * w] {
            y_end -= 1;
        }
        while x_start < x_end && (y_start..=y_end).all(|y| r[y * w + x_start] == buf[y * w + x_start]) {
            x_start += 1;
        }
        while x_end > x_start && (y_start..=y_end).all(|y| r[y * w + x_end] == buf[y * w + x_end]) {
            x_end -= 1;
        }
        (x_start, y_start, x_end + 1 - x_start, y_end + 1 - y_start)
    }

    /// `gif_image_write_image`.
    fn write_image(&mut self, out: &mut Vec<u8>, buf: &[u8]) {
        let w = self.width as usize;
        let mut trans = self.transparent_index;
        let mut honor_transparency = self.last_frame.is_some();

        let (x_start, y_start, width, height, disposal);
        if self.is_image_translucent(buf) {
            (x_start, y_start, width, height) = self.crop_translucent(buf);
            honor_transparency = false;
            disposal = GCE_DISPOSAL_BACKGROUND;
        } else {
            (x_start, y_start, width, height) = self.crop_opaque(buf);
            disposal = GCE_DISPOSAL_INPLACE;
        }

        if self.frame_num == 0 {
            out.extend_from_slice(b"GIF89a");
            out.extend_from_slice(&(self.width as u16).to_le_bytes());
            out.extend_from_slice(&(self.height as u16).to_le_bytes());
            let bcid = self.transparent_index;
            out.push(0x80 | 0x70 | 7);
            out.push(if bcid < 0 { DEFAULT_TRANSPARENCY_INDEX } else { bcid as u8 });
            out.push(0); // aspect: unknown sample aspect ratio
            for v in self.palette.iter() {
                out.extend_from_slice(&(v & 0xffffff).to_be_bytes()[1..]);
            }
        }

        if honor_transparency && trans < 0 {
            // pick_palette_entry: the first index the cropped area does not use
            let mut hist = [0u32; 256];
            for y in 0..height {
                for &p in &buf[(y_start + y) * w + x_start..(y_start + y) * w + x_start + width] {
                    hist[p as usize] += 1;
                }
            }
            trans = hist.iter().position(|&n| n == 0).map(|i| i as i32).unwrap_or(-1);
        }
        if trans < 0 {
            honor_transparency = false;
        }
        let bcid = if honor_transparency || disposal == GCE_DISPOSAL_BACKGROUND { trans } else { -1 };

        // graphic control extension
        out.extend_from_slice(&[GIF_EXTENSION_INTRODUCER, GIF_GCE_EXT_LABEL, 0x04, disposal << 2 | (bcid >= 0) as u8]);
        out.extend_from_slice(&5u16.to_le_bytes()); // default delay, set by the muxer
        out.push(if bcid < 0 { DEFAULT_TRANSPARENCY_INDEX } else { bcid as u8 });
        out.push(0);

        // image block
        out.push(GIF_IMAGE_SEPARATOR);
        for v in [x_start, y_start, width, height] {
            out.extend_from_slice(&(v as u16).to_le_bytes());
        }
        out.push(0);
        out.push(0x08);

        self.lzw.init();
        if honor_transparency {
            let r = self.last_frame.as_deref().unwrap();
            let t = trans as u8;
            for y in y_start..y_start + height {
                let row = &buf[y * w + x_start..y * w + x_start + width];
                let rref = &r[y * w + x_start..y * w + x_start + width];
                for ((o, &p), &q) in self.tmpl[..width].iter_mut().zip(row).zip(rref) {
                    *o = if p == q { t } else { p };
                }
                let line = std::mem::take(&mut self.tmpl);
                self.lzw.encode(&line[..width]);
                self.tmpl = line;
            }
        } else {
            for y in y_start..y_start + height {
                self.lzw.encode(&buf[y * w + x_start..y * w + x_start + width]);
            }
        }
        let data = self.lzw.flush();
        for chunk in data.chunks(255) {
            out.push(chunk.len() as u8);
            out.extend_from_slice(chunk);
        }
        out.push(0x00);
    }

    // ----- muxer -----

    /// `gif_parse_packet`: where the GCE's delay field is, 0 if none.
    fn parse_packet(data: &[u8]) -> usize {
        let mut p = 0usize;
        while p < data.len() {
            let x = data[p];
            p += 1;
            if x != GIF_EXTENSION_INTRODUCER {
                return 0;
            }
            let x = data.get(p).copied().unwrap_or(0);
            p += 1;
            if x != GIF_GCE_EXT_LABEL {
                while p < data.len() {
                    let block = data[p] as usize;
                    p += 1;
                    if block == 0 {
                        break;
                    }
                    p += block;
                }
            }
            if x == GIF_GCE_EXT_LABEL {
                return p.min(data.len()) + 2;
            }
        }
        0
    }

    fn get_delay(&mut self, prev: (i64, i64), new: Option<i64>) -> u16 {
        if let Some(new_pts) = new {
            self.duration = (new_pts - prev.0).clamp(0, 65535) as i32;
        } else if prev.1 != 0 {
            // final_delay=-1: the last packet's own duration
            self.duration = prev.1 as i32;
        }
        self.duration as u16
    }

    fn write_packet(&mut self, new: Option<(Vec<u8>, i64, i64)>) -> anyhow::Result<()> {
        let Some((pkt, ppts, pdur)) = self.prev_pkt.take() else {
            self.prev_pkt = new;
            return Ok(());
        };
        let new_pts = new.as_ref().map(|n| n.1);
        if let Some(&l) = pkt.last() {
            self.have_end = l == GIF_TRAILER;
        }
        let mut o = Vec::with_capacity(pkt.len() + 32);
        let mut off = 0usize;
        if self.written == 0 {
            off = 13;
            anyhow::ensure!(pkt.len() >= 13, "GIF packet too short");
            if pkt[10] & 0x80 != 0 {
                off += 3 * (1 << ((pkt[10] & 0x07) + 1));
            }
            anyhow::ensure!(pkt.len() >= off + 2, "GIF packet too short");
            o.extend_from_slice(&pkt[..off]);
            if pkt[off] == GIF_EXTENSION_INTRODUCER && pkt[off + 1] == 0xff {
                off += 19;
            }
            anyhow::ensure!(pkt.len() > off, "GIF packet too short");
            if self.loop_count >= 0 {
                o.extend_from_slice(&[GIF_EXTENSION_INTRODUCER, GIF_APP_EXT_LABEL, 0x0b]);
                o.extend_from_slice(b"NETSCAPE2.0");
                o.extend_from_slice(&[0x03, 0x01]);
                o.extend_from_slice(&(self.loop_count as u16).to_le_bytes());
                o.push(0x00);
            }
        }
        let body = &pkt[off..];
        let delay_pos = Self::parse_packet(body);
        if delay_pos > 0 && delay_pos + 2 < body.len() {
            o.extend_from_slice(&body[..delay_pos]);
            let d = self.get_delay((ppts, pdur), new_pts);
            o.extend_from_slice(&d.to_le_bytes());
            o.extend_from_slice(&body[delay_pos + 2..]);
        } else {
            o.extend_from_slice(body);
        }
        self.out.write_all(&o)?;
        self.written += o.len() as u64;
        self.prev_pkt = new;
        Ok(())
    }
}
