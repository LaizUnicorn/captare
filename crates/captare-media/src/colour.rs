//! The colour signalling FFmpeg's decoders put on decoded frames (`frame->colorspace`,
//! `frame->color_range`, `frame->chroma_location`), read from the bitstream and the container
//! ourselves, since the OS decoders do not report it reliably.
//!
//! Follows libavcodec/h264_ps.c (`ff_h264_decode_seq_parameter_set`, `decode_vui_parameters`,
//! `decode_hrd_parameters`, `decode_scaling_matrices`), libavcodec/h264_slice.c
//! (`h264_init_ps`), libavcodec/hevc/ps.c (`ff_hevc_parse_sps`, `parse_ptl`,
//! `scaling_list_data`, `ff_hevc_decode_short_term_rps`, `read_window`), libavcodec/hevc/hevcdec.c
//! (`export_stream_params`), libavcodec/h2645_vui.c (`ff_h2645_decode_common_vui_params`),
//! libavcodec/vp9.c (`decode_frame_header`, `read_colorspace_details`), libavcodec/vp8.c
//! (`vp8_decode_frame_header`, `vp78_decode_frame`), libavcodec/libaomdec.c (`set_pix_fmt`),
//! libavcodec/libdav1d.c (`libdav1d_init_params`), libavcodec/av1_parser.c, libavcodec/decode.c
//! (`fill_frame_props`), libavformat/mov.c (`mov_read_colr`) and libavformat/matroskadec.c
//! (`mkv_parse_video_color`).
//!
//! Rust port of FFmpeg (LGPL-2.1-or-later), see NOTICE
//!
//! How the values reach a frame in FFmpeg: the demuxer fills the stream's codec parameters from
//! the container (Matroska Colour, MP4 colr), `avformat_find_stream_info` lets the parser and a
//! probing decoder overwrite them, the decoder context starts from them, the decoder overwrites
//! what its bitstream signals, and `fill_frame_props` copies the context onto each frame. So the
//! container's value survives only where the codec says nothing:
//! * H.264: matrix and range only without VUI video_signal_type (matrix also without
//!   colour_description); the chroma location always comes from the SPS (left when the VUI has no
//!   chroma_loc_info, unspecified without VUI).
//! * HEVC: everything from the SPS (range limited and matrix unspecified when not signalled,
//!   chroma left for 4:2:0 without chroma_loc_info, else unspecified).
//! * VP9: matrix and range from the keyframe header, chroma location from the container.
//! * VP8: range from the keyframe header, matrix BT.470BG when its colour space bit is 0 (else
//!   the container's), chroma location from the container.
//! * AV1: matrix and range from the sequence header (the AV1 parser writes them into the codec
//!   parameters while probing); chroma location from the container with libaom, from
//!   chroma_sample_position (vertical = left, colocated = top-left) with libdav1d.

use crate::avc::rbsp;
use crate::demux::any::Demuxer;
use crate::types::{Codec, Track, annexb_nals, length_nals};

/// What FFmpeg's decoder leaves on decoded frames.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Colour {
    /// `AVColorSpace`: 0 rgb, 1 bt709, 2 unspecified, 3 reserved, 4 fcc, 5 bt470bg,
    /// 6 smpte170m, 7 smpte240m, 8 ycgco, 9 bt2020nc, 10 bt2020c...
    pub matrix: u8,
    /// `Some(true)` = full ("pc", JPEG), `Some(false)` = limited ("tv", MPEG), `None` =
    /// unspecified.
    pub full_range: Option<bool>,
    /// `AVChromaLocation`: 0 unspecified, 1 left, 2 center, 3 topleft, 4 top, 5 bottomleft,
    /// 6 bottom.
    pub chroma_loc: u8,
}

impl Colour {
    pub const UNSPECIFIED: Colour = Colour { matrix: 2, full_range: None, chroma_loc: 0 };
}

impl Default for Colour {
    fn default() -> Colour {
        Colour::UNSPECIFIED
    }
}

/// The colour values a container gives the stream's codec parameters (`None` = not given).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ContainerColour {
    pub matrix: Option<u8>,
    pub full_range: Option<bool>,
    pub chroma_loc: Option<u8>,
}

/// Which AV1 decoder to follow: they differ in the chroma location they report.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Av1Decoder {
    /// libaom (`libaom-av1`): never sets the chroma location.
    #[default]
    Libaom,
    /// libdav1d: chroma location from the sequence header's chroma_sample_position.
    Libdav1d,
}

/// What FFmpeg's default decoder for `track` puts on its frames, from the codec's own
/// signalling only (as if the container had no colour description). `first_keyframe` is the
/// first keyframe packet's data, needed for VP8 / VP9 and used for in-band parameter sets.
pub fn stream_colour(track: &Track, first_keyframe: Option<&[u8]>) -> Colour {
    stream_colour_with(track, first_keyframe, &ContainerColour::default(), Av1Decoder::default())
}

/// [`stream_colour`] with the container's colour values (see [`container_colour`]), which the
/// decoder keeps where the bitstream says nothing.
pub fn stream_colour_with(track: &Track, first_keyframe: Option<&[u8]>, container: &ContainerColour, av1: Av1Decoder) -> Colour {
    let base = Colour {
        matrix: container.matrix.unwrap_or(2),
        full_range: container.full_range,
        chroma_loc: container.chroma_loc.unwrap_or(0),
    };
    match track.codec {
        Codec::H264 => h264_colour(&track.extradata, first_keyframe, base),
        Codec::Other => match old_facts(track, first_keyframe) {
            Some(o) => Colour { matrix: o.desc.map_or(base.matrix, |d| d[2]), full_range: o.full_range.or(base.full_range), chroma_loc: o.chroma_loc },
            None => base,
        },
        Codec::Hevc => hevc_colour(&track.extradata, first_keyframe, base),
        Codec::Vp9 => vp9_colour(first_keyframe, base),
        Codec::Vp8 => vp8_colour(first_keyframe, base),
        Codec::Av1 => av1_colour(&track.extradata, first_keyframe, base, av1),
        _ => base,
    }
}

/// The colour values the container of `demux` gives track `track`'s codec parameters: Matroska's
/// Colour element as the demuxer reports it, or MP4's colr (nclx / nclc) box.
pub fn container_colour(demux: &Demuxer, track: usize) -> ContainerColour {
    match demux {
        Demuxer::Mkv(r) => {
            let Some(info) = r.track_info().get(track) else { return ContainerColour::default() };
            let v = &info.video;
            ContainerColour {
                matrix: v.color_matrix.map(|m| u8::try_from(m).unwrap_or(2)),
                full_range: match v.color_range {
                    Some(1) => Some(false),
                    Some(2) => Some(true),
                    _ => None,
                },
                // av_chroma_location_pos_to_enum((horz - 1) << 7, (vert - 1) << 7)
                chroma_loc: match v.chroma_siting {
                    Some((1, 2)) => Some(1),
                    Some((2, 2)) => Some(2),
                    Some((1, 1)) => Some(3),
                    Some((2, 1)) => Some(4),
                    _ => None,
                },
            }
        }
        Demuxer::Mp4(r) => match r.mux_options(track).color {
            // mov_read_colr: codes without a name become unspecified.
            Some(c) => ContainerColour { matrix: Some(if c.matrix < 18 { c.matrix as u8 } else { 2 }), full_range: Some(c.full_range), chroma_loc: None },
            None => ContainerColour::default(),
        },
    }
}

/// FFmpeg's `av_color_space_name(m) != NULL && m != AVCOL_SPC_RESERVED` (h2645_vui.c).
fn vui_matrix(m: u32) -> u8 {
    if m == 3 || m >= 18 { 2 } else { m as u8 }
}

/// A big-endian bit reader that reads zeros past the end (as FFmpeg's padded buffers do).
/// Shared with [`crate::hevc`].
pub(crate) struct Br<'a> {
    b: &'a [u8],
    pos: u64,
}

impl<'a> Br<'a> {
    pub(crate) fn new(b: &'a [u8]) -> Br<'a> {
        Br { b, pos: 0 }
    }

    pub(crate) fn left(&self) -> i64 {
        self.b.len() as i64 * 8 - self.pos as i64
    }

    pub(crate) fn bit(&mut self) -> u32 {
        let i = (self.pos / 8) as usize;
        let v = self.b.get(i).map_or(0, |x| (x >> (7 - self.pos % 8)) & 1) as u32;
        self.pos += 1;
        v
    }

    pub(crate) fn flag(&mut self) -> bool {
        self.bit() == 1
    }

    /// Up to 32 bits.
    pub(crate) fn bits(&mut self, n: u32) -> u32 {
        (0..n).fold(0u64, |a, _| (a << 1) | self.bit() as u64) as u32
    }

    pub(crate) fn skip(&mut self, n: u64) {
        self.pos += n;
    }

    /// The next 32 bits without moving.
    pub(crate) fn show32(&self) -> u32 {
        let mut c = Br { b: self.b, pos: self.pos };
        c.bits(32)
    }

    pub(crate) fn align(&mut self) {
        self.pos = self.pos.div_ceil(8) * 8;
    }

    pub(crate) fn show_bit(&self) -> u32 {
        let i = (self.pos / 8) as usize;
        self.b.get(i).map_or(0, |x| (x >> (7 - self.pos % 8)) & 1) as u32
    }

    /// Exp-Golomb; `None` for a code longer than 32 bits (or zeros past the end).
    pub(crate) fn ue(&mut self) -> Option<u32> {
        let mut zeros = 0;
        while self.bit() == 0 {
            zeros += 1;
            if zeros >= 32 {
                return None;
            }
        }
        let v = (1u64 << zeros) - 1 + self.bits(zeros) as u64;
        u32::try_from(v).ok()
    }

    pub(crate) fn se(&mut self) -> Option<i64> {
        let v = self.ue()? as i64;
        Some(if v & 1 == 1 { (v + 1) / 2 } else { -(v / 2) })
    }
}

/// `ff_h2645_pixel_aspect`.
const PIXEL_ASPECT: [(u32, u32); 17] =
    [(0, 1), (1, 1), (12, 11), (10, 11), (16, 11), (40, 33), (24, 11), (20, 11), (32, 11), (80, 33), (18, 11), (15, 11), (64, 33), (160, 99), (4, 3), (3, 2), (2, 1)];

/// h2645_vui.c: reserved codes and codes `av_color_primaries_name` has no name for become
/// unspecified.
fn vui_primaries(p: u32) -> u8 {
    if matches!(p, 1 | 2 | 4..=12 | 22) { p as u8 } else { 2 }
}

/// h2645_vui.c: as [`vui_primaries`], with `av_color_transfer_name`.
fn vui_transfer(t: u32) -> u8 {
    if matches!(t, 1 | 2 | 4..=18) { t as u8 } else { 2 }
}

/// `ff_h2645_decode_common_vui_params`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Vui {
    /// aspect_ratio_info as `ff_h2645_pixel_aspect` / EXTENDED_SAR give it; (0, 1) unknown.
    sar: (u32, u32),
    signal: bool,
    full: bool,
    desc: bool,
    /// colour_primaries / transfer_characteristics, unnamed codes made unspecified (2).
    primaries: u8,
    transfer: u8,
    matrix: u8,
    loc_present: bool,
    loc_top: u32,
    /// AVChromaLocation as h2645_vui.c derives it (left without chroma_loc_info).
    chroma_location: u8,
}

fn common_vui(g: &mut Br) -> Vui {
    let mut v = Vui { matrix: 2, primaries: 2, transfer: 2, sar: (0, 1), ..Vui::default() };
    if g.flag() {
        let idc = g.bits(8) as usize;
        if idc == 255 {
            v.sar = (g.bits(16), g.bits(16));
        } else if let Some(&s) = PIXEL_ASPECT.get(idc) {
            v.sar = s;
        }
    }
    if g.flag() {
        g.bit(); // overscan_appropriate_flag
    }
    v.signal = g.flag();
    if v.signal {
        g.bits(3); // video_format
        v.full = g.flag();
        v.desc = g.flag();
        if v.desc {
            v.primaries = vui_primaries(g.bits(8));
            v.transfer = vui_transfer(g.bits(8));
            v.matrix = vui_matrix(g.bits(8));
        }
    }
    v.loc_present = g.flag();
    if v.loc_present {
        // get_ue_golomb_31: an over-long code gives a value out of range.
        v.loc_top = g.ue().unwrap_or(u32::MAX);
        g.ue(); // bottom field
        v.chroma_location = if v.loc_top <= 5 { v.loc_top as u8 + 1 } else { 0 };
    } else {
        v.chroma_location = 1;
    }
    v
}

/// `av_image_check_size`.
fn image_size_ok(w: u64, h: u64) -> bool {
    w > 0 && h > 0 && (w + 128) * (h + 128) < (i32::MAX / 8) as u64
}

// ---------------------------------------------------------------------------------------------
// H.264

/// How the order pictures are shown in is written (pic_order_cnt_type).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Order {
    Lsb { bits: u32 },
    Cycle { always_zero: bool, top_to_bottom: i64 },
    Decoding,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(feature = "platform"), allow(dead_code))] // for `crate::fields`
pub(crate) struct H264Sps {
    pub(crate) id: u32,
    pub(crate) frame_num_bits: u32,
    pub(crate) order: Order,
    pub(crate) frame_mbs_only: bool,
    pub(crate) mb_aff: bool,
    /// With HRD parameters: the bits of cpb_removal_delay, dpb_output_delay and time_offset.
    pub(crate) delay_bits: Option<(u32, u32, u32)>,
    pub(crate) pic_struct_present: bool,
    /// `None` without VUI.
    vui: Option<Vui>,
    /// num_units_in_tick and time_scale, where the VUI has them.
    tick: Option<(u32, u32)>,
}

/// `decode_scaling_list`; `None` on an invalid delta.
fn h264_scaling_list(g: &mut Br, size: usize) -> Option<()> {
    if !g.flag() {
        return Some(());
    }
    let (mut last, mut next) = (8i64, 8i64);
    for i in 0..size {
        if next != 0 {
            let v = g.se()?;
            if !(-128..=127).contains(&v) {
                return None;
            }
            next = (last + v) & 0xff;
        }
        if i == 0 && next == 0 {
            break;
        }
        if next != 0 {
            last = next;
        }
    }
    Some(())
}

/// `decode_hrd_parameters`: the bits of cpb_removal_delay, dpb_output_delay and time_offset.
fn h264_hrd(g: &mut Br) -> Option<(u32, u32, u32)> {
    let cpb_count = g.ue()? as u64 + 1;
    if cpb_count > 32 {
        return None;
    }
    g.bits(4);
    g.bits(4);
    for _ in 0..cpb_count {
        g.ue();
        g.ue();
        g.bit();
    }
    g.bits(5); // initial_cpb_removal_delay_length_minus1
    Some((g.bits(5) + 1, g.bits(5) + 1, g.bits(5)))
}

/// `ff_h264_decode_seq_parameter_set` as far as it decides the colour values, with its
/// rejections (`None` = the decoder drops this SPS). `nal` starts with the NAL header byte.
pub(crate) fn h264_sps(nal: &[u8]) -> Option<H264Sps> {
    let r = rbsp(nal);
    let mut g = Br::new(r.get(1..)?);
    let profile = g.bits(8);
    g.bits(8); // constraint_set flags, reserved_zero_2bits
    g.bits(8); // level_idc
    let id = g.ue()?;
    if id >= 32 {
        return None;
    }
    let mut chroma = 1;
    if matches!(profile, 100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128 | 138 | 139 | 134 | 135 | 144) {
        chroma = g.ue()?;
        if chroma > 3 || (chroma == 3 && g.flag()) {
            return None;
        }
        let luma = g.ue()? as u64 + 8;
        let cdepth = g.ue()? as u64 + 8;
        if cdepth != luma || !(8..=14).contains(&luma) {
            return None;
        }
        g.bit(); // transform_bypass
        if g.flag() {
            for i in 0..if chroma == 3 { 12 } else { 8 } {
                h264_scaling_list(&mut g, if i < 6 { 16 } else { 64 })?;
            }
        }
    }
    let frame_num = g.ue()?;
    if frame_num > 12 {
        return None; // log2_max_frame_num_minus4
    }
    let order = match g.ue()? {
        0 => {
            let lsb = g.ue()?;
            if lsb > 12 {
                return None;
            }
            Order::Lsb { bits: lsb + 4 }
        }
        1 => {
            let always_zero = g.flag();
            g.se()?;
            let top_to_bottom = g.se()?;
            let cycle = g.ue()?;
            if cycle >= 256 {
                return None;
            }
            for _ in 0..cycle {
                g.se()?;
            }
            Order::Cycle { always_zero, top_to_bottom }
        }
        2 => Order::Decoding,
        _ => return None,
    };
    if g.ue()? > 16 {
        return None; // ref_frame_count
    }
    g.bit(); // gaps_in_frame_num_allowed_flag
    let mb_w = g.ue()? as u64 + 1;
    let mut mb_h = g.ue()? as u64 + 1;
    let frame_mbs_only = g.flag();
    if mb_h >= (i32::MAX / 2) as u64 {
        return None;
    }
    let mut mb_aff = false;
    if !frame_mbs_only {
        mb_h *= 2;
        mb_aff = g.flag();
    }
    if mb_w >= (i32::MAX / 16) as u64 || mb_h >= (i32::MAX / 16) as u64 || !image_size_ok(16 * mb_w, 16 * mb_h) {
        return None;
    }
    g.bit(); // direct_8x8_inference_flag
    if g.flag() {
        let (l, rt, t, b) = (g.ue()? as u64, g.ue()? as u64, g.ue()? as u64, g.ue()? as u64);
        let vsub = if chroma == 1 { 1 } else { 0 };
        let hsub = if chroma == 1 || chroma == 2 { 1 } else { 0 };
        let step_x = 1u64 << hsub;
        let step_y = (2 - frame_mbs_only as u64) << vsub;
        let lim = (i32::MAX / 4) as u64;
        if l > lim / step_x || rt > lim / step_x || t > lim / step_y || b > lim / step_y || (l + rt) * step_x >= 16 * mb_w || (t + b) * step_y >= 16 * mb_h {
            return None;
        }
    }
    let mut s = H264Sps { id, frame_num_bits: frame_num + 4, order, frame_mbs_only, mb_aff, delay_bits: None, pic_struct_present: false, vui: None, tick: None };
    if !g.flag() {
        return Some(s);
    }
    // decode_vui_parameters
    let vui = common_vui(&mut g);
    s.vui = Some(vui);
    if g.show_bit() == 1 && g.left() < 10 {
        return Some(s); // "Truncated VUI"
    }
    if g.flag() {
        let tick = (g.bits(32), g.bits(32));
        g.skip(1); // fixed_frame_rate_flag
        s.tick = (g.left() >= 0).then_some(tick);
    }
    let nal_hrd = g.flag();
    if nal_hrd {
        s.delay_bits = Some(h264_hrd(&mut g)?);
    }
    let vcl_hrd = g.flag();
    if vcl_hrd {
        s.delay_bits = Some(h264_hrd(&mut g)?);
    }
    if nal_hrd || vcl_hrd {
        g.bit(); // low_delay_hrd_flag
    }
    s.pic_struct_present = g.flag();
    if g.left() == 0 {
        return Some(s);
    }
    if g.flag() {
        g.bit();
        for _ in 0..4 {
            g.ue();
        }
        // get_ue_golomb_31: an over-long code is out of range too.
        let reorder = g.ue().unwrap_or(u32::MAX);
        g.ue();
        if g.left() >= 0 && reorder > 16 {
            return None;
        }
    }
    Some(s)
}

/// The NAL units of avcC / hvcC parameter-set arrays or Annex B extradata, and the NAL length
/// size the packets use.
pub(crate) fn h264_extradata_nals(ex: &[u8]) -> (Vec<&[u8]>, usize) {
    if ex.first() != Some(&1) {
        return (annexb_nals(ex), 4);
    }
    // ff_h264_decode_extradata: avcC
    let mut nals = Vec::new();
    let Some(&b4) = ex.get(4) else { return (nals, 4) };
    let len_size = (b4 & 3) as usize + 1;
    let mut i = 5;
    for mask in [0x1f, 0xff] {
        let Some(&n) = ex.get(i) else { break };
        i += 1;
        for _ in 0..(n & mask) {
            let Some(l) = ex.get(i..i + 2).map(|b| u16::from_be_bytes([b[0], b[1]]) as usize) else { return (nals, len_size) };
            i += 2;
            let Some(nal) = ex.get(i..i + l) else { return (nals, len_size) };
            nals.push(nal);
            i += l;
        }
    }
    (nals, len_size)
}

/// The packet's NAL units: length-prefixed, or Annex B when it starts with a start code. (The
/// length of a unit of 256 to 511 bytes looks like one too.)
pub(crate) fn packet_nals(data: &[u8], len_size: usize) -> Vec<&[u8]> {
    let by_length = length_nals(data, len_size);
    if by_length.iter().map(|n| n.len() + len_size).sum::<usize>() == data.len() {
        return by_length;
    }
    if data.starts_with(&[0, 0, 1]) || data.starts_with(&[0, 0, 0, 1]) {
        annexb_nals(data)
    } else {
        length_nals(data, len_size)
    }
}

/// The SPS the first picture uses (else the first one a PPS refers to, else the first one).
fn h264_active_sps(extradata: &[u8], keyframe: Option<&[u8]>) -> Option<H264Sps> {
    let (ex_nals, len_size) = h264_extradata_nals(extradata);
    let pk_nals = keyframe.map(|k| packet_nals(k, len_size)).unwrap_or_default();
    let mut sps: [Option<H264Sps>; 32] = [None; 32];
    let mut pps: Vec<Option<u32>> = vec![None; 256];
    let mut first_pps: Option<u32> = None;
    let mut first_sps: Option<u32> = None;
    let mut chosen: Option<H264Sps> = None;
    for (k, nal) in ex_nals.iter().chain(pk_nals.iter()).enumerate() {
        let Some(&h) = nal.first() else { continue };
        match h & 0x1f {
            7 => {
                if let Some(s) = h264_sps(nal) {
                    first_sps.get_or_insert(s.id);
                    sps[s.id as usize] = Some(s);
                }
            }
            8 => {
                let r = rbsp(nal);
                let mut g = Br::new(r.get(1..).unwrap_or(&[]));
                if let (Some(p), Some(s)) = (g.ue(), g.ue())
                    && p < 256
                    && s < 32
                    && sps[s as usize].is_some()
                {
                    pps[p as usize] = Some(s);
                    first_pps.get_or_insert(p);
                }
            }
            1 | 5 if k >= ex_nals.len() => {
                let r = rbsp(nal);
                let mut g = Br::new(r.get(1..).unwrap_or(&[]));
                g.ue(); // first_mb_in_slice
                g.ue(); // slice_type
                if let Some(p) = g.ue()
                    && p < 256
                    && let Some(s) = pps[p as usize]
                {
                    chosen = sps[s as usize];
                }
                break;
            }
            _ => {}
        }
    }
    chosen.or_else(|| first_pps.and_then(|p| pps[p as usize]).and_then(|s| sps[s as usize])).or_else(|| first_sps.and_then(|s| sps[s as usize]))
}

/// The frame rate an H.264 stream (Annex B) says it has.
#[cfg(feature = "platform")]
pub(crate) fn h264_rate(stream: &[u8]) -> Option<(u32, u32)> {
    let (units, scale) = h264_active_sps(stream, None)?.tick?;
    // A tick is a field.
    let (n, d) = crate::demux::ebml::av_reduce(scale as i64, units as i64 * 2, i32::MAX as i64);
    (n > 0 && d > 0 && n / d < 1000).then_some((n as u32, d as u32))
}

fn h264_colour(extradata: &[u8], keyframe: Option<&[u8]>, base: Colour) -> Colour {
    let Some(s) = h264_active_sps(extradata, keyframe) else { return base };
    // h264_init_ps
    let mut c = base;
    match s.vui {
        Some(v) => {
            if v.signal {
                c.full_range = Some(v.full);
                if v.desc {
                    c.matrix = v.matrix;
                }
            }
            c.chroma_loc = v.chroma_location;
        }
        None => c.chroma_loc = 0,
    }
    c
}

// ---------------------------------------------------------------------------------------------
// HEVC

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct HevcSps {
    id: u32,
    chroma_format_idc: u32,
    vui: Option<Vui>,
    /// frame_field_info_present_flag
    field_info: bool,
    /// The bits of slice_pic_order_cnt_lsb.
    poc_bits: u32,
    /// separate_colour_plane_flag
    planes: bool,
}

/// `parse_ptl` (with `decode_profile_tier_level`'s fixed 88 bits).
fn hevc_ptl(g: &mut Br, max_sub: u32) -> Option<()> {
    if g.left() < 88 {
        return None;
    }
    g.skip(88);
    if g.left() < 8 + if max_sub > 1 { 16 } else { 0 } {
        return None;
    }
    g.skip(8); // general_level_idc
    let mut flags = [(false, false); 8];
    for f in flags.iter_mut().take(max_sub as usize - 1) {
        *f = (g.flag(), g.flag());
    }
    if max_sub > 1 {
        g.skip(2 * (8 - (max_sub as u64 - 1)));
    }
    for &(profile, level) in flags.iter().take(max_sub as usize - 1) {
        if profile {
            if g.left() < 88 {
                return None;
            }
            g.skip(88);
        }
        if level {
            if g.left() < 8 {
                return None;
            }
            g.skip(8);
        }
    }
    Some(())
}

/// `read_window`.
fn hevc_window(g: &mut Br, chroma: u32, w: u64, h: u64) -> Option<()> {
    let hm = [1u64, 2, 2, 1][chroma as usize];
    let vm = [1u64, 2, 1, 1][chroma as usize];
    let l = g.ue()? as u64 * hm;
    let r = g.ue()? as u64 * hm;
    let t = g.ue()? as u64 * vm;
    let b = g.ue()? as u64 * vm;
    if w <= l + r || h <= t + b {
        return None;
    }
    Some(())
}

/// `scaling_list_data` (values are not needed, only its syntax and rejections).
fn hevc_scaling_list(g: &mut Br) -> Option<()> {
    for size_id in 0..4u32 {
        let step = if size_id == 3 { 3 } else { 1 };
        let mut matrix_id = 0u64;
        while matrix_id < 6 {
            if !g.flag() {
                let delta = g.ue()? as u64 * step;
                if delta != 0 && matrix_id < delta {
                    return None;
                }
            } else {
                let coef_num = 64.min(1u32 << (4 + (size_id << 1)));
                if size_id > 1 {
                    let dc = g.se()?;
                    if !(-7..=247).contains(&dc) {
                        return None;
                    }
                }
                for _ in 0..coef_num {
                    g.se()?;
                }
            }
            matrix_id += step;
        }
    }
    Some(())
}

/// `ff_hevc_decode_short_term_rps` for the SPS's sets; returns num_delta_pocs. Only the
/// number of entries of the referenced set changes the syntax, so the delta values themselves
/// are not kept.
fn hevc_st_rps(g: &mut Br, idx: usize, prev: &[usize]) -> Option<usize> {
    let predict = idx != 0 && g.flag();
    if predict {
        let ref_num = prev[idx - 1];
        g.bit(); // delta_rps_sign
        if g.ue()? as u64 + 1 > 32768 {
            return None;
        }
        let mut k = 0usize;
        for _ in 0..=ref_num {
            let used = g.flag();
            let use_delta = !used && g.flag();
            if used || use_delta {
                k += 1;
            }
        }
        if k >= 32 {
            return None;
        }
        Some(k)
    } else {
        let neg = g.ue()?;
        let pos = g.ue()?;
        if neg >= 16 || pos >= 16 {
            return None;
        }
        for _ in 0..neg + pos {
            let d = g.ue()? as u64 + 1;
            if d > 32768 {
                return None;
            }
            g.bit(); // used_by_curr_pic
        }
        Some((neg + pos) as usize)
    }
}

/// `ff_hevc_parse_sps` for a base-layer SPS, as far as the colour values and the checks that
/// make the decoder drop an SPS. `nal` starts with the 2-byte NAL header.
fn hevc_sps(nal: &[u8]) -> Option<HevcSps> {
    let r = rbsp(nal);
    if r.len() < 3 || ((r[0] & 1) << 5 | r[1] >> 3) != 0 {
        return None;
    }
    let mut g = Br::new(&r[2..]);
    g.bits(4); // vps_id
    let max_sub = g.bits(3) + 1;
    if max_sub > 7 {
        return None;
    }
    g.bit(); // temporal_id_nesting
    hevc_ptl(&mut g, max_sub)?;
    let id = g.ue()?;
    if id >= 16 {
        return None;
    }
    let mut chroma = g.ue()?;
    if chroma > 3 {
        return None;
    }
    let planes = chroma == 3 && g.flag();
    if planes {
        chroma = 0;
    }
    let w = g.ue()? as u64;
    let h = g.ue()? as u64;
    if !image_size_ok(w, h) {
        return None;
    }
    if g.flag() {
        hevc_window(&mut g, chroma, w, h)?;
    }
    let bd = g.ue()? as u64 + 8;
    if bd > 16 {
        return None;
    }
    let bdc = g.ue()? as u64 + 8;
    if bdc > 16 || (chroma != 0 && bdc != bd) || !matches!(bd, 8 | 9 | 10 | 12) {
        return None;
    }
    let log2_poc = g.ue()? as u64 + 4;
    if log2_poc > 16 {
        return None;
    }
    let start = if g.flag() { 0 } else { max_sub - 1 };
    for _ in start..max_sub {
        let max_dec = g.ue()? as u64 + 1;
        let reorder = g.ue()? as u64;
        g.ue()?; // max_latency_increase
        if max_dec > 16 {
            return None;
        }
        if reorder > max_dec - 1 && reorder > 15 {
            return None;
        }
    }
    let min_cb = g.ue()? as u64 + 3;
    let diff_cb = g.ue()? as u64;
    let min_tb = g.ue()? as u64 + 2;
    let diff_tb = g.ue()? as u64;
    if !(3..=30).contains(&min_cb) || diff_cb > 30 || min_tb >= min_cb || diff_tb > 30 {
        return None;
    }
    let depth_inter = g.ue()? as u64;
    let depth_intra = g.ue()? as u64;
    if g.flag() && g.flag() {
        hevc_scaling_list(&mut g)?;
    }
    g.bit(); // amp
    g.bit(); // sao
    if g.flag() {
        let pcm = g.bits(4) as u64 + 1;
        let pcmc = g.bits(4) as u64 + 1;
        g.ue()?;
        g.ue()?;
        if pcm.max(pcmc) > bd {
            return None;
        }
        g.bit();
    }
    let nb_st = g.ue()?;
    if nb_st > 64 {
        return None;
    }
    let mut sets = Vec::with_capacity(nb_st as usize);
    for i in 0..nb_st as usize {
        let n = hevc_st_rps(&mut g, i, &sets)?;
        sets.push(n);
    }
    if g.flag() {
        let n = g.ue()?;
        if n > 32 {
            return None;
        }
        for _ in 0..n {
            g.skip(log2_poc + 1);
        }
    }
    g.bit(); // temporal_mvp
    g.bit(); // strong_intra_smoothing
    let vui = if g.flag() { Some(common_vui(&mut g)) } else { None };
    let field_info = vui.is_some() && {
        g.bits(2); // neutral_chroma_indication_flag, field_seq_flag
        g.flag()
    };
    // The checks after the VUI that do not depend on what follows it.
    let ctb = min_cb + diff_cb;
    if !(4..=6).contains(&ctb) || w & ((1 << min_cb) - 1) != 0 || h & ((1 << min_cb) - 1) != 0 {
        return None;
    }
    if depth_inter > ctb - min_tb || depth_intra > ctb - min_tb || diff_tb + min_tb > ctb.min(5) {
        return None;
    }
    Some(HevcSps { id, chroma_format_idc: chroma, vui, field_info, poc_bits: log2_poc as u32, planes })
}

/// An SPS's number and whether pictures come with what fields they are.
#[cfg(feature = "platform")]
pub(crate) fn hevc_field_info(nal: &[u8]) -> Option<(u32, bool)> {
    hevc_sps(nal).map(|s| (s.id, s.field_info))
}

/// An SPS's number, the bits a slice gives its picture's place with, and whether the colour
/// planes are coded apart.
#[cfg(feature = "worker")]
pub(crate) fn hevc_poc_bits(nal: &[u8]) -> Option<(u32, u32, bool)> {
    hevc_sps(nal).map(|s| (s.id, s.poc_bits, s.planes))
}

/// ff_hevc_decode_extradata: hvcC unless it looks like a start code.
pub(crate) fn is_hvcc(ex: &[u8]) -> bool {
    ex.len() > 3 && (ex[0] != 0 || ex[1] != 0 || ex[2] > 1)
}

pub(crate) fn hevc_extradata_nals(ex: &[u8]) -> (Vec<&[u8]>, usize) {
    if !is_hvcc(ex) {
        return (annexb_nals(ex), 4);
    }
    let mut nals = Vec::new();
    let (Some(&b21), Some(&arrays)) = (ex.get(21), ex.get(22)) else { return (nals, 4) };
    let len_size = (b21 & 3) as usize + 1;
    let mut i = 23;
    for _ in 0..arrays {
        let Some(n) = ex.get(i + 1..i + 3).map(|b| u16::from_be_bytes([b[0], b[1]])) else { break };
        i += 3;
        for _ in 0..n {
            let Some(l) = ex.get(i..i + 2).map(|b| u16::from_be_bytes([b[0], b[1]]) as usize) else { return (nals, len_size) };
            i += 2;
            let Some(nal) = ex.get(i..i + l) else { return (nals, len_size) };
            nals.push(nal);
            i += l;
        }
    }
    (nals, len_size)
}

/// The SPS the first picture uses (else the first one a PPS refers to, else the first one).
fn hevc_active_sps(extradata: &[u8], keyframe: Option<&[u8]>) -> Option<HevcSps> {
    let (ex_nals, len_size) = hevc_extradata_nals(extradata);
    let pk_nals = keyframe.map(|k| packet_nals(k, len_size)).unwrap_or_default();
    let mut sps: [Option<HevcSps>; 16] = [None; 16];
    let mut pps: Vec<Option<u32>> = vec![None; 64];
    let (mut first_sps, mut first_pps, mut chosen) = (None, None, None);
    for (k, nal) in ex_nals.iter().chain(pk_nals.iter()).enumerate() {
        if nal.len() < 2 || (nal[0] & 1) << 5 | nal[1] >> 3 != 0 {
            continue;
        }
        match (nal[0] >> 1) & 0x3f {
            33 => {
                if let Some(s) = hevc_sps(nal) {
                    first_sps.get_or_insert(s.id);
                    sps[s.id as usize] = Some(s);
                }
            }
            34 => {
                let r = rbsp(nal);
                let mut g = Br::new(r.get(2..).unwrap_or(&[]));
                if let (Some(p), Some(s)) = (g.ue(), g.ue())
                    && p < 64
                    && s < 16
                    && sps[s as usize].is_some()
                {
                    pps[p as usize] = Some(s);
                    first_pps.get_or_insert(p);
                }
            }
            t @ 0..=31 if k >= ex_nals.len() => {
                let r = rbsp(nal);
                let mut g = Br::new(r.get(2..).unwrap_or(&[]));
                g.bit(); // first_slice_segment_in_pic_flag
                if (16..=23).contains(&t) {
                    g.bit(); // no_output_of_prior_pics_flag
                }
                if let Some(p) = g.ue()
                    && p < 64
                    && let Some(s) = pps[p as usize]
                {
                    chosen = sps[s as usize];
                }
                break;
            }
            _ => {}
        }
    }
    chosen.or_else(|| first_pps.and_then(|p| pps[p as usize]).and_then(|s| sps[s as usize])).or_else(|| first_sps.and_then(|s| sps[s as usize]))
}

fn hevc_colour(extradata: &[u8], keyframe: Option<&[u8]>, base: Colour) -> Colour {
    let Some(s) = hevc_active_sps(extradata, keyframe) else { return base };
    // export_stream_params: everything from the SPS.
    let v = s.vui.unwrap_or_default();
    Colour {
        matrix: if v.desc { v.matrix } else { 2 },
        full_range: Some(v.signal && v.full),
        chroma_loc: if s.chroma_format_idc != 1 {
            0
        } else if v.loc_present {
            if v.loc_top <= 5 { v.loc_top as u8 + 1 } else { 0 }
        } else {
            1
        },
    }
}

// ---------------------------------------------------------------------------------------------
// VP9

/// The frames of a VP9 packet (a superframe's frames, else the packet).
fn vp9_frames(data: &[u8]) -> Vec<&[u8]> {
    if let Some(&last) = data.last()
        && last & 0xe0 == 0xc0
    {
        let n = (last & 7) as usize + 1;
        let mag = ((last >> 3) & 3) as usize + 1;
        let idx = 2 + mag * n;
        if data.len() >= idx && data[data.len() - idx] == last {
            let mut out = Vec::with_capacity(n);
            let mut pos = 0usize;
            let mut p = data.len() - idx + 1;
            for _ in 0..n {
                let mut sz = 0usize;
                for b in 0..mag {
                    sz |= (data[p + b] as usize) << (8 * b);
                }
                p += mag;
                let end = pos.saturating_add(sz);
                if end > data.len() - idx {
                    break;
                }
                out.push(&data[pos..end]);
                pos = end;
            }
            return out;
        }
    }
    vec![data]
}

/// `decode_frame_header` up to `read_colorspace_details`: (colorspace, full range) of a
/// keyframe or intra-only frame; `None` for other frames or invalid headers.
fn vp9_header(f: &[u8]) -> Option<(u8, bool)> {
    const SPACES: [u8; 8] = [2, 5, 1, 6, 7, 9, 3, 0];
    if f.is_empty() {
        return None;
    }
    let mut g = Br::new(f);
    if g.bits(2) != 2 {
        return None;
    }
    let mut profile = g.bit() | g.bit() << 1;
    if profile == 3 {
        profile += g.bit();
    }
    if profile > 3 || g.flag() {
        return None; // show_existing_frame: nothing parsed
    }
    let keyframe = !g.flag();
    let invisible = !g.flag();
    let errorres = g.flag();
    let details = |g: &mut Br| -> Option<(u8, bool)> {
        if profile > 1 {
            g.bit();
        }
        let cs = SPACES[g.bits(3) as usize];
        if cs == 0 {
            if profile & 1 == 0 || g.flag() {
                return None;
            }
            return Some((0, true));
        }
        let full = g.flag();
        if profile & 1 == 1 {
            let (ss_h, ss_v) = (g.flag(), g.flag());
            if (ss_h && ss_v) || g.flag() {
                return None;
            }
        }
        Some((cs, full))
    };
    if keyframe {
        if g.bits(24) != 0x498342 {
            return None;
        }
        return details(&mut g);
    }
    let intraonly = invisible && g.flag();
    if !errorres {
        g.bits(2);
    }
    if !intraonly {
        return None;
    }
    if g.bits(24) != 0x498342 {
        return None;
    }
    if profile >= 1 { details(&mut g) } else { Some((5, false)) }
}

fn vp9_colour(keyframe: Option<&[u8]>, base: Colour) -> Colour {
    let Some(k) = keyframe else { return base };
    for f in vp9_frames(k) {
        if let Some((cs, full)) = vp9_header(f) {
            return Colour { matrix: cs, full_range: Some(full), ..base };
        }
    }
    base
}

// ---------------------------------------------------------------------------------------------
// VP8

/// The VP8 boolean decoder (RFC 6386 section 7.3; `vpx_rac` in FFmpeg).
struct BoolDec<'a> {
    d: &'a [u8],
    pos: usize,
    value: u32,
    range: u32,
    bit_count: u32,
}

impl<'a> BoolDec<'a> {
    fn new(d: &'a [u8]) -> BoolDec<'a> {
        let b = |i: usize| d.get(i).copied().unwrap_or(0) as u32;
        BoolDec { d, pos: 2, value: (b(0) << 8) | b(1), range: 255, bit_count: 0 }
    }

    fn get(&mut self, prob: u32) -> bool {
        let split = 1 + (((self.range - 1) * prob) >> 8);
        let big = split << 8;
        let bit = if self.value >= big {
            self.range -= split;
            self.value -= big;
            true
        } else {
            self.range = split;
            false
        };
        while self.range < 128 {
            self.value <<= 1;
            self.range <<= 1;
            self.bit_count += 1;
            if self.bit_count == 8 {
                self.bit_count = 0;
                self.value |= self.d.get(self.pos).copied().unwrap_or(0) as u32;
                self.pos += 1;
            }
        }
        bit
    }
}

fn vp8_colour(keyframe: Option<&[u8]>, base: Colour) -> Colour {
    // vp8_decode_frame_header
    let Some(k) = keyframe else { return base };
    if k.len() < 10 || k[0] & 1 != 0 || k[3..6] != [0x9d, 0x01, 0x2a] {
        return base;
    }
    let header_size = ((k[0] as usize) | (k[1] as usize) << 8 | (k[2] as usize) << 16) >> 5;
    let part = &k[10..];
    if header_size > part.len() {
        return base;
    }
    let mut c = BoolDec::new(&part[..header_size]);
    let colorspace = c.get(128);
    let fullrange = c.get(128);
    // vp78_decode_frame
    Colour { matrix: if colorspace { base.matrix } else { 5 }, full_range: Some(fullrange), ..base }
}

// ---------------------------------------------------------------------------------------------
// AV1

/// The colour config of an AV1 sequence header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Av1Seq {
    desc: bool,
    /// color_primaries / transfer_characteristics (2 without a colour description).
    primaries: u8,
    transfer: u8,
    matrix: u8,
    full: bool,
    /// chroma_sample_position: 0 unknown, 1 vertical, 2 colocated.
    csp: u8,
}

/// `(obu_type, payload)` of each OBU in `d`.
fn av1_obus(d: &[u8]) -> Vec<(u8, &[u8])> {
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < d.len() {
        let h = d[i];
        i += 1;
        if h & 0x80 != 0 {
            break;
        }
        if h & 4 != 0 {
            i += 1;
        }
        let size = if h & 2 != 0 {
            let mut v = 0u64;
            let mut ok = false;
            for n in 0..8 {
                let Some(&b) = d.get(i) else { break };
                i += 1;
                v |= ((b & 0x7f) as u64) << (7 * n);
                if b & 0x80 == 0 {
                    ok = true;
                    break;
                }
            }
            if !ok {
                break;
            }
            v
        } else {
            d.len().saturating_sub(i) as u64
        };
        if i > d.len() || size > (d.len() - i) as u64 {
            break;
        }
        let size = size as usize;
        out.push(((h >> 3) & 15, &d[i..i + size]));
        i += size;
    }
    out
}

/// `sequence_header_obu()` (AV1 spec 5.5) up to `color_config()`.
fn av1_seq(p: &[u8]) -> Option<Av1Seq> {
    let mut g = Br::new(p);
    let profile = g.bits(3);
    let still = g.flag();
    let reduced = g.flag();
    if profile > 2 || (reduced && !still) {
        return None;
    }
    if reduced {
        g.bits(5);
    } else {
        let mut decoder_model = false;
        let mut buffer_delay_len = 0;
        if g.flag() {
            g.skip(64); // num_units_in_display_tick, time_scale
            if g.flag() {
                // num_ticks_per_picture_minus_1: uvlc()
                let mut zeros = 0;
                while g.bit() == 0 {
                    zeros += 1;
                    if zeros >= 32 {
                        break;
                    }
                }
                if zeros < 32 {
                    g.skip(zeros);
                }
            }
            decoder_model = g.flag();
            if decoder_model {
                buffer_delay_len = g.bits(5) as u64 + 1;
                g.skip(32 + 5 + 5);
            }
        }
        let initial_display_delay = g.flag();
        let ops = g.bits(5) + 1;
        for _ in 0..ops {
            g.skip(12); // operating_point_idc
            if g.bits(5) > 7 {
                g.bit(); // seq_tier
            }
            if decoder_model && g.flag() {
                g.skip(2 * buffer_delay_len + 1);
            }
            if initial_display_delay && g.flag() {
                g.skip(4);
            }
        }
    }
    let wb = g.bits(4) as u64 + 1;
    let hb = g.bits(4) as u64 + 1;
    g.skip(wb + hb);
    if !reduced && g.flag() {
        g.skip(4 + 3); // delta_frame_id_length_minus_2, additional_frame_id_length_minus_1
    }
    g.skip(3); // use_128x128_superblock, enable_filter_intra, enable_intra_edge_filter
    if !reduced {
        g.skip(4); // interintra, masked, warped, dual filter
        let order_hint = g.flag();
        if order_hint {
            g.skip(2); // jnt_comp, ref_frame_mvs
        }
        let force_sct = if g.flag() { 2 } else { g.bit() };
        if force_sct > 0 && !g.flag() {
            g.bit(); // seq_force_integer_mv
        }
        if order_hint {
            g.skip(3);
        }
    }
    g.skip(3); // superres, cdef, restoration
    // color_config()
    let high_bitdepth = g.flag();
    let twelve = profile == 2 && high_bitdepth && g.flag();
    let mono = profile != 1 && g.flag();
    let desc = g.flag();
    let (cp, tc, mc) = if desc { (g.bits(8), g.bits(8), g.bits(8)) } else { (2, 2, 2) };
    if g.left() < 0 {
        return None;
    }
    let mut s = Av1Seq { desc, primaries: cp as u8, transfer: tc as u8, matrix: mc as u8, full: false, csp: 0 };
    if mono {
        s.full = g.flag();
    } else if cp == 1 && tc == 13 && mc == 0 {
        s.full = true;
    } else {
        s.full = g.flag();
        let (ss_x, ss_y) = match profile {
            0 => (true, true),
            1 => (false, false),
            _ if twelve => {
                let x = g.flag();
                (x, x && g.flag())
            }
            _ => (true, false),
        };
        if ss_x && ss_y {
            s.csp = g.bits(2) as u8;
        }
    }
    if g.left() < 1 {
        return None; // separate_uv_delta_q missing: a truncated header
    }
    Some(s)
}

/// The first sequence header: the keyframe's, else the av1C / extradata's.
fn av1_find_seq(extradata: &[u8], keyframe: Option<&[u8]>) -> Option<Av1Seq> {
    let find = |d: &[u8]| av1_obus(d).into_iter().filter(|o| o.0 == 1).find_map(|o| av1_seq(o.1));
    // libdav1d_parse_extradata: av1C (marker bit set) holds configOBUs after 4 bytes.
    let from_extra = || -> Option<Av1Seq> {
        let first = *extradata.first()?;
        if first & 0x80 != 0 {
            if first & 0x7f != 1 || extradata.len() < 4 {
                return None;
            }
            find(&extradata[4..])
        } else {
            find(extradata)
        }
    };
    keyframe.and_then(find).or_else(from_extra)
}

fn av1_colour(extradata: &[u8], keyframe: Option<&[u8]>, base: Colour, dec: Av1Decoder) -> Colour {
    let Some(s) = av1_find_seq(extradata, keyframe) else { return base };
    // av1_parser.c writes the sequence header's matrix and range into the codec parameters;
    // libaom then keeps them (it only overwrites with a specified matrix), libdav1d too.
    let mut c = Colour { matrix: s.matrix, full_range: Some(s.full), ..base };
    if dec == Av1Decoder::Libdav1d {
        match s.csp {
            1 => c.chroma_loc = 1,
            2 => c.chroma_loc = 3,
            _ => {}
        }
    }
    c
}

// ---------------------------------------------------------------------------------------------
// Primaries, transfer and sample aspect ratio (what an encoder is opened with besides the above)

/// `color_primaries` / `color_trc` (ISO/IEC 23091-2 code points, 2 unspecified) as FFmpeg's
/// decoder leaves them on the codec context, which ffmpeg_enc.c copies to the encoder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ColourTags {
    pub primaries: u8,
    pub transfer: u8,
}

impl ColourTags {
    pub const UNSPECIFIED: ColourTags = ColourTags { primaries: 2, transfer: 2 };
}

impl Default for ColourTags {
    fn default() -> ColourTags {
        ColourTags::UNSPECIFIED
    }
}

/// The primaries and transfer the container of `demux` gives track `track`: Matroska's Colour
/// element (`mkv_parse_video_color`) or MP4's colr box (`mov_read_colr`, unnamed codes
/// unspecified).
pub fn container_tags(demux: &Demuxer, track: usize) -> ColourTags {
    match demux {
        Demuxer::Mkv(r) => {
            let Some(info) = r.track_info().get(track) else { return ColourTags::UNSPECIFIED };
            let v = &info.video;
            let code = |c: Option<u64>| c.and_then(|c| u8::try_from(c).ok()).unwrap_or(2);
            ColourTags { primaries: code(v.color_primaries), transfer: code(v.color_transfer) }
        }
        Demuxer::Mp4(r) => match r.mux_options(track).color {
            Some(c) => ColourTags {
                primaries: if matches!(c.primaries, 0..=12 | 22) { c.primaries as u8 } else { 2 },
                transfer: if c.transfer <= 18 { c.transfer as u8 } else { 2 },
            },
            None => ColourTags::UNSPECIFIED,
        },
    }
}

/// What the decoder of `track` leaves as primaries / transfer, starting from the container's:
/// H.264 overwrites them when the VUI has a colour description (`h264_init_ps`), HEVC always
/// sets them from the SPS (`export_stream_params`), AV1 from the sequence header (av1_parser.c;
/// libaom keeps them); VP8 / VP9 keep the container's.
pub fn stream_tags(track: &Track, first_keyframe: Option<&[u8]>, container: ColourTags) -> ColourTags {
    match track.codec {
        Codec::H264 => match h264_active_sps(&track.extradata, first_keyframe).and_then(|s| s.vui) {
            Some(v) if v.signal && v.desc => ColourTags { primaries: v.primaries, transfer: v.transfer },
            _ => container,
        },
        Codec::Hevc => match hevc_active_sps(&track.extradata, first_keyframe) {
            Some(s) => match s.vui {
                Some(v) if v.desc => ColourTags { primaries: v.primaries, transfer: v.transfer },
                _ => ColourTags::UNSPECIFIED,
            },
            None => container,
        },
        Codec::Av1 => match av1_find_seq(&track.extradata, first_keyframe) {
            Some(s) => ColourTags { primaries: s.primaries, transfer: s.transfer },
            None => container,
        },
        Codec::Other => match old_facts(track, first_keyframe).and_then(|o| o.desc) {
            Some([primaries, transfer, _]) => ColourTags { primaries, transfer },
            None => container,
        },
        _ => container,
    }
}

/// The sample aspect ratio the H.264 / HEVC SPS's VUI signals (`ff_set_sar` input), or the
/// headers of MPEG-1, 2 and 4; `None` when they give none (or for other codecs).
pub fn stream_sar(track: &Track, first_keyframe: Option<&[u8]>) -> Option<(u32, u32)> {
    let v = match track.codec {
        Codec::H264 => h264_active_sps(&track.extradata, first_keyframe)?.vui?,
        Codec::Hevc => hevc_active_sps(&track.extradata, first_keyframe)?.vui?,
        Codec::Other => return old_facts(track, first_keyframe)?.sar,
        _ => return None,
    };
    (v.sar.0 != 0 && v.sar.1 != 0).then_some(v.sar)
}

/// What the headers of MPEG-1, MPEG-2 and MPEG-4 part 2 video say of the pictures.
#[derive(Default)]
struct OldFacts {
    sar: Option<(u32, u32)>,
    /// Primaries, transfer, matrix.
    desc: Option<[u8; 3]>,
    full_range: Option<bool>,
    /// Where the decoder says the chroma samples are: left, for MPEG-1 the centre, for MPEG-2
    /// with more than 4:2:0 the top left.
    chroma_loc: u8,
}

fn old_facts(track: &Track, first_keyframe: Option<&[u8]>) -> Option<OldFacts> {
    // (The tag is FFmpeg's name already for the containers only the system reads.)
    let name = match crate::remux::codec_name(track) {
        "unknown" => track.codec_tag.as_str(),
        name => name,
    };
    if !matches!(name, "mpeg1video" | "mpeg2video" | "mpeg4") {
        return None;
    }
    let mut o = OldFacts { chroma_loc: if name == "mpeg1video" { 2 } else { 1 }, ..OldFacts::default() };
    // What stands after each start code.
    let parts = [&track.extradata[..], first_keyframe.unwrap_or_default()].into_iter().flat_map(|b| b.windows(4).enumerate().filter(|(_, w)| w[..3] == [0, 0, 1]).map(move |(i, w)| (w[3], &b[i + 4..])));
    if name == "mpeg4" {
        for (code, b) in parts {
            let mut g = Br::new(b);
            match code {
                // mpeg4_decode_visual_object
                0xB5 => {
                    if g.flag() {
                        g.skip(7);
                    }
                    if matches!(g.bits(4), 1 | 2) && g.flag() {
                        g.skip(3);
                        o.full_range = Some(g.flag());
                        if g.flag() {
                            o.desc = Some([g.bits(8) as u8, g.bits(8) as u8, g.bits(8) as u8]);
                        }
                    }
                }
                // decode_vol_header
                0x20..=0x2F => {
                    g.skip(9);
                    if g.flag() {
                        g.skip(7);
                    }
                    o.sar = match g.bits(4) {
                        1 => Some((1, 1)),
                        2 => Some((12, 11)),
                        3 => Some((10, 11)),
                        4 => Some((16, 11)),
                        5 => Some((40, 33)),
                        15 => Some((g.bits(8), g.bits(8))).filter(|s| s.0 != 0 && s.1 != 0),
                        _ => None,
                    };
                }
                0xB6 => break,
                _ => {}
            }
        }
        return Some(o);
    }
    let (mut w, mut h, mut code, mut shown) = (0i64, 0i64, 0usize, (0i64, 0i64));
    for (start, b) in parts {
        let mut g = Br::new(b);
        match start {
            // mpeg1_decode_sequence
            0xB3 => (w, h, code) = (g.bits(12) as i64, g.bits(12) as i64, g.bits(4) as usize),
            0xB5 => match g.bits(4) {
                1 => {
                    g.skip(9);
                    // 4:2:2 and 4:4:4: top left.
                    if g.bits(2) > 1 {
                        o.chroma_loc = 3;
                    }
                    w |= (g.bits(2) as i64) << 12;
                    h |= (g.bits(2) as i64) << 12;
                }
                // mpeg_decode_sequence_display_extension
                2 => {
                    g.skip(3);
                    if g.flag() {
                        o.desc = Some([g.bits(8) as u8, g.bits(8) as u8, g.bits(8) as u8]);
                    }
                    shown.0 = g.bits(14) as i64;
                    g.skip(1);
                    shown.1 = g.bits(14) as i64;
                }
                _ => {}
            },
            // The first slice.
            1..=0xAF => break,
            _ => {}
        }
    }
    // mpeg_decode_postinit
    let reduce = |n: i64, d: i64, most: i64| Some(crate::demux::ebml::av_reduce(n, d, most)).filter(|r| r.0 > 0 && r.1 > 0).map(|r| (r.0 as u32, r.1 as u32));
    o.sar = if name == "mpeg1video" {
        let high = [0.0f32, 1.0, 0.6735, 0.7031, 0.7615, 0.8055, 0.8437, 0.8935, 0.9157, 0.9815, 1.0255, 1.0695, 1.0950, 1.1575, 1.2015, 0.0][code];
        // av_d2q
        reduce((high as f64 * (1i64 << 61) as f64 + 0.5) as i64, 1 << 61, 255).map(|(n, d)| (d, n))
    } else {
        match code {
            1 => Some((1, 1)),
            2..=4 if w > 0 && h > 0 => {
                let (x, y) = [(4, 3), (16, 9), (221, 100)][code - 2];
                // The shown part's shape counts when that makes the whole picture 4:3 or 16:9.
                let (dx, dy) = (x * shown.1 * w, y * shown.0 * h);
                let whole = shown.0 == 0 || shown.1 == 0 || (dx * 3 != dy * 4 && dx * 9 != dy * 16);
                let (w, h) = if whole { (w, h) } else { shown };
                reduce(x * h, y * w, i32::MAX as i64)
            }
            _ => None,
        }
    };
    Some(o)
}

#[cfg(test)]
#[path = "colour_tests.rs"]
mod tests;
