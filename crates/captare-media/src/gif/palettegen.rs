//! One palette for a whole stream: the median cut in OkLab of FFmpeg's palettegen filter.
//!
//! Follows FFmpeg's libavfilter/vf_palettegen.c (with palette.c for the colour maths).
//! Rust port of FFmpeg (LGPL-2.1-or-later), see NOTICE.
//!
//! Defaults ported: `max_colors=256`, `reserve_transparent=1`, `transparency_color=lime`.
//! The histogram is Captare's `stats_mode=diff`: after the first frame, only pixels that changed
//! from one frame to the next.
//! The input is RGB32 (BGRA bytes in memory, read as little-endian `0xAARRGGBB`).

use super::palette::{ColorTable, Lab, lowbias32, oklab_int_to_srgb_u8, srgb_u8_to_oklab_int};
use crate::types::{PixelFormat, VideoFrame};

const HIST_SIZE: usize = 1 << 15;
const MAX_COLORS: usize = 256;
const RESERVE_TRANSPARENT: usize = 1;
/// `AV_RB32(lime 00 ff 00 ff) >> 8`: green with alpha 0.
const TRANSPARENCY_COLOR: u32 = 0x0000_ff00;

#[derive(Clone, Copy)]
struct ColorRef {
    color: u32,
    lab: Lab,
    count: i64,
}

#[derive(Clone, Copy, Default)]
struct RangeBox {
    color: u32,
    avg: Lab,
    major_axis: u8,
    weight: i64,
    cut_score: i64,
    start: usize,
    len: usize,
    sorted_by: i8,
}

/// Builds the palette (pass 1 of Captare's GIF export).
pub struct PaletteGen {
    /// Colour to index into `entries` (which are in insertion order).
    table: ColorTable,
    entries: Vec<ColorRef>,
    prev: Option<Vec<u32>>,
    width: u32,
    height: u32,
}

/// Reads row `y` of a BGRA frame as RGB32 words.
pub(crate) fn rgb32_row(f: &VideoFrame, y: usize, out: &mut [u32]) {
    let w = f.width as usize;
    let row = &f.planes[0][y * f.strides[0]..y * f.strides[0] + w * 4];
    for (o, px) in out[..w].iter_mut().zip(row.as_chunks::<4>().0) {
        *o = u32::from_le_bytes(*px);
    }
}

/// A BGRA frame as tightly packed RGB32 words.
pub(crate) fn rgb32_pixels(f: &VideoFrame) -> Vec<u32> {
    assert_eq!(f.format, PixelFormat::Bgra, "palette filters take BGRA frames");
    let (w, h) = (f.width as usize, f.height as usize);
    let mut v = vec![0u32; w * h];
    for y in 0..h {
        rgb32_row(f, y, &mut v[y * w..(y + 1) * w]);
    }
    v
}

impl Default for PaletteGen {
    fn default() -> PaletteGen {
        PaletteGen::new()
    }
}

impl PaletteGen {
    pub fn new() -> PaletteGen {
        PaletteGen { table: ColorTable::new(), entries: Vec::new(), prev: None, width: 0, height: 0 }
    }

    /// `color_inc`, for `n` pixels of the same colour in a row.
    #[inline]
    fn color_inc(&mut self, color: u32, n: i64) {
        if let Some(i) = self.table.get(color) {
            self.entries[i as usize].count += n;
            return;
        }
        self.table.insert(color, self.entries.len() as u32);
        self.entries.push(ColorRef { color, lab: srgb_u8_to_oklab_int(color), count: n });
    }

    /// Counts pixels into the histogram, a run of equal colours at a time (same counts).
    fn add_run(&mut self, colors: impl Iterator<Item = u32>) {
        let mut run: Option<(u32, i64)> = None;
        for c in colors {
            match &mut run {
                Some((rc, n)) if *rc == c => *n += 1,
                _ => {
                    if let Some((rc, n)) = run {
                        self.color_inc(rc, n);
                    }
                    run = Some((c, 1));
                }
            }
        }
        if let Some((rc, n)) = run {
            self.color_inc(rc, n);
        }
    }

    /// `filter_frame`: one BGRA frame of the stream.
    pub fn add_frame(&mut self, frame: &VideoFrame) {
        let cur = rgb32_pixels(frame);
        match self.prev.take() {
            // FFmpeg's update_histogram_diff(prev, in) counts the *previous* frame's colour
            // where the two differ; kept as is.
            Some(prev) if prev.len() == cur.len() => {
                self.add_run(prev.iter().zip(cur.iter()).filter(|(p, q)| p != q).map(|(p, _)| *p));
            }
            _ => self.add_run(cur.iter().copied()),
        }
        self.width = frame.width;
        self.height = frame.height;
        self.prev = Some(cur);
    }

    /// Number of distinct colours counted so far.
    pub fn color_count(&self) -> usize {
        self.entries.len()
    }

    /// `get_palette_frame` + `write_palette`: the 256 RGB32 entries, sorted, the last one the
    /// transparent lime. `None` when no frame was added (FFmpeg outputs no palette then).
    pub fn palette(&self) -> Option<[u32; 256]> {
        if self.entries.is_empty() {
            return None;
        }
        // load_color_refs: bucket order, then insertion order.
        // (FFmpeg's histogram is 32768 lists by hash; a stable sort by that hash gives the
        // same order.)
        let mut refs: Vec<ColorRef> = self.entries.clone();
        refs.sort_by_key(|c| lowbias32(c.color) as usize & (HIST_SIZE - 1));
        let max_boxes = MAX_COLORS - RESERVE_TRANSPARENT;
        let mut boxes: Vec<RangeBox> = Vec::with_capacity(256);
        let mut b0 = RangeBox { start: 0, len: refs.len(), sorted_by: -1, ..Default::default() };
        compute_box_stats(&refs, &mut b0);
        boxes.push(b0);

        let mut box_id = Some(0usize);
        while let Some(id) = box_id {
            if boxes[id].len <= 1 {
                break;
            }
            let bx = boxes[id];
            if bx.sorted_by != bx.major_axis as i8 {
                sort_refs(&mut refs[bx.start..bx.start + bx.len], bx.major_axis);
                boxes[id].sorted_by = bx.major_axis as i8;
            }
            let median = (bx.weight + 1) >> 1;
            let mut weight = 0i64;
            let mut i = bx.start;
            while i + 2 < bx.start + bx.len {
                weight += refs[i].count;
                if weight > median {
                    break;
                }
                i += 1;
            }
            // split_box
            let bx = boxes[id];
            let mut nb = RangeBox { start: i + 1, sorted_by: bx.sorted_by, ..Default::default() };
            nb.len = bx.start + bx.len - nb.start;
            boxes[id].len -= nb.len;
            compute_box_stats(&refs, &mut boxes[id]);
            compute_box_stats(&refs, &mut nb);
            boxes.push(nb);

            // get_next_box_id_to_split
            box_id = None;
            if boxes.len() != max_boxes {
                let mut max_score = -1i64;
                for (k, b) in boxes.iter().enumerate() {
                    if b.len >= 2 && b.cut_score > max_score {
                        box_id = Some(k);
                        max_score = b.cut_score;
                    }
                }
            }
        }
        log::debug!("palettegen: {}(+1) colors generated out of {} colors", boxes.len(), refs.len());

        for b in boxes.iter_mut() {
            b.color = 0xff00_0000 | oklab_int_to_srgb_u8(b.avg);
        }
        // qsort by colour; boxes with equal colours are interchangeable here.
        boxes.sort_by_key(|b| b.color);

        let mut pal = [0u32; 256];
        let mut last = 0u32;
        for (x, p) in pal.iter_mut().enumerate() {
            if x < boxes.len() {
                *p = boxes[x].color;
                last = *p;
            } else {
                *p = last;
            }
        }
        pal[255] = TRANSPARENCY_COLOR;
        Some(pal)
    }
}

fn compute_box_stats(refs: &[ColorRef], b: &mut RangeBox) {
    let (mut sl, mut sa, mut sb) = (0i64, 0i64, 0i64);
    b.weight = 0;
    let r = &refs[b.start..b.start + b.len];
    for c in r {
        sl += c.lab.l as i64 * c.count;
        sa += c.lab.a as i64 * c.count;
        sb += c.lab.b as i64 * c.count;
        b.weight += c.count;
    }
    b.avg = Lab { l: (sl / b.weight) as i32, a: (sa / b.weight) as i32, b: (sb / b.weight) as i32 };
    let mut er2 = [0i64; 3];
    for c in r {
        let dl = c.lab.l as i64 - b.avg.l as i64;
        let da = c.lab.a as i64 - b.avg.a as i64;
        let db = c.lab.b as i64 - b.avg.b as i64;
        er2[0] += dl * dl * c.count;
        er2[1] += da * da * c.count;
        er2[2] += db * db * c.count;
    }
    b.major_axis = sort3id(er2[0], er2[1], er2[2]);
    b.cut_score = er2[0].max(er2[1]).max(er2[2]);
}

// enum { ID_XYZ, ID_XZY, ID_ZXY, ID_YXZ, ID_ZYX, ID_YZX }
fn sort3id(x: i64, y: i64, z: i64) -> u8 {
    if x >= y {
        if y >= z {
            return 0;
        }
        if x >= z {
            return 1;
        }
        return 2;
    }
    if x >= z {
        return 3;
    }
    if y >= z {
        return 5;
    }
    4
}

/// The sort of `get_palette_frame` with `cmp_funcs[axis]`. Colours with the same OkLab triple
/// (same RGB with a different alpha, mostly) keep their order, as with glibc's `qsort`.
/// FFmpeg calls the C library's `qsort` here, so on Windows, where that one isn't stable, its
/// palette for pictures with transparency can differ a little from this one.
fn sort_refs(r: &mut [ColorRef], axis: u8) {
    #[inline]
    fn key(c: &ColorRef, axis: u8) -> (i32, i32, i32) {
        let Lab { l, a, b } = c.lab;
        match axis {
            0 => (l, a, b), // Lab
            1 => (l, b, a), // Lba
            2 => (b, l, a), // bLa
            3 => (a, l, b), // aLb
            4 => (b, a, l), // baL
            _ => (a, b, l), // abL
        }
    }
    r.sort_by_key(|c| key(c, axis));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn equal_colours_keep_their_order() {
        // `color` is the place each one came in at
        let mut refs: Vec<ColorRef> = (0..64).map(|i| ColorRef { color: i, lab: Lab { l: (i % 3) as i32, a: 0, b: 0 }, count: 1 }).collect();
        sort_refs(&mut refs, 0);
        assert!(refs.windows(2).all(|w| (w[0].lab.l, w[0].color) < (w[1].lab.l, w[1].color)));
    }
}
