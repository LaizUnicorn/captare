//! Maps RGB32 frames to a palette: FFmpeg's paletteuse filter (k-d tree in OkLab, colour
//! cache, ordered and error-diffusion dithering, rectangle diff mode).
//!
//! Follows FFmpeg's libavfilter/vf_paletteuse.c, libavfilter/palette.c and the AV_QSORT
//! macro of libavutil/qsort.h.
//! Rust port of FFmpeg (LGPL-2.1-or-later), see NOTICE.
//!
//! Defaults ported: `alpha_threshold=128`, `new=0` (the palette is loaded once).

use super::palette::{ColorTable, Lab, srgb_u8_to_oklab_int};
use super::palettegen::rgb32_pixels;
use crate::types::VideoFrame;

/// paletteuse's `dither`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dither {
    None,
    /// Ordered 8x8 Bayer dithering; its strength is `bayer_scale` (0..=5).
    Bayer,
    Heckbert,
    FloydSteinberg,
    Sierra2,
    /// FFmpeg's default.
    Sierra2_4a,
    Sierra3,
    Burkes,
    Atkinson,
}

/// paletteuse's `diff_mode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffMode {
    None,
    /// Only the smallest rectangle that differs from the previous input frame is mapped; the
    /// rest is copied from the previous output.
    Rectangle,
}

/// A PAL8 picture: one palette index per pixel, `width` bytes per row.
#[derive(Debug, Clone, PartialEq)]
pub struct IndexedFrame {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
    /// The rectangle (x, y, w, h) paletteuse actually mapped (the whole frame unless
    /// [`DiffMode::Rectangle`] found a smaller one).
    pub changed: (u32, u32, u32, u32),
    /// The input's pts, carried over.
    pub pts: i64,
}

const TRANS_THRESH: i32 = 128;

#[derive(Clone, Copy, Default)]
struct ColorInfo {
    srgb: u32,
    lab: [i32; 3],
}

#[derive(Clone, Copy, Default)]
struct ColorNode {
    c: ColorInfo,
    palette_id: u8,
    split: usize,
    left_id: i32,
    right_id: i32,
}

fn color_from_srgb(srgb: u32) -> ColorInfo {
    let Lab { l, a, b } = srgb_u8_to_oklab_int(srgb);
    ColorInfo { srgb, lab: [l, a, b] }
}

#[inline]
fn diff(a: &ColorInfo, b: &ColorInfo, trans_thresh: i32) -> i64 {
    let alpha_a = (a.srgb >> 24) as i32;
    let alpha_b = (b.srgb >> 24) as i32;
    if alpha_a < trans_thresh && alpha_b < trans_thresh {
        0
    } else if alpha_a >= trans_thresh && alpha_b >= trans_thresh {
        let dl = a.lab[0] as i64 - b.lab[0] as i64;
        let da = a.lab[1] as i64 - b.lab[1] as i64;
        let db = a.lab[2] as i64 - b.lab[2] as i64;
        (dl * dl + da * da + db * db).min(i32::MAX as i64 - 1)
    } else {
        i32::MAX as i64 - 1
    }
}

fn colormap_nearest_node(map: &[ColorNode], node_pos: usize, target: &ColorInfo, nearest: &mut (usize, i64)) {
    let kd = &map[node_pos];
    let current_to_target = diff(target, &kd.c, TRANS_THRESH);
    if current_to_target < nearest.1 {
        *nearest = (node_pos, current_to_target);
    }
    if kd.left_id != -1 || kd.right_id != -1 {
        let dx = target.lab[kd.split] as i64 - kd.c.lab[kd.split] as i64;
        let (nearer, further) = if dx <= 0 { (kd.left_id, kd.right_id) } else { (kd.right_id, kd.left_id) };
        if nearer != -1 {
            colormap_nearest_node(map, nearer as usize, target, nearest);
        }
        if further != -1 && dx * dx < nearest.1 {
            colormap_nearest_node(map, further as usize, target, nearest);
        }
    }
}

#[derive(Clone, Copy)]
struct PalColor {
    value: Lab,
    pal_id: u8,
}

/// FFmpeg's AV_QSORT (libavutil/qsort.h), step for step: its order of equal keys decides
/// which colour becomes a k-d tree node.
pub(crate) fn av_qsort<T: Copy>(p: &mut [T], cmp: impl Fn(&T, &T) -> i32) {
    let num = p.len() as isize;
    if num == 0 {
        return;
    }
    let mut stack: [(isize, isize); 64] = [(0, 0); 64];
    let mut sp = 1usize;
    stack[0] = (0, num - 1);
    let c = |p: &[T], a: isize, b: isize| cmp(&p[a as usize], &p[b as usize]);
    let sw = |p: &mut [T], a: isize, b: isize| p.swap(a as usize, b as usize);
    while sp > 0 {
        sp -= 1;
        let (mut start, mut end) = stack[sp];
        while start < end {
            if start < end - 1 {
                let mut checksort = false;
                let mut right = end - 2;
                let mut left = start + 1;
                let mut mid = start + ((end - start) >> 1);
                if c(p, start, end) > 0 {
                    if c(p, end, mid) > 0 {
                        sw(p, start, mid);
                    } else {
                        sw(p, start, end);
                    }
                } else if c(p, start, mid) > 0 {
                    sw(p, start, mid);
                } else {
                    checksort = true;
                }
                if c(p, mid, end) > 0 {
                    sw(p, mid, end);
                    checksort = false;
                }
                if start == end - 2 {
                    break;
                }
                sw(p, end - 1, mid);
                while left <= right {
                    while left <= right && c(p, left, end - 1) < 0 {
                        left += 1;
                    }
                    while left <= right && c(p, right, end - 1) > 0 {
                        right -= 1;
                    }
                    if left <= right {
                        sw(p, left, right);
                        left += 1;
                        right -= 1;
                    }
                }
                sw(p, end - 1, left);
                if checksort && (mid == left - 1 || mid == left) {
                    mid = start;
                    while mid < end && c(p, mid, mid + 1) <= 0 {
                        mid += 1;
                    }
                    if mid == end {
                        break;
                    }
                }
                if end - left < left - start {
                    stack[sp] = (start, right);
                    sp += 1;
                    start = left + 1;
                } else {
                    stack[sp] = (left + 1, end);
                    sp += 1;
                    end = right;
                }
            } else {
                if c(p, start, end) > 0 {
                    sw(p, start, end);
                }
                break;
            }
        }
    }
}

#[derive(Clone, Copy)]
struct ColorRect {
    min: [i32; 3],
    max: [i32; 3],
}

fn get_next_color(color_used: &[bool; 256], palette: &[u32; 256], box_: &ColorRect) -> Option<(u8, usize)> {
    let mut rmin = [0xffff; 3];
    let mut rmax = [-0xffff; 3];
    let mut tmp: Vec<PalColor> = Vec::with_capacity(256);
    for i in 0..256 {
        let c = palette[i];
        let a = c >> 24;
        let lab = srgb_u8_to_oklab_int(c);
        let v = [lab.l, lab.a, lab.b];
        if color_used[i] || a != 0xff || (0..3).any(|k| v[k] < box_.min[k] || v[k] > box_.max[k]) {
            continue;
        }
        for k in 0..3 {
            rmin[k] = rmin[k].min(v[k]);
            rmax[k] = rmax[k].max(v[k]);
        }
        tmp.push(PalColor { value: lab, pal_id: i as u8 });
    }
    if tmp.is_empty() {
        return None;
    }
    let wl = rmax[0] - rmin[0];
    let wa = rmax[1] - rmin[1];
    let wb = rmax[2] - rmin[2];
    let mut longest = 0;
    if wb >= wl && wb >= wa {
        longest = 2;
    }
    if wa >= wl && wa >= wb {
        longest = 1;
    }
    if wl >= wa && wl >= wb {
        longest = 0;
    }
    let sign = |x: i32, y: i32| (x > y) as i32 - (x < y) as i32;
    match longest {
        0 => av_qsort(&mut tmp, |a, b| sign(a.value.l, b.value.l)),
        1 => av_qsort(&mut tmp, |a, b| sign(a.value.a, b.value.a)),
        _ => av_qsort(&mut tmp, |a, b| sign(a.value.b, b.value.b)),
    }
    Some((tmp[tmp.len() >> 1].pal_id, longest))
}

fn colormap_insert(map: &mut Vec<ColorNode>, color_used: &mut [bool; 256], palette: &[u32; 256], box_: &ColorRect) -> i32 {
    let Some((pal_id, component)) = get_next_color(color_used, palette, box_) else {
        return -1;
    };
    let cur_id = map.len();
    let c = color_from_srgb(palette[pal_id as usize]);
    map.push(ColorNode { c, palette_id: pal_id, split: component, left_id: -1, right_id: -1 });
    color_used[pal_id as usize] = true;

    let mut box1 = *box_;
    let mut box2 = *box_;
    let comp_value = c.lab[component];
    box1.max[component] = comp_value;
    box2.min[component] = (comp_value + 1).min(0xffff);

    let left = colormap_insert(map, color_used, palette, &box1);
    let mut right = -1;
    if box2.min[component] <= box2.max[component] {
        right = colormap_insert(map, color_used, palette, &box2);
    }
    map[cur_id].left_id = left;
    map[cur_id].right_id = right;
    cur_id as i32
}

/// Maps frames to one palette (pass 2 of Captare's GIF export).
pub struct PaletteUse {
    /// The palette as paletteuse outputs it: sorted by colour, transparency last.
    palette: [u32; 256],
    transparency_index: i32,
    map: Vec<ColorNode>,
    cache: ColorTable,
    dither: Dither,
    ordered_dither: [i32; 64],
    diff_mode: DiffMode,
    last_in: Option<Vec<u32>>,
    last_out: Option<Vec<u8>>,
}

fn dither_value(p: i32) -> i32 {
    let q = p ^ (p >> 3);
    (p & 4) >> 2 | (q & 4) >> 1 | (p & 2) << 1 | (q & 2) << 2 | (p & 1) << 4 | (q & 1) << 5
}

#[inline]
fn clip_u8(v: i32) -> u32 {
    v.clamp(0, 255) as u32
}

#[inline]
fn dither_color(px: u32, er: i32, eg: i32, eb: i32, scale: i32, shift: i32) -> u32 {
    (px & 0xff00_0000)
        | clip_u8((px >> 16 & 0xff) as i32 + (er * scale) / (1 << shift)) << 16
        | clip_u8((px >> 8 & 0xff) as i32 + (eg * scale) / (1 << shift)) << 8
        | clip_u8((px & 0xff) as i32 + (eb * scale) / (1 << shift))
}

impl PaletteUse {
    /// `palette`: 256 RGB32 entries as [`super::PaletteGen::palette`] gives them.
    pub fn new(palette: [u32; 256], dither: Dither, bayer_scale: u32, diff_mode: DiffMode) -> PaletteUse {
        let bayer_scale = bayer_scale.min(5) as i32;
        let mut ordered_dither = [0i32; 64];
        if dither == Dither::Bayer {
            let delta = 1 << (5 - bayer_scale);
            for (i, d) in ordered_dither.iter_mut().enumerate() {
                *d = (dither_value(i as i32) >> bayer_scale) - delta;
            }
        }
        // load_palette
        let mut pal = palette;
        let mut transparency_index = -1i32;
        for (i, &p) in pal.iter().enumerate() {
            if ((p >> 24) as i32) < TRANS_THRESH {
                transparency_index = i as i32;
            }
        }
        // load_colormap
        if transparency_index >= 0 {
            pal.swap(transparency_index as usize, 255);
        }
        let n = 256 - (transparency_index >= 0) as usize;
        // qsort with cmp_pal_entry; entries comparing equal have equal RGB, and the only
        // ones that may differ in alpha are transparent ones, which are all disabled below.
        pal[..n].sort_by_key(|c| c & 0xffffff);
        let mut color_used = [false; 256];
        let mut last_color = 0u32;
        for i in 0..256 {
            let c = pal[i];
            if i != 0 && c == last_color {
                color_used[i] = true;
                continue;
            }
            last_color = c;
            if ((c >> 24) as i32) < TRANS_THRESH {
                color_used[i] = true;
            }
        }
        let box_ = ColorRect { min: [-0xffff; 3], max: [0xffff; 3] };
        let mut map = Vec::with_capacity(256);
        colormap_insert(&mut map, &mut color_used, &pal, &box_);
        PaletteUse {
            palette: pal,
            // FFmpeg keeps the index found before the swap and sort (255 for palettegen's palettes).
            transparency_index,
            map,
            cache: ColorTable::new(),
            dither,
            ordered_dither,
            diff_mode,
            last_in: None,
            last_out: None,
        }
    }

    /// The palette of the mapped frames (what FFmpeg puts in the PAL8 frame's data[1]).
    pub fn palette(&self) -> &[u32; 256] {
        &self.palette
    }

    /// `color_get`.
    #[inline]
    fn color_get(&mut self, color: u32) -> u8 {
        if ((color >> 24) as i32) < TRANS_THRESH && self.transparency_index >= 0 {
            return self.transparency_index as u8;
        }
        if let Some(e) = self.cache.get(color) {
            return e as u8;
        }
        let info = color_from_srgb(color);
        let mut nearest = (usize::MAX, i32::MAX as i64);
        if !self.map.is_empty() {
            colormap_nearest_node(&self.map, 0, &info, &mut nearest);
        }
        let e = if nearest.0 == usize::MAX { 0 } else { self.map[nearest.0].palette_id };
        self.cache.insert(color, e as u32);
        e
    }

    #[inline]
    fn get_dst_color_err(&mut self, c: u32) -> (u8, i32, i32, i32) {
        let dstx = self.color_get(c);
        if dstx as i32 == self.transparency_index {
            return (dstx, 0, 0, 0);
        }
        let dstc = self.palette[dstx as usize];
        (
            dstx,
            (c >> 16 & 0xff) as i32 - (dstc >> 16 & 0xff) as i32,
            (c >> 8 & 0xff) as i32 - (dstc >> 8 & 0xff) as i32,
            (c & 0xff) as i32 - (dstc & 0xff) as i32,
        )
    }

    /// `apply_palette`: maps one BGRA frame.
    pub fn map(&mut self, frame: &VideoFrame) -> IndexedFrame {
        let (w, h) = (frame.width as usize, frame.height as usize);
        let mut src = rgb32_pixels(frame);
        let mut out = vec![0u8; w * h];

        // set_processing_window
        let (mut x_start, mut y_start, mut width, mut height) = (0usize, 0usize, w, h);
        if let (Some(prv_src), Some(prv_dst), DiffMode::Rectangle) = (&self.last_in, &self.last_out, self.diff_mode)
            && prv_src.len() == src.len()
            && w > 0
            && h > 0
        {
            let mut x_end = w - 1;
            let mut y_end = h - 1;
            while y_start < y_end && prv_src[y_start * w..(y_start + 1) * w] == src[y_start * w..(y_start + 1) * w] {
                out[y_start * w..(y_start + 1) * w].copy_from_slice(&prv_dst[y_start * w..(y_start + 1) * w]);
                y_start += 1;
            }
            while y_end > y_start && prv_src[y_end * w..(y_end + 1) * w] == src[y_end * w..(y_end + 1) * w] {
                out[y_end * w..(y_end + 1) * w].copy_from_slice(&prv_dst[y_end * w..(y_end + 1) * w]);
                y_end -= 1;
            }
            height = y_end + 1 - y_start;
            while x_start < x_end && (y_start..=y_end).all(|y| prv_src[y * w + x_start] == src[y * w + x_start]) {
                x_start += 1;
            }
            while x_end > x_start && (y_start..=y_end).all(|y| prv_src[y * w + x_end] == src[y * w + x_end]) {
                x_end -= 1;
            }
            width = x_end + 1 - x_start;
            for y in y_start..=y_end {
                out[y * w..y * w + x_start].copy_from_slice(&prv_dst[y * w..y * w + x_start]);
                out[y * w + x_end + 1..(y + 1) * w].copy_from_slice(&prv_dst[y * w + x_end + 1..(y + 1) * w]);
            }
        }
        // last_in keeps the input as it was before error diffusion touched it.
        let diffuses = !matches!(self.dither, Dither::None | Dither::Bayer);
        let keep_in = if self.diff_mode == DiffMode::Rectangle && diffuses { Some(src.clone()) } else { None };

        self.set_frame(&mut out, &mut src, w, x_start, y_start, width, height);

        if self.diff_mode == DiffMode::Rectangle {
            self.last_in = Some(keep_in.unwrap_or(src));
            self.last_out = Some(out.clone());
        }
        IndexedFrame {
            width: frame.width,
            height: frame.height,
            pixels: out,
            changed: (x_start as u32, y_start as u32, width as u32, height as u32),
            pts: frame.pts,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn set_frame(&mut self, dst: &mut [u8], src: &mut [u32], ls: usize, x_start: usize, y_start: usize, w: usize, h: usize) {
        let w = w + x_start;
        let h = h + y_start;
        let dither = self.dither;
        for y in y_start..h {
            let row = y * ls;
            if dither == Dither::Bayer {
                let od = &self.ordered_dither[(y & 7) << 3..((y & 7) << 3) + 8];
                let od: [i32; 8] = od.try_into().unwrap();
                // The last source pixel and answer per column of the 8x8 matrix: flat areas
                // repeat every 8 pixels. Same answers as color_get, without the table.
                let mut memo = [(u64::MAX, 0u8); 8];
                for x in x_start..w {
                    let px = src[row + x];
                    let m = &mut memo[x & 7];
                    if m.0 == px as u64 {
                        dst[row + x] = m.1;
                        continue;
                    }
                    let d = od[x & 7];
                    let color_new = (px & 0xff00_0000)
                        | clip_u8((px >> 16 & 0xff) as i32 + d) << 16
                        | clip_u8((px >> 8 & 0xff) as i32 + d) << 8
                        | clip_u8((px & 0xff) as i32 + d);
                    let idx = self.color_get(color_new);
                    memo[x & 7] = (px as u64, idx);
                    dst[row + x] = idx;
                }
                continue;
            }
            for x in x_start..w {
                let right = x + 1 < w;
                let right2 = x + 2 < w;
                let down = y + 1 < h;
                let down2 = y + 2 < h;
                let left = x > x_start;
                let left2 = x > x_start + 1;
                if dither == Dither::None {
                    dst[row + x] = self.color_get(src[row + x]);
                    continue;
                }
                let (color, er, eg, eb) = self.get_dst_color_err(src[row + x]);
                dst[row + x] = color;
                let mut put = |i: usize, scale: i32, shift: i32| src[i] = dither_color(src[i], er, eg, eb, scale, shift);
                let r = row + x;
                let d1 = r + ls;
                match dither {
                    Dither::Heckbert => {
                        if right {
                            put(r + 1, 3, 3);
                        }
                        if down {
                            put(d1, 3, 3);
                        }
                        if right && down {
                            put(d1 + 1, 2, 3);
                        }
                    }
                    Dither::FloydSteinberg => {
                        if right {
                            put(r + 1, 7, 4);
                        }
                        if left && down {
                            put(d1 - 1, 3, 4);
                        }
                        if down {
                            put(d1, 5, 4);
                        }
                        if right && down {
                            put(d1 + 1, 1, 4);
                        }
                    }
                    Dither::Sierra2 => {
                        if right {
                            put(r + 1, 4, 4);
                        }
                        if right2 {
                            put(r + 2, 3, 4);
                        }
                        if down {
                            if left2 {
                                put(d1 - 2, 1, 4);
                            }
                            if left {
                                put(d1 - 1, 2, 4);
                            }
                            put(d1, 3, 4);
                            if right {
                                put(d1 + 1, 2, 4);
                            }
                            if right2 {
                                put(d1 + 2, 1, 4);
                            }
                        }
                    }
                    Dither::Sierra2_4a => {
                        if right {
                            put(r + 1, 2, 2);
                        }
                        if left && down {
                            put(d1 - 1, 1, 2);
                        }
                        if down {
                            put(d1, 1, 2);
                        }
                    }
                    Dither::Sierra3 => {
                        if right {
                            put(r + 1, 5, 5);
                        }
                        if right2 {
                            put(r + 2, 3, 5);
                        }
                        if down {
                            if left2 {
                                put(d1 - 2, 2, 5);
                            }
                            if left {
                                put(d1 - 1, 4, 5);
                            }
                            put(d1, 5, 5);
                            if right {
                                put(d1 + 1, 4, 5);
                            }
                            if right2 {
                                put(d1 + 2, 2, 5);
                            }
                            if down2 {
                                let d2 = d1 + ls;
                                if left {
                                    put(d2 - 1, 2, 5);
                                }
                                put(d2, 3, 5);
                                if right {
                                    put(d2 + 1, 2, 5);
                                }
                            }
                        }
                    }
                    Dither::Burkes => {
                        if right {
                            put(r + 1, 8, 5);
                        }
                        if right2 {
                            put(r + 2, 4, 5);
                        }
                        if down {
                            if left2 {
                                put(d1 - 2, 2, 5);
                            }
                            if left {
                                put(d1 - 1, 4, 5);
                            }
                            put(d1, 8, 5);
                            if right {
                                put(d1 + 1, 4, 5);
                            }
                            if right2 {
                                put(d1 + 2, 2, 5);
                            }
                        }
                    }
                    Dither::Atkinson => {
                        if right {
                            put(r + 1, 1, 3);
                        }
                        if right2 {
                            put(r + 2, 1, 3);
                        }
                        if down {
                            if left {
                                put(d1 - 1, 1, 3);
                            }
                            put(d1, 1, 3);
                            if right {
                                put(d1 + 1, 1, 3);
                            }
                            if down2 {
                                put(d1 + ls, 1, 3);
                            }
                        }
                    }
                    Dither::None | Dither::Bayer => unreachable!(),
                }
            }
        }
    }
}
