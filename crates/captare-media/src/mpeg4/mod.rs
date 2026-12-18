//! MPEG-4 Part 2 video: what DivX, Xvid and FFmpeg's `mpeg4` make. Rust port of FFmpeg
//! (LGPL-2.1-or-later), see NOTICE: `mpeg4videodec.c`, `mpeg4video.c`, and the parts of
//! `h263dec.c`, `ituh263dec.c`, `h263.c`, `mpegvideo.c` and `mpegvideo_dec.c` it uses. The studio
//! profile, which no camera or recorder uses, is not read.

mod conceal;
mod head;
mod mb;
mod motion;
mod pixels;
mod tables;
#[cfg(all(test, feature = "worker"))]
mod tests;

use crate::mpeg12::{Bad, Bits, Layout, Planes, Res};
use head::{Head, Stop};
use mb::{Mb, Reader};

/// Kinds of pictures. S ones may move as a whole.
const I: u8 = 1;
const P: u8 = 2;
const B: u8 = 3;
const S: u8 = 4;

/// What a macroblock is. Those of a picture are remembered for the ones that refer to it.
const INTRA: u8 = 1;
const FOUR: u8 = 2;
const FIELDS: u8 = 4;
const SKIPPED: u8 = 8;
const PREDICTED: u8 = 16;

#[derive(Default)]
struct Pic {
    planes: Planes,
    id: i64,
    /// Made up for a picture the stream lacks.
    dummy: bool,
    interlaced: Option<bool>,
    kinds: Vec<u8>,
    /// Macroblocks that B-pictures between this and the one before don't have either.
    skips: Vec<bool>,
    /// The vector of each block of 8 by 8 samples, laid out as [`Work::dc`].
    vectors: Vec<[i16; 2]>,
    field_vectors: Vec<[[i16; 2]; 2]>,
    field_refs: Vec<[u8; 2]>,
}

/// What is kept of each macroblock while a picture is read.
#[derive(Default)]
struct Work {
    /// How far the blocks above each other are apart: luma, chroma.
    wrap: [usize; 2],
    /// Where the blocks of each plane begin.
    base: [usize; 3],
    /// DC of each block, and the coefficients of its first column and row; with a border.
    dc: Vec<i16>,
    ac: Vec<[i16; 16]>,
    coded: Vec<u8>,
    directions: Vec<u8>,
    qscale: Vec<i32>,
    status: Vec<u8>,
    /// Macroblocks no slice gave, three times; `i32::MAX` when something is damaged.
    missing: i32,
    skips: Vec<bool>,
}

impl Work {
    fn new(l: &Layout) -> Work {
        let n = l.mbw * l.mbh;
        let wrap = [2 * l.mbw + 2, l.mbw + 2];
        let luma = wrap[0] * (2 * l.mbh + 1);
        let chroma = wrap[1] * (l.mbh + 1);
        let len = luma + 2 * chroma;
        Work {
            wrap,
            base: [wrap[0] + 1, luma + wrap[1] + 1, luma + chroma + wrap[1] + 1],
            dc: vec![1024; len],
            ac: vec![[0; 16]; len],
            coded: vec![0; n],
            directions: vec![0; n],
            qscale: vec![0; n],
            status: vec![0; n],
            missing: 0,
            skips: vec![false; n],
        }
    }
}

pub struct Decoder {
    h: Head,
    l: Option<Layout>,
    /// The file's own header, read before the first packet.
    header: Option<Vec<u8>>,
    pics: Vec<Pic>,
    last: Option<usize>,
    next: Option<usize>,
    work: Work,
    /// The rest of a packet that had a B-picture after another one, which belongs to the next.
    held: Option<Vec<u8>>,
    /// The last packet.
    id: i64,
    /// Tests: what the memory of new pictures holds.
    #[cfg(all(test, feature = "worker"))]
    dirt: u32,
    /// Tests: whether to show made-up pictures, as FFmpeg does.
    #[cfg(all(test, feature = "worker"))]
    all: bool,
}

impl Decoder {
    /// `tag` is the FourCC the file names the codec by (zeros: none), `header` its own header.
    pub fn new(tag: [u8; 4], header: &[u8]) -> Decoder {
        Decoder { h: Head::new(tag), l: None, header: (!header.is_empty()).then(|| header.to_vec()), pics: Vec::new(), last: None, next: None, work: Work::default(), held: None, id: 0, #[cfg(all(test, feature = "worker"))] dirt: 0, #[cfg(all(test, feature = "worker"))] all: false }
    }

    /// Forgets the pictures, for packets from another place of the file.
    pub fn flush(&mut self) {
        (self.last, self.next, self.held) = (None, None, None);
        self.h.pp = 0;
        self.h.skipped = false;
    }

    /// Decodes a packet. It gives at most one picture, mostly that of an earlier packet. A
    /// damaged one gives none.
    pub fn decode(&mut self, d: &[u8], id: i64) -> Option<captare_codecs::Picture> {
        if d.is_empty() {
            return None;
        }
        self.id = id;
        if let Some(header) = self.header.take() {
            let _ = self.h.read(&mut Bits::new(&header), true);
        }
        let shown = self.read(d, id).ok()??;
        self.show(shown)
    }

    /// The last picture, once there are no more packets. Where the last packet said that
    /// nothing changes it is given again, with that one's id.
    pub fn finish(&mut self) -> Option<captare_codecs::Picture> {
        if self.h.low_delay && !self.h.skipped {
            return None;
        }
        let next = self.next.take()?;
        let mut p = self.show(next)?;
        if self.h.skipped {
            p.id = self.id;
        }
        Some(p)
    }

    fn show(&self, i: usize) -> Option<captare_codecs::Picture> {
        let l = self.l?;
        let p = &self.pics[i];
        #[cfg(all(test, feature = "worker"))]
        let hidden = p.dummy && !self.all;
        #[cfg(not(all(test, feature = "worker")))]
        let hidden = p.dummy;
        if hidden {
            return None;
        }
        let planes = (0..3).map(|c| {
            let k = (c > 0) as usize;
            let (w, h) = ((l.width + k) >> k, (l.height + k) >> k);
            let mut out = Vec::with_capacity(w * h);
            p.planes[c].chunks_exact(l.stride[c]).take(h).for_each(|row| out.extend_from_slice(&row[..w]));
            out
        });
        Some(captare_codecs::Picture { width: l.width as u32, height: l.height as u32, hsub: 1, vsub: 1, depth: 8, rgb: false, planes: planes.collect(), id: p.id, interlaced: p.interlaced })
    }

    fn lay_out(&mut self) -> Res<Layout> {
        let (width, height) = (self.h.width, self.h.height);
        if let Some(l) = self.l.filter(|l| (l.width, l.height) == (width, height)) {
            return Ok(l);
        }
        (self.l, self.last, self.next) = (None, None, None);
        self.pics.clear();
        if width == 0 || height == 0 || (width + 128) * (height + 128) >= i32::MAX as usize / 8 {
            return Err(Bad);
        }
        let (mbw, mbh) = (width.div_ceil(16), height.div_ceil(16));
        let stride = [mbw * 16, mbw * 8, mbw * 8];
        let l = Layout { width, height, mbw, mbh, hs: 1, vs: 1, stride, len: [stride[0] * mbh * 16, stride[1] * mbh * 8, stride[2] * mbh * 8] };
        self.h.edge = [mbw as i32 * 16, mbh as i32 * 16];
        self.work = Work::new(&l);
        self.l = Some(l);
        Ok(l)
    }

    /// A picture nothing refers to any more, or a new one.
    fn free_picture(&mut self, l: &Layout, id: i64) -> usize {
        let i = (0..self.pics.len()).find(|&i| ![self.last, self.next].contains(&Some(i))).unwrap_or_else(|| {
            self.pics.push(Pic::default());
            self.pics.len() - 1
        });
        let p = &mut self.pics[i];
        (p.id, p.dummy, p.interlaced) = (id, false, None);
        for (p, &len) in p.planes.iter_mut().zip(&l.len) {
            p.resize(len, 0);
        }
        #[cfg(all(test, feature = "worker"))]
        if self.dirt > 0 {
            let noise = |i: usize| ((i as u32 ^ self.dirt).wrapping_mul(0x9E37_79B9) >> 24) as u8;
            p.planes.iter_mut().for_each(|p| p.iter_mut().enumerate().for_each(|(i, v)| *v = noise(i)));
        }
        let n = l.mbw * l.mbh;
        p.kinds.clear();
        p.kinds.resize(n, 0);
        p.skips.clear();
        p.skips.resize(n, false);
        p.vectors.clear();
        p.vectors.resize(self.work.wrap[0] * (2 * l.mbh + 1), [0; 2]);
        p.field_vectors.resize(n, [[0; 2]; 2]);
        // (FFmpeg forgets to, so what it makes of damaged interlaced pictures depends on which
        // memory it got.)
        p.field_refs.clear();
        p.field_refs.resize(n, [0; 2]);
        #[cfg(all(test, feature = "worker"))]
        if self.dirt > 0 {
            // (Its vectors are those of some picture before.)
            for i in (0..4 * n).map(|i| self.work.base[0] + i / (2 * l.mbw) * self.work.wrap[0] + i % (2 * l.mbw)) {
                p.vectors[i] = [0, 8].map(|k| ((i as u32 ^ self.dirt).wrapping_mul(0x9E37_79B9) >> (k + 16)) as i8 as i16);
            }
            p.field_refs.iter_mut().enumerate().for_each(|(i, r)| *r = [((i as u32 ^ self.dirt).wrapping_mul(0x9E37_79B9) >> 31) as u8; 2]);
        }
        i
    }

    /// `ff_h263_decode_frame`: the picture to show, if any.
    fn read(&mut self, d: &[u8], id: i64) -> Res<Option<usize>> {
        self.h.skipped = false;
        // The second picture of the packet before comes now, when this one has none.
        let held = self.held.take().filter(|_| {
            let sequence = d.windows(4).find(|w| w[..3] == [0, 0, 1]).is_some_and(|w| w[3] == 0xB0);
            !(self.h.packed && sequence) && (self.h.packed || d.len() <= 19)
        });
        let mut g = Bits::new(held.as_deref().unwrap_or(d));
        let size = (self.h.width, self.h.height);
        if let Err(stop) = self.h.read(&mut g, false) {
            (self.h.width, self.h.height) = size;
            return match stop {
                Stop::Skipped => Ok(None),
                Stop::Bad => Err(Bad),
            };
        }
        let l = match self.l {
            Some(l) => l,
            None => self.lay_out()?,
        };
        if self.h.kind != B && (l.mbw * l.mbh / 2) as isize > g.left() {
            return Err(Bad);
        }
        self.h.find_bugs();
        let l = self.lay_out()?;
        if self.h.kind == B && self.last.is_none() {
            return Ok(None);
        }
        let cur = self.free_picture(&l, id);
        self.pics[cur].interlaced = (!self.h.progressive).then_some(self.h.top_first);
        if self.h.kind != B {
            self.last = self.next.replace(cur);
            if self.last.is_none() && self.h.kind != I {
                let i = self.free_picture(&l, id);
                #[cfg_attr(not(all(test, feature = "worker")), allow(unused_variables))]
                for (c, p) in self.pics[i].planes.iter_mut().enumerate() {
                    // (FFmpeg only fills what would be seen.)
                    #[cfg(all(test, feature = "worker"))]
                    if self.dirt > 0 {
                        let wide = l.width.div_ceil(1 + (c > 0) as usize);
                        p.chunks_mut(l.stride[c]).take(l.height.div_ceil(1 + (c > 0) as usize)).for_each(|r| r[..wide].fill(0x80));
                        continue;
                    }
                    p.fill(0x80);
                }
                self.pics[i].dummy = true;
                self.last = Some(i);
            }
        }

        let mut pic = std::mem::take(&mut self.pics[cur]);
        let other = |i: Option<usize>| i.filter(|&i| i != cur).map(|i| &self.pics[i]);
        let refs = [other(self.last), other(self.next)];
        let mut r = Reader { h: &mut self.h, l: &l, w: &mut self.work, p: &mut pic, refs, g, again: 0, mb: Mb::new(), resync: [0, 0], first_line: true, left: 0 };
        r.picture();
        r.conceal_errors();
        let end = if held.is_some() { 0 } else { r.g.pos >> 3 };
        self.pics[cur] = pic;

        if self.h.packed && d.len() > end + 7 {
            let rest = &d[end..];
            let another = rest[..rest.len() - 1].windows(4).position(|w| w == [0, 0, 1, 0xB6]);
            if another.is_some_and(|at| rest[at + 4] & 0x40 == 0) {
                self.held = Some(rest.to_vec());
            }
        }
        Ok(if self.h.kind == B || self.h.low_delay { Some(cur) } else { self.last })
    }
}
