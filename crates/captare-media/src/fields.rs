//! Whether an H.264 or HEVC picture is made of two fields, and which of them comes first, as
//! FFmpeg's decoders say it (`AV_FRAME_FLAG_INTERLACED`, `AV_FRAME_FLAG_TOP_FIELD_FIRST`). The
//! system's decoders don't, so it is read from the stream itself.
//!
//! Follows libavcodec/h264_slice.c (`h264_export_frame_props`, `h264_field_start`,
//! `h264_slice_header_parse`), libavcodec/h264_parse.c (`ff_h264_init_poc`), libavcodec/h264_sei.c
//! (`ff_h264_sei_process_picture_timing`), libavcodec/hevc/sei.c (`decode_nal_sei_pic_timing`) and
//! libavcodec/hevc/refs.c (`alloc_frame`).
//!
//! Rust port of FFmpeg (LGPL-2.1-or-later), see NOTICE

use std::path::Path;

use anyhow::Result;

use crate::avc::rbsp;
use crate::colour::{Br, H264Sps, Order, h264_extradata_nals, h264_sps, hevc_extradata_nals, hevc_field_info, packet_nals};
use crate::demux::any::Demuxer;
use crate::demux::es::{Format, Frames, video_start};
use crate::types::{Codec, annexb_nals};

/// How far pictures may be from the order they are shown in: after so many that are shown later,
/// the one looked for can't come any more.
const REORDER: usize = 32;

/// The picture shown at `secs`: whether the top field comes first, `None` when it isn't made of
/// two fields, or the file or its codec says nothing.
pub fn shown_at(path: &Path, secs: f64, from_start: bool) -> Option<bool> {
    look(path, secs, from_start).unwrap_or_else(|e| {
        log::debug!("{}: no field order: {e:#}", path.display());
        None
    })
}

fn look(path: &Path, secs: f64, from_start: bool) -> Result<Option<bool>> {
    let mut near = Nearest { secs, best: None, later: 0 };
    if let Some(mut d) = Demuxer::open(path)? {
        let Some((track, t)) = d.tracks().iter().enumerate().find(|(_, t)| t.is_video()) else { return Ok(None) };
        let (tb, hevc) = (t.time_base.as_f64(), t.codec == Codec::Hevc);
        if !hevc && t.codec != Codec::H264 {
            return Ok(None);
        }
        let mut state = Stream::new(hevc);
        let (sets, size) = if hevc { hevc_extradata_nals(&t.extradata) } else { h264_extradata_nals(&t.extradata) };
        sets.iter().for_each(|n| state.nal(n));
        if !from_start {
            d.seek_shown(secs, track)?;
        }
        while let Some((p, _)) = d.next()? {
            if p.track != track {
                continue;
            }
            packet_nals(&p.data, size).iter().for_each(|n| state.nal(n));
            if near.take(p.pts as f64 * tb, &state) {
                break;
            }
        }
        return Ok(near.best.and_then(|b| b.1));
    }
    let avi = Frames::open_avi_video(path)?.map(|f| f.0);
    let mut f = match avi {
        Some(f) => f,
        None => match Frames::open_flv_video(path)? {
            Some(f) => f,
            None => match Frames::open_video(path)? {
                Some(f) => f,
                None => return Ok(None),
            },
        },
    };
    let Format::Video(codec @ ("h264" | "hevc")) = f.format else { return Ok(None) };
    if !from_start {
        f.seek(secs)?;
    }
    let mut state = Stream::new(codec == "hevc");
    if !from_start {
        // The settings may stand at the start of the file only.
        let start = video_start(path).unwrap_or_default();
        let (sets, _) = h264_extradata_nals(&start.extradata);
        let first = annexb_nals(&start.first);
        for n in sets.iter().chain(&first) {
            if state.is_set(n) {
                state.nal(n);
            }
        }
    }
    // What comes may begin and end inside a picture, or a unit: `held` is what waits for its end.
    let (mut held, mut time) = (Vec::new(), None::<f64>);
    loop {
        let next = f.next()?;
        let ended = next.is_none();
        if let Some((data, at)) = next {
            // The units already here belong to what came before.
            held.extend_from_slice(&data);
            let whole = held.windows(3).rposition(|w| w == [0, 0, 1]).unwrap_or(0);
            let rest = held.split_off(whole);
            annexb_nals(&held).iter().for_each(|n| state.nal(n));
            held = rest;
            time.get_or_insert(at);
            if near.take(time.unwrap_or(at), &state) {
                break;
            }
            time = Some(at);
        }
        if ended {
            annexb_nals(&held).iter().for_each(|n| state.nal(n));
            near.take(time.unwrap_or(0.0), &state);
            break;
        }
    }
    Ok(near.best.and_then(|b| b.1))
}

/// What a piece of H.264 is.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Piece {
    Whole,
    /// One field, whose other one is still to come.
    First,
    /// The field that the last piece waited for.
    Second,
}

/// Tells which pieces of H.264 are one picture together: each of its fields may be stored by
/// itself.
pub struct Pairs {
    stream: Stream,
    /// The size of the units' lengths, where they have those.
    size: usize,
}

impl Pairs {
    /// `sets`: the parameter sets as the container has them.
    pub fn new(sets: &[u8]) -> Pairs {
        let mut stream = Stream::new(false);
        let (nals, size) = h264_extradata_nals(sets);
        nals.iter().filter(|n| stream.is_set(n)).copied().collect::<Vec<_>>().into_iter().for_each(|n| stream.nal(n));
        Pairs { stream, size }
    }

    /// For the stream of a file whose parameter sets may stand at its start only.
    pub fn of_stream(path: &Path) -> Pairs {
        Pairs::new(&sets_at_start(path, false).unwrap_or_default())
    }

    /// The next piece comes from elsewhere.
    pub fn clear(&mut self) {
        (self.stream.first, self.stream.in_slices) = (None, false);
    }

    pub fn piece(&mut self, data: &[u8]) -> Piece {
        let waited = self.stream.first.is_some();
        (self.stream.began, self.stream.paired) = (false, false);
        packet_nals(data, self.size).iter().for_each(|n| self.stream.nal(n));
        match &self.stream {
            s if s.first.is_some() => Piece::First,
            s if waited && s.paired && !s.began => Piece::Second,
            _ => Piece::Whole,
        }
    }
}

/// Numbers the pictures of H.264 (frame_num) from 0 where decoding begins at a key frame that
/// isn't an IDR picture. FFmpeg's decoder makes up the pictures missing before such a one, by its
/// number, and GStreamer's part around it (1.24) loses the key frame when one of those is let go.
/// Only how far the numbers are apart says anything, so the pictures stay what they are.
#[cfg(target_os = "linux")]
pub struct FromZero {
    stream: Stream,
    /// The size of the units' lengths, where they have those.
    size: usize,
    /// What is taken off, once known, and the last number read.
    by: Option<u32>,
    last: u32,
}

#[cfg(target_os = "linux")]
impl FromZero {
    /// `sets`: the parameter sets as the container has them.
    pub fn new(sets: &[u8]) -> FromZero {
        let Pairs { stream, size } = Pairs::new(sets);
        FromZero { stream, size, by: None, last: 0 }
    }

    /// Decoding begins anew.
    pub fn restart(&mut self) {
        self.by = None;
    }

    pub fn picture(&mut self, data: &mut Vec<u8>) {
        let start = data.as_ptr() as usize;
        let mut changed = Vec::new();
        for nal in packet_nals(data, self.size) {
            match nal[0] & 31 {
                7 | 8 => self.stream.nal(nal),
                kind @ (1 | 2 | 5) => {
                    let Some((at, bits, number)) = self.stream.frame_num(nal) else { continue };
                    let all = (1u32 << bits) - 1;
                    if self.by.is_none() {
                        (self.by, self.last) = (Some(number), number);
                    }
                    // (From an IDR picture on they are right. So they are after a picture that has
                    // the decoder forget all before it, which shows by their beginning again.)
                    if kind == 5 || number <= 1 && number != self.last && number != (self.last + 1) & all {
                        self.by = Some(0);
                    }
                    self.last = number;
                    let Some(by @ 1..) = self.by else { continue };
                    // Up to where what follows is written the same whatever comes before it.
                    let cut = (24..nal.len()).find(|i| nal[i - 1] > 3).unwrap_or(nal.len());
                    let mut head = rbsp(&nal[..cut]);
                    if at + bits as usize > head.len() * 8 {
                        continue;
                    }
                    let number = number.wrapping_sub(by) & all;
                    for i in 0..bits as usize {
                        let (byte, bit) = ((at + i) / 8, 7 - (at + i) % 8);
                        head[byte] = head[byte] & !(1 << bit) | ((number >> (bits as usize - 1 - i) & 1) as u8) << bit;
                    }
                    changed.push((nal.as_ptr() as usize - start, cut, nal.len(), crate::avc::escape(&head)));
                }
                _ => {}
            }
        }
        for (at, cut, len, head) in changed.into_iter().rev() {
            if !data[..at].ends_with(&[0, 0, 1]) {
                let len = (len - cut + head.len()).to_be_bytes();
                data[at - self.size..at].copy_from_slice(&len[len.len() - self.size..]);
            }
            data.splice(at..at + cut, head);
        }
    }
}

/// Whether H.264 with these parameter sets may have pictures of two fields.
#[cfg(target_os = "linux")]
pub fn may_have_fields(sets: &[u8]) -> bool {
    annexb_nals(sets).iter().filter(|n| n[0] & 31 == 7).filter_map(|n| h264_sps(n)).any(|s| !s.frame_mbs_only)
}

/// The parameter sets that a file of H.264 (or HEVC) begins with, with start codes.
pub fn sets_at_start(path: &Path, hevc: bool) -> Option<Vec<u8>> {
    let start = video_start(path)?;
    let start = crate::avc::as_stream(&start.extradata).map_or(start.first, |a| a.1);
    let stream = Stream::new(hevc);
    let all: Vec<u8> = annexb_nals(&start).into_iter().filter(|n| stream.is_set(n)).flat_map(|n| [&[0, 0, 0, 1], n].concat()).collect();
    (!all.is_empty()).then_some(all)
}

/// Finds the picture shown nearest to a time.
struct Nearest {
    secs: f64,
    /// How far it is, and what it is.
    best: Option<(f64, Option<bool>)>,
    later: usize,
}

impl Nearest {
    /// The last picture of `state` is shown at `at`; whether the search is over.
    fn take(&mut self, at: f64, state: &Stream) -> bool {
        let Some(fields) = state.last else { return false };
        let far = (at - self.secs).abs();
        if self.best.is_none_or(|b| far < b.0) {
            self.best = Some((far, fields));
        }
        self.later += (at > self.secs) as usize;
        far < 1e-4 || self.later > REORDER
    }
}

/// What the decoder knows while it goes through a stream.
struct Stream {
    hevc: bool,
    /// What the last whole picture is.
    last: Option<Option<bool>>,
    // H.264
    sps: [Option<H264Sps>; 32],
    /// The SPS it belongs to and pic_order_present.
    pps: Vec<Option<(u32, bool)>>,
    /// The picture timing of the picture being read.
    timing: Option<Vec<u8>>,
    /// Slices came since the last unit of another kind.
    in_slices: bool,
    /// The first field of a picture whose second one is still to come.
    first: Option<Slice>,
    /// Since they were last cleared: a first field came, and a second one to the first.
    began: bool,
    paired: bool,
    was_interlaced: bool,
    // HEVC
    field_info: [Option<bool>; 16],
    active: usize,
    /// 1: a top field, 2: a bottom field.
    field: u8,
}

#[derive(Clone, Copy, PartialEq)]
enum Shape {
    Frame,
    Top,
    Bottom,
}

/// The start of a slice.
#[derive(Clone, Copy)]
struct Slice {
    sps: H264Sps,
    frame_num: u32,
    shape: Shape,
    lsb: u32,
    /// How much later the bottom field is shown, for a frame.
    delta_bottom: i64,
    /// Order type 1: of a field.
    delta: i64,
}

impl Stream {
    fn new(hevc: bool) -> Stream {
        Stream { hevc, last: None, sps: [None; 32], pps: vec![None; 256], timing: None, in_slices: false, first: None, began: false, paired: false, was_interlaced: true, field_info: [None; 16], active: 0, field: 0 }
    }

    /// Whether it is a parameter set.
    fn is_set(&self, nal: &[u8]) -> bool {
        nal.first().is_some_and(|b| if self.hevc { matches!(b >> 1 & 0x3F, 32..=34) } else { matches!(b & 31, 7 | 8) })
    }

    fn nal(&mut self, nal: &[u8]) {
        if self.hevc { self.hevc_nal(nal) } else { self.h264_nal(nal) }
    }

    fn h264_nal(&mut self, nal: &[u8]) {
        let Some(&head) = nal.first() else { return };
        let kind = head & 0x1F;
        if matches!(kind, 1 | 2 | 5) {
            // (The start is enough: nothing looked at is far into it.)
            if let Some(s) = self.slice(&nal[..nal.len().min(64)], kind == 5) {
                self.picture(s);
            }
            self.in_slices = true;
            return;
        }
        if matches!(kind, 6..=9) && std::mem::take(&mut self.in_slices) && self.first.is_none() {
            self.timing = None;
        }
        match kind {
            6 => {
                for (what, body) in messages(&rbsp(nal)[1..]) {
                    // (FFmpeg has room for 40 bytes.)
                    if what == 1 && body.len() <= 40 {
                        self.timing = Some(body.to_vec());
                    }
                }
            }
            7 => {
                if let Some(s) = h264_sps(nal) {
                    self.sps[s.id as usize] = Some(s);
                }
            }
            8 => {
                let r = rbsp(nal);
                let mut g = Br::new(&r[1..]);
                if let (Some(p @ 0..256), Some(s @ 0..32)) = (g.ue(), g.ue()) {
                    g.bit(); // entropy_coding_mode_flag
                    self.pps[p as usize] = Some((s, g.flag()));
                }
            }
            _ => {}
        }
    }

    /// Where in a slice, emulation prevention removed, its picture's number is: the bit, how many
    /// bits, and the number. (Not where the order of the pictures is counted from it in a cycle.)
    #[cfg(target_os = "linux")]
    fn frame_num(&self, nal: &[u8]) -> Option<(usize, u32, u32)> {
        let r = rbsp(&nal[..nal.len().min(64)]);
        let mut g = Br::new(&r[1..]);
        g.ue()?; // first_mb_in_slice
        g.ue()?; // slice_type
        let sps = self.sps[(*self.pps.get(g.ue()? as usize)?)?.0 as usize]?;
        if matches!(sps.order, Order::Cycle { .. }) {
            return None;
        }
        let at = r.len() * 8 - g.left().max(0) as usize;
        Some((at, sps.frame_num_bits, g.bits(sps.frame_num_bits)))
    }

    /// The start of the first slice of a picture or field.
    fn slice(&self, nal: &[u8], idr: bool) -> Option<Slice> {
        let r = rbsp(nal);
        let mut g = Br::new(&r[1..]);
        if g.ue()? != 0 {
            return None; // not the first of its picture
        }
        g.ue()?; // slice_type
        let (id, order_present) = (*self.pps.get(g.ue()? as usize)?)?;
        let sps = self.sps[id as usize]?;
        let frame_num = g.bits(sps.frame_num_bits);
        let shape = if sps.frame_mbs_only || !g.flag() {
            Shape::Frame
        } else if g.flag() {
            Shape::Bottom
        } else {
            Shape::Top
        };
        if idr {
            g.ue(); // idr_pic_id
        }
        let mut s = Slice { sps, frame_num, shape, lsb: 0, delta_bottom: 0, delta: 0 };
        let of_frame = order_present && shape == Shape::Frame;
        match sps.order {
            Order::Lsb { bits } => {
                s.lsb = g.bits(bits);
                if of_frame {
                    s.delta_bottom = g.se()?;
                }
            }
            Order::Cycle { always_zero, top_to_bottom } => {
                s.delta_bottom = top_to_bottom;
                if !always_zero {
                    s.delta = g.se()?;
                    if of_frame {
                        s.delta_bottom += g.se()?;
                    }
                }
            }
            Order::Decoding => {}
        }
        Some(s)
    }

    /// `h264_export_frame_props`, for a frame or once both fields are there.
    fn picture(&mut self, s: Slice) {
        let fields = s.shape != Shape::Frame;
        // How much later the bottom field is shown.
        let later = if fields {
            let pair = self.first.take().filter(|f| f.frame_num == s.frame_num && f.shape != s.shape);
            let Some(f) = pair else {
                self.first = Some(s);
                self.began = true;
                return;
            };
            self.paired = true;
            let (top, bottom) = if s.shape == Shape::Bottom { (f, s) } else { (s, f) };
            match s.sps.order {
                Order::Lsb { bits } => {
                    // (The counter starts again at its end.)
                    let (d, all) = (bottom.lsb as i64 - top.lsb as i64, 1i64 << bits);
                    (d + all / 2).rem_euclid(all) - all / 2
                }
                Order::Cycle { top_to_bottom, .. } => top_to_bottom + bottom.delta - top.delta,
                Order::Decoding => 0,
            }
        } else {
            self.first = None;
            s.delta_bottom
        };
        let coded = fields || s.sps.mb_aff;
        // (What is damaged counts as not there.)
        let timing = self.timing.as_deref().and_then(|t| s.sps.picture_timing(t));
        let mut interlaced = coded;
        if let Some((shape, kinds)) = timing {
            interlaced = match shape {
                1 | 2 => true,
                3 | 4 => coded || self.was_interlaced,
                _ => false,
            };
            if kinds & 3 != 0 && shape <= 4 {
                interlaced = kinds & 2 != 0;
            }
        }
        self.was_interlaced = interlaced;
        let top_first = match (later, timing) {
            (0, Some((shape, _))) => matches!(shape, 3 | 5),
            (0, None) => interlaced,
            (l, _) => l > 0,
        };
        self.last = Some(interlaced.then_some(top_first));
    }

    fn hevc_nal(&mut self, nal: &[u8]) {
        let &[a, b, ..] = nal else { return };
        // The base layer only.
        if (a & 1) << 5 | b >> 3 != 0 {
            return;
        }
        match a >> 1 & 0x3F {
            0..=31 => {
                // first_slice_segment_in_pic_flag
                if nal.get(2).is_some_and(|b| b & 0x80 != 0) {
                    self.last = Some((self.field != 0).then_some(self.field == 1));
                }
            }
            33 => {
                if let Some((id, info)) = hevc_field_info(nal) {
                    self.field_info[id as usize] = Some(info);
                }
            }
            39 => {
                for (what, body) in messages(&rbsp(nal)[2..]) {
                    let mut g = Br::new(body);
                    match what {
                        1 if self.field_info[self.active] == Some(true) => {
                            self.field = match g.bits(4) {
                                1 | 9 | 11 => 1,
                                2 | 10 | 12 => 2,
                                _ => 0,
                            }
                        }
                        129 => {
                            g.bits(6); // active_video_parameter_set_id, two flags
                            g.ue(); // num_sps_ids_minus1
                            if let Some(id @ 0..16) = g.ue() {
                                self.active = id as usize;
                            }
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
}

impl H264Sps {
    /// pic_struct and the kinds of its clock stamps, where the stream has them.
    fn picture_timing(&self, body: &[u8]) -> Option<(u32, u32)> {
        if !self.pic_struct_present {
            return None;
        }
        let mut g = Br::new(body);
        if let Some((removal, output, _)) = self.delay_bits {
            g.skip((removal + output) as u64);
        }
        let shape = g.bits(4);
        let stamps = *[1, 1, 1, 2, 2, 3, 3, 2, 3].get(shape as usize)?;
        let mut kinds = 0;
        for _ in 0..stamps {
            if !g.flag() {
                continue;
            }
            kinds |= 1 << g.bits(2);
            g.bits(6); // nuit_field_based_flag, counting_type
            let full = g.flag();
            g.bits(10); // discontinuity_flag, cnt_dropped_flag, n_frames
            if full {
                g.bits(17);
            } else if g.flag() {
                g.bits(6);
                if g.flag() {
                    g.bits(6);
                    if g.flag() {
                        g.bits(5);
                    }
                }
            }
            g.skip(self.delay_bits.map_or(24, |d| d.2) as u64);
        }
        Some((shape, kinds))
    }
}

/// The messages of a supplemental information unit: what each is, and its bytes.
fn messages(mut b: &[u8]) -> Vec<(u32, &[u8])> {
    fn number(b: &mut &[u8]) -> Option<u32> {
        let mut n = 0u32;
        loop {
            let (&x, rest) = b.split_first()?;
            *b = rest;
            n = n.checked_add(x as u32)?;
            if x != 0xFF {
                return Some(n);
            }
        }
    }
    let mut all = Vec::new();
    // (After the last one only the end mark is left.)
    while b.len() > 2 {
        let (Some(what), Some(len)) = (number(&mut b), number(&mut b)) else { break };
        let Some((body, rest)) = b.split_at_checked(len as usize) else { break };
        all.push((what, body));
        b = rest;
    }
    all
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Damaged units are passed over.
    #[test]
    fn any_bytes_are_survived() {
        let mut x = 7u32;
        for hevc in [false, true] {
            let mut s = Stream::new(hevc);
            for _ in 0..200_000 {
                let mut next = || {
                    x ^= x << 13;
                    x ^= x >> 17;
                    x ^= x << 5;
                    x
                };
                let n = next() as usize % 40;
                let mut nal: Vec<u8> = (0..n).map(|_| next() as u8).collect();
                if let Some(b) = nal.first_mut() {
                    let kinds: &[u8] = if hevc { &[0, 2, 33 << 1, 39 << 1] } else { &[1, 5, 6, 7, 8, 9] };
                    *b = kinds[next() as usize % kinds.len()];
                }
                s.nal(&nal);
            }
        }
    }

    /// The stream of pictures coded as two fields each, which no encoder here writes: every
    /// field is a whole picture of `frames` (x264's, key frames only), with another start.
    #[cfg(all(feature = "worker", any(windows, target_os = "linux")))]
    fn in_fields(frames: &[u8], top_first: bool) -> Vec<u8> {
        #[derive(Default)]
        struct Bits(Vec<bool>);
        impl Bits {
            fn bits(&mut self, v: u32, n: u32) -> &mut Bits {
                self.0.extend((0..n).rev().map(|i| v >> i & 1 == 1));
                self
            }
            fn ue(&mut self, v: u32) -> &mut Bits {
                let n = 32 - (v + 1).leading_zeros();
                self.bits(0, n - 1).bits(v + 1, n)
            }
        }
        let nals = annexb_nals(frames);
        let sps = nals.iter().find(|n| n[0] & 31 == 7).and_then(|n| h264_sps(n)).unwrap();
        let mut out = Vec::new();
        let mut unit = |head: u8, b: &Bits| {
            out.extend_from_slice(&[0, 0, 0, 1, head]);
            let mut zeros = 0;
            for byte in b.0.chunks(8) {
                let x = byte.iter().enumerate().fold(0u8, |a, (i, b)| a | (*b as u8) << (7 - i));
                if zeros >= 2 && x <= 3 {
                    out.push(3);
                    zeros = 0;
                }
                zeros = if x == 0 { zeros + 1 } else { 0 };
                out.push(x);
            }
        };
        let mut b = Bits::default();
        b.bits(77, 8).bits(0, 8).bits(30, 8).ue(0).ue(0).ue(0).ue(0).ue(1).bits(0, 1); // ids, 4-bit counters, 1 reference
        b.ue(3).ue(3).bits(0, 1).bits(0, 1).bits(1, 1).bits(0, 1).bits(0, 1).bits(1, 1); // 64 wide, fields of 64 rows
        unit(0x67, &b);
        let pps = rbsp(nals.iter().find(|n| n[0] & 31 == 8).unwrap());
        let mut b = Bits::default();
        pps[1..].iter().for_each(|x| _ = b.bits(*x as u32, 8));
        unit(0x68, &b);
        for (i, nal) in nals.iter().filter(|n| n[0] & 31 == 5).enumerate() {
            let r = rbsp(nal);
            let mut g = Br::new(&r[1..]);
            let (second, bottom) = (i % 2 == 1, (i % 2 == 1) == top_first);
            let mut b = Bits::default();
            (0..3).for_each(|_| _ = b.ue(g.ue().unwrap())); // first_mb_in_slice, slice_type, the PPS
            g.bits(sps.frame_num_bits);
            b.bits(0, 4).bits(1, 1).bits(bottom as u32, 1);
            g.ue();
            if !second {
                b.ue(i as u32 / 2 % 2);
            }
            if let Order::Lsb { bits } = sps.order {
                g.bits(bits);
            }
            b.bits(second as u32, 4);
            g.bits(2);
            b.bits(0, if second { 1 } else { 2 });
            while g.left() > 0 {
                b.bits(g.bit(), 1);
            }
            unit(if second { 0x61 } else { 0x65 }, &b);
        }
        out
    }

    /// How FFmpeg marks interlaced sources is how they are marked, whatever way the stream says
    /// so, also from a later picture on.
    #[cfg(all(feature = "worker", any(windows, target_os = "linux")))]
    #[test]
    fn interlaced_sources_are_marked_as_ffmpeg_marks_them() {
        use crate::convert::{Options, Preset, convert};
        let Some(ff) = crate::filter::reftool::ffmpeg() else { return };
        // (At this width x264's AVX-512 code takes in memory past a row, so its files would differ
        // from run to run on such processors: see x264_banner::asm.)
        let x264 = |p: &'static str| {
            let p: &'static str = Box::leak(crate::x264_banner::asm(160).map_or(p.to_string(), |a| format!("{p}:asm={a}")).into_boxed_str());
            vec!["-c:v", "libx264", "-preset", "fast", "-bf", "2", "-g", "25", "-x264-params", p]
        };
        let x265 = |p: &'static str| vec!["-c:v", "libx265", "-preset", "ultrafast", "-x265-params", p];
        let cases: Vec<(&str, Vec<&str>, &[&str])> = vec![
            ("tff", x264("tff=1"), &["mp4", "mkv", "ts", "flv", "avi", "mpg"]),
            ("bff", x264("bff=1"), &["mp4", "mkv", "ts", "flv", "avi", "mpg"]),
            ("tff-hrd", x264("tff=1:nal-hrd=vbr:vbv-maxrate=2000:vbv-bufsize=2000"), &["mp4", "ts"]),
            ("fake", x264("fake-interlaced=1"), &["mp4"]),
            ("fake-struct", x264("fake-interlaced=1:pic-struct=1"), &["mp4", "ts"]),
            ("film", x264("pic-struct=1"), &["mp4", "ts"]),
            ("hevc-tff", x265("log-level=none:keyint=25:interlace=tff"), &["mp4", "mkv", "ts"]),
            ("hevc-bff", x265("log-level=none:keyint=25:interlace=bff"), &["mp4", "mkv", "ts"]),
            ("hevc", x265("log-level=none:keyint=25"), &["mp4", "ts"]),
            ("fields-top", vec![], &["mp4", "mkv", "ts", "avi"]),
            ("fields-bottom", vec![], &["mp4", "mkv", "ts", "avi"]),
        ];
        let marks = |f: &str| {
            let said = ff.run_log(&["-hide_banner", "-i", f, "-map", "0:v", "-c", "copy", "-f", "null", "-"]);
            let line = said.lines().find(|l| l.contains("Video:")).unwrap_or_else(|| panic!("{f}: {said}")).to_string();
            ["top coded first (swapped)", "bottom coded first (swapped)", "top first", "bottom first", "progressive"].into_iter().find(|m| line.contains(m)).unwrap_or("nothing")
        };
        let raw = ff.path("frames.h264");
        ff.run(&["-v", "error", "-f", "lavfi", "-i", "testsrc2=size=64x64:rate=50:duration=3", "-pix_fmt", "yuv420p", "-c:v", "libx264", "-profile:v", "baseline", "-g", "1", "-x264-params", "threads=1:slices=1", &raw]);
        let raw = std::fs::read(raw).unwrap();
        let (mut bad, mut seen) = (Vec::new(), std::collections::BTreeSet::new());
        for (name, args, kinds) in cases {
            for kind in kinds {
                let f = ff.path(&format!("{name}.{kind}"));
                let muxer: &[&str] = if *kind == "mpg" { &["-f", "vob"] } else { &[] };
                if let Some(order) = name.strip_prefix("fields-") {
                    let stream = ff.file("fields.h264", &in_fields(&raw, order == "top"));
                    ff.run(&["-v", "error", "-y", "-framerate", "50", "-f", "h264", "-i", &stream, "-c", "copy", "-r", "50", "-bsf:v", "setts=ts=N/50/TB:duration=1/50/TB", &f]);
                } else {
                    ff.run(&[&["-v", "error", "-f", "lavfi", "-i", "testsrc2=size=160x96:rate=25:duration=3", "-pix_fmt", "yuv420p"][..], &args, muxer, &[&f]].concat());
                }
                for (preset, ext) in [(Preset::Mp4H265, "mp4"), (Preset::WebmVp9, "webm")] {
                    for start in [None, Some(1.3)] {
                        let o = Options { start, ..Options::new(preset) };
                        let (want, got) = (ff.path(&format!("ff.{ext}")), ff.path(&format!("ours.{ext}")));
                        let made = convert(Path::new(&f), Path::new(&got), &o, &mut |_| {}, &std::sync::atomic::AtomicBool::new(false));
                        if crate::decode::by_openh264() && made.as_ref().is_err_and(|e| e.is::<crate::decode::UndecodableVideo>()) {
                            continue;
                        }
                        made.unwrap_or_else(|e| panic!("{name}.{kind} to {ext} from {start:?}: {e:#}"));
                        let codec: &[&str] = if ext == "mp4" { &["-c:v", "libx265", "-x265-params", "log-level=none", "-preset", "ultrafast"] } else { &["-c:v", "libvpx-vp9", "-deadline", "realtime", "-cpu-used", "8"] };
                        let from: &[&str] = if start.is_some() { &["-ss", "1.3"] } else { &[] };
                        // (Sent to a time in MPEG's own streams, FFmpeg lands late: it reads from
                        // their start.)
                        let (before, after) = if matches!(*kind, "ts" | "mpg") { (&[][..], from) } else { (from, &[][..]) };
                        ff.run(&[&["-v", "error", "-y"][..], before, &["-i", &f], after, &["-vf", "scale=trunc(iw/2)*2:trunc(ih/2)*2", "-pix_fmt", "yuv420p"], codec, &[&want]].concat());
                        if std::fs::metadata(&want).unwrap().len() < 1500 {
                            panic!("{name}.{kind}: FFmpeg wrote nothing");
                        }
                        let (a, b) = (marks(&want), marks(&got));
                        seen.insert(a);
                        if start.is_none() {
                            let times = |f: &str| {
                                let crc = ff.run(&["-v", "error", "-i", f, "-map", "0:v", "-c", "copy", "-f", "framecrc", "-"]);
                                let mut all: Vec<i64> = String::from_utf8_lossy(&crc).lines().filter(|l| !l.starts_with('#')).map(|l| l.split(',').nth(2).unwrap().trim().parse().unwrap()).collect();
                                all.sort();
                                all
                            };
                            let (a, b) = (times(&want), times(&got));
                            if a != b {
                                let at = a.iter().zip(&b).position(|(a, b)| a != b).unwrap_or(a.len().min(b.len())).saturating_sub(2);
                                let near = |t: &[i64]| t.iter().skip(at).take(8).copied().collect::<Vec<_>>();
                                bad.push(format!("{name}.{kind} to {ext}: {} pictures, from {at} on at {:?}, FFmpeg's {} at {:?}", b.len(), near(&b), a.len(), near(&a)));
                            }
                        }
                        if a != b {
                            bad.push(format!("{name}.{kind} to {ext} from {start:?}: {b}, FFmpeg's {a}"));
                        }
                    }
                }
            }
        }
        assert!(bad.is_empty(), "{bad:#?}");
        assert!(seen.len() >= 3, "{seen:?}");
    }

    /// Pictures numbered from 0, from a key frame that isn't an IDR picture on: FFmpeg decodes
    /// the same ones, up to an IDR picture and after it, as a stream and with lengths.
    #[cfg(target_os = "linux")]
    #[test]
    fn numbered_from_zero_the_pictures_are_the_same() {
        let Some(ff) = crate::filter::reftool::ffmpeg() else { return };
        for (refs, more) in [("4", "slices=4"), ("1", "cabac=0"), ("3", "b-pyramid=strict:nal-hrd=vbr:vbv-maxrate=900:vbv-bufsize=900")] {
            let f = ff.path("open.h264");
            ff.run(&["-v", "error", "-f", "lavfi", "-i", "testsrc2=size=160x96:rate=25:duration=3", "-pix_fmt", "yuv420p", "-c:v", "libx264", "-bf", "2", "-g", "17", "-refs", refs, "-force_key_frames", "expr:eq(n,51)", "-x264-params", &format!("open-gop=1:{more}"), &f]);
            let all = std::fs::read(&f).unwrap();
            let sets: Vec<u8> = annexb_nals(&all).into_iter().take_while(|n| n[0] & 31 != 5).filter(|n| matches!(n[0] & 31, 7 | 8)).flat_map(|n| [&[0, 0, 0, 1], n].concat()).collect();
            // Its pictures, each with what comes before its slices.
            let (mut pictures, mut slices): (Vec<Vec<u8>>, bool) = (vec![Vec::new()], false);
            for n in annexb_nals(&all) {
                let slice = matches!(n[0] & 31, 1 | 5);
                // (The first one of a picture begins with a set bit: first_mb_in_slice is 0.)
                if slices && (!slice || n[1] & 0x80 != 0) {
                    pictures.push(Vec::new());
                }
                slices = slice;
                pictures.last_mut().unwrap().extend([&[0, 0, 0, 1], n].concat());
            }
            let has = |p: &[u8], kind: u8| annexb_nals(p).iter().any(|n| n[0] & 31 == kind);
            let keys: Vec<usize> = (1..pictures.len()).filter(|i| has(&pictures[*i], 7) && !has(&pictures[*i], 5)).collect();
            assert!(keys.len() >= 2 && pictures.len() == 75, "{keys:?} of {}", pictures.len());
            for k in keys {
                let cut = &pictures[k..];
                let decoded = |name: &str, data: &[u8]| ff.run(&["-v", "fatal", "-flags", "+bitexact", "-f", "h264", "-i", &ff.file(name, data), "-f", "rawvideo", "-fps_mode", "passthrough", "-"]);
                let want = decoded("cut.h264", &cut.concat());
                let mut n = FromZero::new(&sets);
                let mut got = cut.to_vec();
                got.iter_mut().for_each(|p| n.picture(p));
                assert!(got != cut && got[0] != cut[0]);
                let number = |p: &[u8]| annexb_nals(p).iter().filter(|x| matches!(x[0] & 31, 1 | 5)).map(|x| n.stream.frame_num(x).unwrap().2).collect::<Vec<_>>();
                assert!(number(&got[0]).iter().all(|n| *n == 0), "{more}, from {k}: {:?}", number(&got[0]));
                assert!(!want.is_empty() && decoded("new.h264", &got.concat()) == want, "{more}, from {k}: other pictures");
                // The same with lengths in front of the units.
                let avcc = crate::avc::avcc(&sets).unwrap();
                let mut n = FromZero::new(&avcc);
                for (p, want) in cut.iter().zip(&got) {
                    let mut p = crate::types::annexb_to_lengths(p);
                    n.picture(&mut p);
                    assert!(p == crate::types::annexb_to_lengths(want), "{more}, from {k}: with lengths");
                }
            }
        }
    }
}
