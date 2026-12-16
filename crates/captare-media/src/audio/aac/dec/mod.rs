//! AAC decoder: FFmpeg's native floating-point `aac` decoder for AAC Main, AAC-LC and AAC-LTP
//! with 1024- and 960-sample frames, with SBR (HE-AAC) and parametric stereo (HE-AAC v2),
//! bit-exact with its plain-C path (`-cpuflags 0`). Covers channel configurations 1-7, 11,
//! 12, 14 and program config elements with FFmpeg's channel order, ADTS headers inside
//! packets, coupling channels, pulse data, TNS, PNS, intensity and M/S stereo, prediction,
//! LTP, the fill / data stream / DRC elements FFmpeg parses, and SBR / PS signalled in the
//! AudioSpecificConfig or found in the stream (implicit signalling, `sbr.rs`, `ps.rs`); SSR,
//! the ER object types, LD, ELD, USAC and LATM return an error.
//!
//! The output format follows FFmpeg's `avctx`. [`AacDecoder::sample_rate`] and
//! [`AacDecoder::channels`] start as the container gives them ([`asc::demuxed`] for an MP4
//! track: the SBR rate when the config signals SBR; the configured channels, two for a mono
//! config that signals PS) and are final once a packet has returned audio: implicit SBR and
//! PS only show in the first frame, which doubles the rate (SBR at twice the core rate) and
//! turns one channel into two (HE-AAC mono is decoded as stereo, as FFmpeg does). Every frame
//! is returned at the format the getters give right after it. [`AacDecoder::probe`] decodes
//! one packet to tell the format before playback.
//!
//! Follows FFmpeg n9.1 libavcodec/aac/aacdec.c (count_channels, che_configure,
//! frame_configure_elements, assign_pair, count_paired_channels, assign_channels,
//! sniff_channel_order, push_output_configuration, pop_output_configuration,
//! ff_aac_output_configure, flush, ff_aac_set_default_channel_config, ff_aac_get_che,
//! decode_channel_map, decode_pce, decode_ga_specific_config,
//! decode_audio_specific_config_gb, ff_aac_decode_init, skip_data_stream_element,
//! decode_drc_channel_exclusions, decode_dynamic_range, decode_fill,
//! decode_extension_payload, apply_channel_coupling, spectral_to_sample,
//! parse_adts_frame_header, decode_frame_ga, aac_decode_frame_int, aac_decode_frame),
//! libavcodec/adts_header.c (ff_adts_header_parse), libavcodec/aac.h
//! (ff_aac_sample_rate_idx) and libavcodec/decode.c (the remainder of a packet fed again,
//! decoder-requested skip_samples in discard_samples).
//! Rust port of FFmpeg (LGPL-2.1-or-later), see NOTICE.

// Loops and comparisons mirror FFmpeg's C so the port can be checked line by line.
#![allow(clippy::too_many_arguments)]

pub(in crate::audio) mod bits;
pub(in crate::audio) mod dsp;
mod ics;
mod ps;
mod sbr;
mod sbr_tables;
mod tables;
pub mod tx;

#[cfg(test)]
mod tests;

use anyhow::{Result, anyhow, bail};

use crate::audio::asc;
use bits::Bits;
use ics::AFTER_IMDCT;
use tables::{AAC_CHANNEL_BACK, AAC_CHANNEL_CC, AAC_CHANNEL_FRONT, AAC_CHANNEL_LFE, AAC_CHANNEL_OFF, AAC_CHANNEL_SIDE};
use tables::{CH_FRONT_CENTER, CH_LAYOUT_22POINT2, CH_LAYOUT_STEREO, CHAN_NONE, CHAN_UNUSED, CHANNEL_LAYOUT_MAP, CHANNEL_MAP, TAGS_PER_CONFIG};
use tables::{TYPE_CCE, TYPE_CPE, TYPE_DSE, TYPE_END, TYPE_FIL, TYPE_LFE, TYPE_PCE, TYPE_SCE};
use tx::Mdct;

pub(super) const AOT_AAC_MAIN: u32 = 1;
pub(super) const AOT_AAC_LC: u32 = 2;
const AOT_AAC_SSR: u32 = 3;
pub(super) const AOT_AAC_LTP: u32 = 4;

pub(super) const MAX_LTP_LONG_SFB: usize = 40;
pub(super) const MAX_PREDICTORS: usize = 672;
pub(super) const TNS_MAX_ORDER: usize = 20;
const MAX_CHANNELS: usize = 64;
const MAX_ELEM_ID: usize = 64;

/// `enum OCStatus`.
const OC_NONE: u8 = 0;
const OC_TRIAL_PCE: u8 = 1;
const OC_TRIAL_FRAME: u8 = 2;
const OC_GLOBAL_HDR: u8 = 3;
const OC_LOCKED: u8 = 4;

/// `enum CouplingPoint`.
const BEFORE_TNS: i32 = ics::BEFORE_TNS;
const BETWEEN_TNS_AND_IMDCT: i32 = 1;

/// `enum ExtensionPayloadID`.
const EXT_FILL: u32 = 0;
const EXT_DYNAMIC_RANGE: u32 = 0xb;
const EXT_SBR_DATA: u32 = 0xd;
const EXT_SBR_DATA_CRC: u32 = 0xe;

/// `ff_mpeg4audio_sample_rates`.
const SAMPLE_RATES: [u32; 16] = [96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000, 7350, 0, 0, 0];
/// `ff_mpeg4audio_channels`.
const MPEG4AUDIO_CHANNELS: [u32; 15] = [0, 1, 2, 3, 4, 5, 6, 8, 0, 0, 0, 7, 8, 24, 8];

/// The swb_offset of a channel never configured: only read with max_sfb 0.
static NO_SWB: [u16; 1] = [0];

/// `PredictorState`.
#[derive(Clone, Copy, Default)]
pub(super) struct PredictorState {
    pub r0: f32,
    pub r1: f32,
    pub cor0: f32,
    pub cor1: f32,
    pub var0: f32,
    pub var1: f32,
}

/// `LongTermPrediction`.
#[derive(Clone)]
pub(super) struct Ltp {
    pub present: bool,
    pub lag: i32,
    pub coef: f32,
    pub used: [u8; MAX_LTP_LONG_SFB],
}

impl Default for Ltp {
    fn default() -> Ltp {
        Ltp { present: false, lag: 0, coef: 0.0, used: [0; MAX_LTP_LONG_SFB] }
    }
}

/// `IndividualChannelStream`.
#[derive(Clone)]
pub(super) struct Ics {
    pub max_sfb: u8,
    pub window_sequence: [u8; 2],
    pub use_kb_window: [u8; 2],
    pub num_window_groups: usize,
    pub prev_num_window_groups: usize,
    pub group_len: [u8; 8],
    pub ltp: Ltp,
    pub swb_offset: &'static [u16],
    pub num_swb: usize,
    pub num_windows: usize,
    pub tns_max_bands: usize,
    pub predictor_present: bool,
    pub predictor_initialized: bool,
    pub predictor_reset_group: i32,
    pub prediction_used: [u8; 41],
}

impl Default for Ics {
    fn default() -> Ics {
        Ics {
            max_sfb: 0,
            window_sequence: [0; 2],
            use_kb_window: [0; 2],
            num_window_groups: 0,
            prev_num_window_groups: 0,
            group_len: [0; 8],
            ltp: Ltp::default(),
            swb_offset: &NO_SWB,
            num_swb: 0,
            num_windows: 0,
            tns_max_bands: 0,
            predictor_present: false,
            predictor_initialized: false,
            predictor_reset_group: 0,
            prediction_used: [0; 41],
        }
    }
}

/// `TemporalNoiseShaping`.
#[derive(Default)]
pub(super) struct Tns {
    pub present: bool,
    pub n_filt: [usize; 8],
    pub length: [[i32; 4]; 8],
    pub direction: [[bool; 4]; 8],
    pub order: [[usize; 4]; 8],
    pub coef: [[[f32; TNS_MAX_ORDER]; 4]; 8],
}

/// `SingleChannelElement`. `ret_buf` is the channel's output; `out_ch` the frame channel it
/// is copied to (`output` pointing into the frame), set per frame.
pub(super) struct Sce {
    pub ics: Ics,
    pub tns: Tns,
    pub band_type: [u8; 128],
    pub sfo: [i32; 128],
    pub sf: [f32; 128],
    pub coeffs: Vec<f32>,
    pub saved: Vec<f32>,
    pub ret_buf: Vec<f32>,
    pub ltp_state: Vec<f32>,
    pub predictor_state: Vec<PredictorState>,
    out_ch: Option<usize>,
}

impl Sce {
    fn new() -> Sce {
        Sce {
            ics: Ics::default(),
            tns: Tns::default(),
            band_type: [0; 128],
            sfo: [0; 128],
            sf: [0.0; 128],
            coeffs: vec![0.0; 1024],
            saved: vec![0.0; 1536],
            ret_buf: vec![0.0; 2048],
            ltp_state: vec![0.0; 3072],
            predictor_state: vec![PredictorState::default(); MAX_PREDICTORS],
            out_ch: None,
        }
    }
}

/// `ChannelCoupling`.
pub(super) struct Coupling {
    pub coupling_point: i32,
    pub num_coupled: usize,
    pub type_: [u8; 8],
    pub id_select: [usize; 8],
    pub ch_select: [i32; 8],
    pub gain: [[f32; 120]; 16],
}

/// `ChannelElement`.
pub(super) struct ChannelElement {
    present: bool,
    pub ch: [Sce; 2],
    pub ms_mask: [u8; 128],
    pub max_sfb_ste: u8,
    pub coup: Coupling,
    /// Made on first use (the element's first SBR payload or `sbr_apply`).
    sbr: Option<Box<sbr::SbrContext>>,
}

impl ChannelElement {
    fn new() -> Box<ChannelElement> {
        Box::new(ChannelElement {
            present: false,
            ch: [Sce::new(), Sce::new()],
            ms_mask: [0; 128],
            max_sfb_ste: 0,
            coup: Coupling { coupling_point: 0, num_coupled: 0, type_: [0; 8], id_select: [0; 8], ch_select: [0; 8], gain: [[0.0; 120]; 16] },
            sbr: None,
        })
    }
}

/// `MPEG4AudioConfig`, the fields the decoder uses.
#[derive(Clone, Copy, Default)]
pub(super) struct M4ac {
    pub object_type: u32,
    pub sampling_index: u32,
    pub sample_rate: u32,
    pub chan_config: u32,
    pub sbr: i32,
    pub ps: i32,
    pub ext_sample_rate: u32,
    pub frame_length_short: bool,
}

type LayoutMap = [[u8; 3]; MAX_ELEM_ID * 4];

/// `OutputConfiguration`; `layout` 0 is an unspecified order of `nb_channels`.
#[derive(Clone)]
pub(super) struct OutputConfig {
    pub m4ac: M4ac,
    layout_map: LayoutMap,
    layout_map_tags: usize,
    status: u8,
    layout: u64,
    nb_channels: usize,
}

impl Default for OutputConfig {
    fn default() -> OutputConfig {
        OutputConfig { m4ac: M4ac::default(), layout_map: [[0; 3]; MAX_ELEM_ID * 4], layout_map_tags: 0, status: OC_NONE, layout: 0, nb_channels: 0 }
    }
}

/// `struct elem_to_channel`.
#[derive(Clone, Copy, Default)]
struct ElemToChannel {
    av_position: u64,
    syn_ele: u8,
    elem_id: u8,
    aac_position: u8,
}

/// `1ULL << chan` for the channel map's positions.
fn ch_bit(chan: i16) -> u64 {
    if (0..64).contains(&chan) { 1u64 << chan } else { 0 }
}

/// `ff_aac_sample_rate_idx`.
fn sample_rate_idx(rate: u32) -> u32 {
    match rate {
        92017.. => 0,
        75132.. => 1,
        55426.. => 2,
        46009.. => 3,
        37566.. => 4,
        27713.. => 5,
        23004.. => 6,
        18783.. => 7,
        13856.. => 8,
        11502.. => 9,
        9391.. => 10,
        _ => 11,
    }
}

/// `count_channels`.
fn count_channels(layout: &[[u8; 3]]) -> usize {
    layout.iter().map(|e| (1 + (e[0] == TYPE_CPE) as usize) * (e[2] != AAC_CHANNEL_OFF && e[2] != AAC_CHANNEL_CC) as usize).sum()
}

/// `assign_pair`.
fn assign_pair(e2c: &mut [ElemToChannel], layout_map: &[[u8; 3]], offset: usize, left: u64, right: u64, pos: u8, layout: &mut u64) -> usize {
    if layout_map[offset][0] == TYPE_CPE {
        e2c[offset] = ElemToChannel { av_position: left | right, syn_ele: TYPE_CPE, elem_id: layout_map[offset][1], aac_position: pos };
        if e2c[offset].av_position != u64::MAX {
            *layout |= e2c[offset].av_position;
        }
        1
    } else {
        e2c[offset] = ElemToChannel { av_position: left, syn_ele: TYPE_SCE, elem_id: layout_map[offset][1], aac_position: pos };
        e2c[offset + 1] = ElemToChannel { av_position: right, syn_ele: TYPE_SCE, elem_id: layout_map[offset + 1][1], aac_position: pos };
        if left != u64::MAX {
            *layout |= left;
        }
        if right != u64::MAX {
            *layout |= right;
        }
        2
    }
}

/// `count_paired_channels`.
fn count_paired_channels(layout_map: &[[u8; 3]], tags: usize, pos: u8, current: usize) -> i32 {
    let mut num_pos_channels = 0;
    let mut first_cpe = false;
    let mut sce_parity = false;
    for e in &layout_map[current..tags] {
        if e[2] != pos {
            break;
        }
        if e[0] == TYPE_CPE {
            if sce_parity {
                if pos == AAC_CHANNEL_FRONT && !first_cpe {
                    sce_parity = false;
                } else {
                    return -1;
                }
            }
            num_pos_channels += 2;
            first_cpe = true;
        } else {
            num_pos_channels += 1;
            sce_parity ^= pos != AAC_CHANNEL_LFE;
        }
    }
    if sce_parity && pos == AAC_CHANNEL_FRONT && first_cpe {
        return -1;
    }
    num_pos_channels
}

/// `assign_channels`; Err for its -1.
fn assign_channels(e2c: &mut [ElemToChannel], layout_map: &[[u8; 3]], layout: &mut u64, tags: usize, layer: usize, pos: u8, current: &mut usize) -> Result<(), ()> {
    let mut i = *current;
    let mut nb_channels = count_paired_channels(layout_map, tags, pos, i);
    if !(0..=5).contains(&nb_channels) {
        return Ok(());
    }
    let map = &CHANNEL_MAP[layer][pos as usize - 1];
    if pos == AAC_CHANNEL_LFE {
        let mut j = 0;
        while nb_channels != 0 {
            if map[j] == CHAN_NONE {
                return Err(());
            }
            e2c[i] = ElemToChannel { av_position: ch_bit(map[j]), syn_ele: layout_map[i][0], elem_id: layout_map[i][1], aac_position: pos };
            *layout |= e2c[i].av_position;
            i += 1;
            j += 1;
            nb_channels -= 1;
        }
        *current = i;
        return Ok(());
    }
    while nb_channels & 1 != 0 {
        if map[0] == CHAN_NONE {
            return Err(());
        }
        if map[0] == CHAN_UNUSED {
            break;
        }
        e2c[i] = ElemToChannel { av_position: ch_bit(map[0]), syn_ele: layout_map[i][0], elem_id: layout_map[i][1], aac_position: pos };
        *layout |= e2c[i].av_position;
        i += 1;
        nb_channels -= 1;
    }
    let mut j = if pos != AAC_CHANNEL_SIDE && nb_channels <= 3 { 3 } else { 1 };
    while nb_channels >= 2 {
        if j + 1 >= 6 || map[j] == CHAN_NONE || map[j + 1] == CHAN_NONE {
            return Err(());
        }
        i += assign_pair(e2c, layout_map, i, ch_bit(map[j]), ch_bit(map[j + 1]), pos, layout);
        j += 2;
        nb_channels -= 2;
    }
    while nb_channels & 1 != 0 {
        if map[5] == CHAN_NONE {
            return Err(());
        }
        e2c[i] = ElemToChannel { av_position: ch_bit(map[5]), syn_ele: layout_map[i][0], elem_id: layout_map[i][1], aac_position: pos };
        *layout |= e2c[i].av_position;
        i += 1;
        nb_channels -= 1;
    }
    if nb_channels != 0 {
        return Err(());
    }
    *current = i;
    Ok(())
}

/// `sniff_channel_order`: reorders `layout_map` and returns the channel mask (0: none).
fn sniff_channel_order(layout_map: &mut [[u8; 3]], tags: usize) -> u64 {
    let mut e2c = [ElemToChannel::default(); 4 * MAX_ELEM_ID];
    let mut layout = 0u64;
    if e2c.len() < tags {
        return 0;
    }
    let mut i = 0usize;
    let mut n = 0usize;
    while n < 3 && i < tags {
        for pos in [AAC_CHANNEL_FRONT, AAC_CHANNEL_SIDE, AAC_CHANNEL_BACK, AAC_CHANNEL_LFE] {
            if assign_channels(&mut e2c, layout_map, &mut layout, tags, n, pos, &mut i).is_err() {
                return 0;
            }
        }
        n += 1;
    }
    let total_non_cc_elements = i;
    let mut n = i;
    if layout == CH_LAYOUT_22POINT2 {
        // For 22.2 reorder the result as needed
        e2c.swap(2, 0);
        e2c.swap(2, 1);
        e2c.swap(6, 2);
        e2c.swap(4, 3);
        e2c.swap(6, 4);
        e2c.swap(7, 6);
        e2c.swap(9, 8);
        e2c.swap(11, 10);
        e2c.swap(12, 11);
    } else {
        // the AV channel position as a stable sort
        loop {
            let mut next_n = 0;
            for i in 1..n {
                if e2c[i - 1].av_position > e2c[i].av_position {
                    e2c.swap(i - 1, i);
                    next_n = i;
                }
            }
            n = next_n;
            if n == 0 {
                break;
            }
        }
    }
    for i in 0..total_non_cc_elements {
        layout_map[i] = [e2c[i].syn_ele, e2c[i].elem_id, e2c[i].aac_position];
    }
    layout
}

/// `ff_aac_set_default_channel_config`.
fn default_channel_config(channel_config: u32) -> Result<(LayoutMap, usize)> {
    if !(1..=14).contains(&channel_config) || (8..11).contains(&channel_config) {
        bail!("AAC: invalid default channel configuration ({channel_config})");
    }
    let tags = TAGS_PER_CONFIG[channel_config as usize] as usize;
    let mut map: LayoutMap = [[0; 3]; MAX_ELEM_ID * 4];
    map[..tags].copy_from_slice(&CHANNEL_LAYOUT_MAP[channel_config as usize - 1][..tags]);
    // 7.1 as FFmpeg assumes it (not strict): the second front pair are the side channels
    if channel_config == 7 {
        map[2][2] = AAC_CHANNEL_BACK;
    }
    Ok((map, tags))
}

/// `decode_channel_map`.
fn decode_channel_map(layout_map: &mut [[u8; 3]], ty: u8, gb: &mut Bits, n: usize) {
    for e in layout_map.iter_mut().take(n) {
        let syn_ele = match ty {
            AAC_CHANNEL_FRONT | AAC_CHANNEL_BACK | AAC_CHANNEL_SIDE => gb.get1() as u8,
            AAC_CHANNEL_CC => {
                gb.skip(1);
                TYPE_CCE
            }
            _ => TYPE_LFE,
        };
        *e = [syn_ele, gb.get(4) as u8, ty];
    }
}

/// `decode_pce`: the number of tags.
fn decode_pce(layout_map: &mut LayoutMap, gb: &mut Bits, byte_align_ref: usize) -> Result<usize> {
    gb.skip(2); // object_type
    gb.skip(4); // sampling_index (only compared for a warning)
    let num_front = gb.get(4) as usize;
    let num_side = gb.get(4) as usize;
    let num_back = gb.get(4) as usize;
    let num_lfe = gb.get(2) as usize;
    let num_assoc_data = gb.get(3) as usize;
    let num_cc = gb.get(4) as usize;
    if gb.get1() != 0 {
        gb.skip(4); // mono_mixdown_tag
    }
    if gb.get1() != 0 {
        gb.skip(4); // stereo_mixdown_tag
    }
    if gb.get1() != 0 {
        gb.skip(3); // mixdown_coeff_index and pseudo_surround
    }
    if gb.left() < (5 * (num_front + num_side + num_back + num_cc) + 4 * (num_lfe + num_assoc_data + num_cc)) as i64 {
        bail!("AAC: decode_pce: input buffer exhausted");
    }
    decode_channel_map(&mut layout_map[..], AAC_CHANNEL_FRONT, gb, num_front);
    let mut tags = num_front;
    decode_channel_map(&mut layout_map[tags..], AAC_CHANNEL_SIDE, gb, num_side);
    tags += num_side;
    decode_channel_map(&mut layout_map[tags..], AAC_CHANNEL_BACK, gb, num_back);
    tags += num_back;
    decode_channel_map(&mut layout_map[tags..], AAC_CHANNEL_LFE, gb, num_lfe);
    tags += num_lfe;
    gb.skip_long(4 * num_assoc_data as i64);
    decode_channel_map(&mut layout_map[tags..], AAC_CHANNEL_CC, gb, num_cc);
    tags += num_cc;

    // relative_align_get_bits
    let n = (byte_align_ref as i64 - gb.count() as i64) & 7;
    if n != 0 {
        gb.skip(n as u32);
    }

    // comment field, first byte is length
    let mut comment_len = gb.get(8) as i64 * 8;
    if gb.left() < comment_len {
        bail!("AAC: decode_pce: input buffer exhausted");
    }

    // height extension
    let base = (num_front * 2 + num_side * 2 + num_back * 2) as i64;
    let height_ext = comment_len >= 16 + base && gb.show(8) == 0xAC;
    if height_ext {
        let mut height_map = [[0u8; 16]; 4];
        let mut tag = [[[0u8; 3]; 16]; 6];
        let mut invalid = false;
        let mut height_tags = 0;
        gb.skip(8);
        for (pos, count) in [(AAC_CHANNEL_FRONT, num_front), (AAC_CHANNEL_SIDE, num_side), (AAC_CHANNEL_BACK, num_back)] {
            for i in 0..count {
                let height = gb.get(2) as u8;
                invalid |= height > 2;
                height_map[pos as usize][i] = height;
                tag[pos as usize][i] = layout_map[height_tags];
                height_tags += 1;
            }
        }
        for (pos, count) in [(AAC_CHANNEL_LFE, num_lfe), (AAC_CHANNEL_CC, num_cc)] {
            for i in 0..count {
                tag[pos as usize][i] = layout_map[height_tags];
                height_tags += 1;
            }
        }
        if !invalid {
            height_tags = 0;
            for i in 0..3u8 {
                for (pos, count) in [(AAC_CHANNEL_FRONT, num_front), (AAC_CHANNEL_SIDE, num_side), (AAC_CHANNEL_BACK, num_back)] {
                    for j in 0..count {
                        if height_map[pos as usize][j] == i {
                            layout_map[height_tags] = tag[pos as usize][j];
                            height_tags += 1;
                        }
                    }
                }
                if i == 0 {
                    for (pos, count) in [(AAC_CHANNEL_LFE, num_lfe), (AAC_CHANNEL_CC, num_cc)] {
                        for j in 0..count {
                            layout_map[height_tags] = tag[pos as usize][j];
                            height_tags += 1;
                        }
                    }
                }
            }
        }
        comment_len -= 8 + base;
    }
    gb.skip_long(comment_len);
    Ok(tags)
}

/// `sscanf(buf, "libfaac %d.%d", &major, &minor) == 2`.
fn is_libfaac(buf: &[u8]) -> bool {
    let s = buf.split(|&b| b == 0).next().unwrap_or(&[]);
    let Some(mut rest) = s.strip_prefix(b"libfaac") else { return false };
    let space = |b: u8| matches!(b, b' ' | b'\t' | b'\n' | 0x0b | 0x0c | b'\r');
    let int = |r: &mut &[u8]| -> bool {
        let mut t = *r;
        while let [b, tail @ ..] = t {
            if !space(*b) {
                break;
            }
            t = tail;
        }
        if let [b'+' | b'-', tail @ ..] = t {
            t = tail;
        }
        let digits = t.iter().take_while(|b| b.is_ascii_digit()).count();
        *r = &t[digits..];
        digits > 0
    };
    if !int(&mut rest) {
        return false;
    }
    let Some(mut rest) = rest.strip_prefix(b".") else { return false };
    int(&mut rest)
}

/// The decoder. Output is interleaved f32 in FFmpeg's channel order.
pub struct AacDecoder {
    oc: [OutputConfig; 2],
    che: [[Option<Box<ChannelElement>>; MAX_ELEM_ID]; 4],
    /// `tag_che_map`: the element (type, index) a bitstream tag decodes into.
    tag_che_map: [[Option<(u8, u8)>; MAX_ELEM_ID]; 4],
    tags_mapped: i32,
    /// `output_element`: (type, index, channel) of each output channel.
    output_element: [Option<(u8, u8, u8)>; MAX_CHANNELS],
    /// `avctx->ch_layout.nb_channels` and `avctx->sample_rate`.
    avctx_channels: usize,
    avctx_sample_rate: i32,
    random_state: i32,
    mdct1024: Mdct,
    mdct128: Mdct,
    mdct960: Mdct,
    mdct120: Mdct,
    mdct_ltp: Mdct,
    buf_mdct: Box<[f32; 1024]>,
    temp: Box<[f32; 128]>,
    /// The frame being decoded (`ac->frame` set) and its planar buffer.
    in_frame: bool,
    frame: Option<Vec<f32>>,
    frame_channels: usize,
    /// `avci->skip_samples` as the decoder sets it (libfaac streams).
    skip_samples: usize,
}

impl AacDecoder {
    /// `ff_aac_decode_init` up to the configuration, with the container's rate and channels.
    fn blank(sample_rate: u32, channels: usize) -> Result<AacDecoder> {
        if sample_rate > 96000 {
            bail!("AAC: sample rate {sample_rate} too high");
        }
        let mut oc = [OutputConfig::default(), OutputConfig::default()];
        oc[1].m4ac.sample_rate = sample_rate;
        // init_dsp: (1.0/N)/32768.0f as float, LTP -32786.0*2 + 36
        Ok(AacDecoder {
            oc,
            che: std::array::from_fn(|_| std::array::from_fn(|_| None)),
            tag_che_map: [[None; MAX_ELEM_ID]; 4],
            tags_mapped: 0,
            output_element: [None; MAX_CHANNELS],
            avctx_channels: channels,
            avctx_sample_rate: sample_rate as i32,
            random_state: 0x1f2e3d4c,
            mdct1024: Mdct::new(1024, true, ((1.0 / 1024.0) / 32768.0f64) as f32),
            mdct128: Mdct::new(128, true, ((1.0 / 128.0) / 32768.0f64) as f32),
            mdct960: Mdct::new(960, true, ((1.0 / 960.0) / 32768.0f64) as f32),
            mdct120: Mdct::new(120, true, ((1.0 / 120.0) / 32768.0f64) as f32),
            mdct_ltp: Mdct::new(1024, false, (-32786.0f64 * 2.0 + 36.0) as f32),
            buf_mdct: Box::new([0.0; 1024]),
            temp: Box::new([0.0; 128]),
            in_frame: false,
            frame: None,
            frame_channels: 0,
            skip_samples: 0,
        })
    }

    /// A decoder for the AudioSpecificConfig of an MP4 track (the extradata).
    pub fn new(asc: &[u8]) -> Result<AacDecoder> {
        let (rate, channels) = asc::demuxed(asc)?;
        let mut d = AacDecoder::blank(rate, channels as usize)?;
        d.decode_audio_specific_config(asc)?;
        if d.avctx_channels > MAX_CHANNELS {
            bail!("AAC: too many channels");
        }
        Ok(d)
    }

    /// A decoder without extradata (ADTS streams), from the container's sample rate and
    /// channel count; each ADTS header then configures it.
    pub fn from_params(sample_rate: u32, channels: u16) -> Result<AacDecoder> {
        let mut d = AacDecoder::blank(sample_rate, channels as usize)?;
        let m = &mut d.oc[1].m4ac;
        m.sampling_index = sample_rate_idx(sample_rate);
        m.sbr = -1;
        m.ps = -1;
        let chan_config = MPEG4AUDIO_CHANNELS.iter().position(|&c| c == channels as u32).unwrap_or(0) as u32;
        d.oc[1].m4ac.chan_config = chan_config;
        if chan_config != 0
            && let Ok((map, tags)) = default_channel_config(chan_config)
        {
            let _ = d.output_configure(Some(&map[..tags]), tags, OC_GLOBAL_HDR, false);
        }
        if d.avctx_channels > MAX_CHANNELS {
            bail!("AAC: too many channels");
        }
        Ok(d)
    }

    /// The output sample rate (`avctx->sample_rate`): final once a packet has returned
    /// audio (see the module docs).
    pub fn sample_rate(&self) -> u32 {
        self.avctx_sample_rate.max(0) as u32
    }

    /// The output channel count (`avctx->ch_layout.nb_channels`): final once a packet has
    /// returned audio (see the module docs).
    pub fn channels(&self) -> u16 {
        self.avctx_channels as u16
    }

    /// The output's channel positions (`avctx->ch_layout` as a mask of FFmpeg's channel
    /// bits, in the order of the samples); 0 when FFmpeg leaves the order unspecified.
    pub fn channel_mask(&self) -> u64 {
        let l = self.oc[1].layout;
        if l.count_ones() as usize == self.avctx_channels { l } else { 0 }
    }

    /// The (sample rate, channels) a stream decodes to, as FFmpeg reports them after its
    /// first frame: decodes `first_packet` with a decoder made from the track's
    /// AudioSpecificConfig (`asc`) or, for ADTS, from the container's rate and channels.
    /// Costs one frame's decoding; implicit SBR / PS (which change both) are only known
    /// this way. A packet that returns no audio leaves the signalled format.
    pub fn probe(asc: Option<&[u8]>, sample_rate: u32, channels: u16, first_packet: &[u8]) -> Result<(u32, u16)> {
        let mut d = match asc {
            Some(asc) => AacDecoder::new(asc)?,
            None => AacDecoder::from_params(sample_rate, channels)?,
        };
        d.decode(first_packet)?;
        Ok((d.sample_rate(), d.channels()))
    }

    /// `flush`: clears the overlap of every channel.
    pub fn flush(&mut self) {
        for che in self.che.iter_mut().rev().flatten().flatten() {
            for ch in &mut che.ch {
                ch.saved.fill(0.0);
            }
        }
    }

    /// Decodes one packet: every frame FFmpeg returns for it, interleaved; empty where it
    /// returns none. As FFmpeg's decode loop, bytes the decoder leaves (several raw data
    /// blocks or ADTS frames in one packet) are decoded as further packets, and an error
    /// after a frame keeps that frame.
    pub fn decode(&mut self, packet: &[u8]) -> Result<Vec<f32>> {
        let mut out = Vec::new();
        let mut off = 0usize;
        let mut got_any = false;
        while off < packet.len() {
            let buf = &packet[off..];
            match self.decode_frame(buf) {
                Ok((consumed, frame)) => {
                    if let Some(frame) = frame {
                        got_any = true;
                        let nch = self.frame_channels.max(1);
                        let mut frame = &frame[..];
                        // discard_samples with the decoder's skip_samples
                        if self.skip_samples > 0 {
                            let n = frame.len() / nch;
                            if n <= self.skip_samples {
                                self.skip_samples -= n;
                                frame = &[];
                            } else {
                                frame = &frame[self.skip_samples * nch..];
                                self.skip_samples = 0;
                            }
                        }
                        // x + 0.0 turns -0 into +0 and leaves every other value. FFmpeg's float
                        // transforms are compiled with -fno-signed-zeros (configure), and GCC
                        // uses it to emit `x - (a - b)` as `x + (b - a)`: in the split-radix
                        // BUTTERFLIES macro (libavutil/tx_template.c) `a3.im = i1 - t3` with
                        // `t3 = t5 - t1` becomes `i1 + (t1 - t5)`, which gives +0 where the
                        // source's IEEE result (and this port's) is -0, when i1 = -0 and
                        // t1 = t5, e.g. an all-zero short window whose bands carry a negative
                        // scalefactor (0 * -sf = -0). Built without the flag FFmpeg matches
                        // this port bit for bit, -0 included; with it, its output holds no -0
                        // in any of 365 test files. Details in the `tx` module docs.
                        out.extend(frame.iter().map(|&x| x + 0.0));
                    }
                    if consumed >= buf.len() || consumed == 0 {
                        break;
                    }
                    off += consumed;
                }
                Err(e) => {
                    if got_any {
                        break;
                    }
                    return Err(e);
                }
            }
        }
        Ok(out)
    }

    /// `aac_decode_frame`: the bytes used and the frame (interleaved), if any.
    fn decode_frame(&mut self, buf: &[u8]) -> Result<(usize, Option<Vec<f32>>)> {
        if buf.len() >= i32::MAX as usize / 8 {
            bail!("AAC: packet too large");
        }
        let mut gb = Bits::new(buf);
        self.in_frame = true;
        let r = self.decode_frame_int(&mut gb);
        self.in_frame = false;
        let frame = match r {
            Ok(f) => f,
            Err(e) => {
                self.pop_output_configuration();
                self.frame = None;
                return Err(e);
            }
        };
        let buf_consumed = (gb.count() + 7) >> 3;
        let mut buf_offset = buf_consumed;
        while buf_offset < buf.len() && buf[buf_offset] == 0 {
            buf_offset += 1;
        }
        let consumed = if buf.len() > buf_offset { buf_consumed } else { buf.len() };
        Ok((consumed, frame))
    }

    /// `aac_decode_frame_int` without its fail path.
    fn decode_frame_int(&mut self, gb: &mut Bits) -> Result<Option<Vec<f32>>> {
        if gb.show(12) == 0xfff {
            self.parse_adts_frame_header(gb)?;
            if self.oc[1].m4ac.sampling_index > 12 {
                bail!("AAC: invalid sampling rate index {}", self.oc[1].m4ac.sampling_index);
            }
        }
        self.frame_configure_elements();
        self.tags_mapped = 0;
        self.decode_frame_ga(gb)
    }

    /// `decode_audio_specific_config` (sync extension on) as the decoder's init runs it.
    fn decode_audio_specific_config(&mut self, data: &[u8]) -> Result<()> {
        let c = asc::parse(data, true)?;
        if c.sampling_index > 12 {
            bail!("AAC: invalid sampling rate index {}", c.sampling_index);
        }
        match c.object_type {
            AOT_AAC_MAIN | AOT_AAC_LC | AOT_AAC_LTP => {}
            AOT_AAC_SSR => bail!("AAC: SSR (object type 3) is not supported"),
            ot => bail!("AAC: audio object type {ot} is not supported"),
        }
        let m = &mut self.oc[1].m4ac;
        m.object_type = c.object_type;
        m.sampling_index = c.sampling_index;
        m.sample_rate = c.sample_rate;
        m.chan_config = c.chan_config;
        m.sbr = c.sbr;
        m.ps = c.ps;
        m.ext_sample_rate = c.ext_sample_rate;
        let mut gb = Bits::new(data);
        skip_base_config(&mut gb);
        self.decode_ga_specific_config(&mut gb, 0, c.chan_config)
    }

    /// `decode_ga_specific_config`.
    fn decode_ga_specific_config(&mut self, gb: &mut Bits, get_bit_alignment: usize, channel_config: u32) -> Result<()> {
        let frame_length_short = gb.get1() != 0;
        self.oc[1].m4ac.frame_length_short = frame_length_short;
        if gb.get1() != 0 {
            // dependsOnCoreCoder
            gb.skip(14); // coreCoderDelay
        }
        let extension_flag = gb.get1() != 0;
        let mut layout_map: LayoutMap = [[0; 3]; MAX_ELEM_ID * 4];
        let tags;
        if channel_config == 0 {
            gb.skip(4); // element_instance_tag
            tags = decode_pce(&mut layout_map, gb, get_bit_alignment)?;
        } else {
            (layout_map, tags) = default_channel_config(channel_config)?;
        }
        let m = &mut self.oc[1].m4ac;
        if count_channels(&layout_map[..tags]) > 1 {
            m.ps = 0;
        } else if m.sbr == 1 && m.ps == -1 {
            m.ps = 1;
        }
        self.output_configure(Some(&layout_map[..tags]), tags, OC_GLOBAL_HDR, false)?;
        if extension_flag {
            gb.skip(1); // extensionFlag3 (TBD in version 3)
        }
        Ok(())
    }

    /// `che_configure`.
    fn che_configure(&mut self, che_pos: u8, ty: u8, id: usize, channels: &mut usize) -> Result<()> {
        if *channels >= MAX_CHANNELS {
            bail!("AAC: too many channels");
        }
        let t = ty as usize;
        if che_pos != 0 {
            if self.che[t][id].is_none() {
                // sbr_ctx_alloc_init
                self.che[t][id] = Some(ChannelElement::new());
            }
            if ty != TYPE_CCE {
                let two = ty == TYPE_CPE || (ty == TYPE_SCE && self.oc[1].m4ac.ps == 1);
                if *channels >= MAX_CHANNELS - two as usize {
                    bail!("AAC: too many channels");
                }
                self.output_element[*channels] = Some((ty, id as u8, 0));
                *channels += 1;
                if two {
                    self.output_element[*channels] = Some((ty, id as u8, 1));
                    *channels += 1;
                }
            }
        } else {
            if self.che[t][id].is_some() {
                for row in self.tag_che_map.iter_mut() {
                    for e in row.iter_mut() {
                        if *e == Some((ty, id as u8)) {
                            *e = None;
                        }
                    }
                }
            }
            self.che[t][id] = None;
            self.output_element = [None; MAX_CHANNELS];
        }
        Ok(())
    }

    /// `frame_configure_elements`: every channel to its own buffer, then the output channels
    /// to a new frame (none without channels).
    fn frame_configure_elements(&mut self) {
        for che in self.che.iter_mut().flatten().flatten() {
            che.ch[0].out_ch = None;
            che.ch[1].out_ch = None;
        }
        self.frame = None;
        self.frame_channels = 0;
        if self.avctx_channels == 0 {
            return;
        }
        let nb = self.avctx_channels.min(MAX_CHANNELS);
        self.frame = Some(vec![0.0; nb * 2048]);
        self.frame_channels = nb;
        for ch in 0..nb {
            if let Some((t, i, c)) = self.output_element[ch]
                && let Some(che) = self.che[t as usize][i as usize].as_mut()
            {
                che.ch[c as usize].out_ch = Some(ch);
            }
        }
    }

    /// `push_output_configuration`.
    fn push_output_configuration(&mut self) -> bool {
        let mut pushed = false;
        if self.oc[1].status == OC_LOCKED || self.oc[0].status == OC_NONE {
            self.oc[0] = self.oc[1].clone();
            pushed = true;
        }
        self.oc[1].status = OC_NONE;
        pushed
    }

    /// `pop_output_configuration`.
    fn pop_output_configuration(&mut self) {
        if self.oc[1].status != OC_LOCKED && self.oc[0].status != OC_NONE {
            self.oc[1] = self.oc[0].clone();
            let (tags, status) = (self.oc[1].layout_map_tags, self.oc[1].status);
            let _ = self.output_configure(None, tags, status, false);
        }
    }

    /// `ff_aac_output_configure`; `layout_map` None is the configuration's own map.
    fn output_configure(&mut self, layout_map: Option<&[[u8; 3]]>, tags: usize, oc_type: u8, get_new_frame: bool) -> Result<()> {
        if get_new_frame && !self.in_frame {
            bail!("AAC: no frame to configure");
        }
        let mut map: LayoutMap = match layout_map {
            Some(m) => {
                self.oc[1].layout_map[..tags].copy_from_slice(&m[..tags]);
                self.oc[1].layout_map_tags = tags;
                let mut l = [[0; 3]; MAX_ELEM_ID * 4];
                l[..tags].copy_from_slice(&m[..tags]);
                l
            }
            None => self.oc[1].layout_map,
        };
        let mut id_map = [[0u8; MAX_ELEM_ID]; TYPE_END as usize + 1];
        let mut type_counts = [0u8; TYPE_END as usize + 1];
        for e in &map[..tags] {
            let (ty, id) = (e[0] as usize & 7, e[1] as usize & 63);
            id_map[ty][id] = type_counts[ty];
            type_counts[ty] = type_counts[ty].wrapping_add(1);
            if id_map[ty][id] as usize >= MAX_ELEM_ID {
                bail!("AAC: too large remapped id");
            }
        }
        // CHANNEL_ORDER_DEFAULT: sniff a reasonable channel order
        let mut layout = sniff_channel_order(&mut map[..], tags);
        if layout_map.is_none() {
            self.oc[1].layout_map = map;
        }
        let mut channels = 0usize;
        for e in &map[..tags] {
            let (ty, id, position) = (e[0], e[1] as usize & 63, e[2]);
            if ty as usize >= 4 {
                bail!("AAC: invalid element type in the channel map");
            }
            let iid = id_map[ty as usize][id] as usize;
            self.che_configure(position, ty, iid, &mut channels)?;
            self.tag_che_map[ty as usize][id] = self.che[ty as usize][iid].as_ref().map(|_| (ty, iid as u8));
        }
        if self.oc[1].m4ac.ps == 1 && channels == 2 {
            layout = if layout == CH_FRONT_CENTER { CH_LAYOUT_STEREO } else { 0 };
        }
        self.oc[1].layout = layout;
        self.oc[1].nb_channels = if layout != 0 { layout.count_ones() as usize } else { channels };
        self.avctx_channels = self.oc[1].nb_channels;
        self.oc[1].status = oc_type;
        if get_new_frame {
            self.frame_configure_elements();
        }
        Ok(())
    }

    /// `ff_aac_get_che`: the element (type, index) a tag decodes into.
    fn get_che(&mut self, ty: u8, elem_id: usize) -> Option<(u8, u8)> {
        let t = ty as usize;
        let cc = self.oc[1].m4ac.chan_config;
        // for PCE based channel configurations map the channels solely based on tags
        if cc == 0 {
            return self.tag_che_map[t][elem_id];
        }
        // allow single CPE stereo files to be signalled with mono configuration
        if self.tags_mapped == 0 && ty == TYPE_CPE && cc == 1 {
            self.push_output_configuration();
            let (map, tags) = default_channel_config(2).ok()?;
            self.output_configure(Some(&map[..tags]), tags, OC_TRIAL_FRAME, true).ok()?;
            self.oc[1].m4ac.chan_config = 2;
            self.oc[1].m4ac.ps = 0;
        }
        // and vice-versa
        if self.tags_mapped == 0 && ty == TYPE_SCE && self.oc[1].m4ac.chan_config == 2 {
            self.push_output_configuration();
            let mut map: LayoutMap = [[0; 3]; MAX_ELEM_ID * 4];
            map[0] = [TYPE_SCE, 0, AAC_CHANNEL_FRONT];
            map[1] = [TYPE_SCE, 1, AAC_CHANNEL_FRONT];
            self.output_configure(Some(&map[..2]), 2, OC_TRIAL_FRAME, true).ok()?;
            if self.oc[1].m4ac.sbr != 0 {
                self.oc[1].m4ac.ps = -1;
            }
        }
        let cc = self.oc[1].m4ac.chan_config;
        let tm = self.tags_mapped;
        let tags_cc = TAGS_PER_CONFIG.get(cc as usize).copied().unwrap_or(0) as i32;
        let has = |s: &Self, t: u8, i: usize| s.che[t as usize][i].as_ref().map(|_| (t, i as u8));
        // the fallthrough chain of the switch, entered at the configuration's case
        let entry = match cc {
            14 => 0,
            13 => 1,
            12 | 7 => 2,
            11 => 3,
            6 => 4,
            5 => 5,
            4 => 6,
            3 | 2 => 7,
            1 => 8,
            _ => return None,
        };
        let mut step = entry;
        loop {
            let hit: Option<(u8, usize)> = match step {
                0 if tm > 2 && ((ty == TYPE_CPE && elem_id < 3) || (ty == TYPE_LFE && elem_id < 1)) => Some((ty, elem_id)),
                1 if tm > 3 && ((ty == TYPE_CPE && elem_id < 8) || (ty == TYPE_SCE && elem_id < 6) || (ty == TYPE_LFE && elem_id < 2)) => Some((ty, elem_id)),
                2 if tm == 3 && ty == TYPE_CPE => Some((TYPE_CPE, 2)),
                3 if tm == 3 && ty == TYPE_SCE => Some((TYPE_SCE, 1)),
                // streams coding 5.1 as SCE[0] CPE[0] CPE[1] SCE[1]: SCE[1] as LFE[0]
                4 if tm == tags_cc - 1 && (ty == TYPE_LFE || ty == TYPE_SCE) => Some((TYPE_LFE, 0)),
                5 if tm == 2 && ty == TYPE_CPE => Some((TYPE_CPE, 1)),
                // streams coding 4.0 as SCE[0] CPE[0] LFE[0]: LFE[0] as SCE[1]
                6 if tm == tags_cc - 1 && (ty == TYPE_LFE || ty == TYPE_SCE) => Some((TYPE_SCE, 1)),
                6 if tm == 2 && cc == 4 && ty == TYPE_SCE => Some((TYPE_SCE, 1)),
                7 if tm == (cc != 2) as i32 && ty == TYPE_CPE => Some((TYPE_CPE, 0)),
                7 if tm == 1 && cc == 2 && ty == TYPE_SCE => Some((TYPE_SCE, 1)),
                8 if tm == 0 && ty == TYPE_SCE => Some((TYPE_SCE, 0)),
                _ => None,
            };
            if let Some((target_t, target_i)) = hit {
                self.tags_mapped += 1;
                let r = has(self, target_t, target_i);
                self.tag_che_map[t][elem_id] = r;
                return r;
            }
            step += 1;
            if step > 8 {
                return None;
            }
        }
    }

    /// `parse_adts_frame_header`.
    fn parse_adts_frame_header(&mut self, gb: &mut Bits) -> Result<()> {
        // ff_adts_header_parse
        if gb.get(12) != 0xfff {
            bail!("AAC: ADTS sync error");
        }
        gb.skip(1); // id
        gb.skip(2); // layer
        let crc_absent = gb.get1() != 0;
        let aot = gb.get(2);
        let sr = gb.get(4);
        if SAMPLE_RATES[sr as usize] == 0 {
            bail!("AAC: invalid ADTS sample rate index");
        }
        gb.skip(1); // private_bit
        let ch = gb.get(3);
        gb.skip(1); // original/copy
        gb.skip(1); // home
        gb.skip(1); // copyright_identification_bit
        gb.skip(1); // copyright_identification_start
        let size = gb.get(13);
        if size < 7 {
            bail!("AAC: invalid ADTS frame size");
        }
        gb.skip(11); // adts_buffer_fullness
        gb.skip(2); // number_of_raw_data_blocks_in_frame
        let object_type = aot + 1;
        if object_type == AOT_AAC_SSR {
            bail!("AAC: SSR (object type 3) is not supported");
        }

        self.push_output_configuration();
        if ch != 0 {
            self.oc[1].m4ac.chan_config = ch;
            let (map, tags) = default_channel_config(ch)?;
            let status = self.oc[1].status.max(OC_TRIAL_FRAME);
            self.output_configure(Some(&map[..tags]), tags, status, false)?;
        } else {
            // dual mono without a PCE is only assumed in dual mono mode (off)
            self.oc[1].m4ac.chan_config = 0;
        }
        let m = &mut self.oc[1].m4ac;
        m.sample_rate = SAMPLE_RATES[sr as usize];
        m.sampling_index = sr;
        m.object_type = object_type;
        m.frame_length_short = false;
        if self.oc[0].status != OC_LOCKED || self.oc[0].m4ac.chan_config != ch || self.oc[0].m4ac.sample_rate != SAMPLE_RATES[sr as usize] {
            self.oc[1].m4ac.sbr = -1;
            self.oc[1].m4ac.ps = -1;
        }
        if !crc_absent {
            gb.skip(16);
        }
        Ok(())
    }

    /// `decode_frame_ga`: the frame (interleaved), if one is output.
    fn decode_frame_ga(&mut self, gb: &mut Bits) -> Result<Option<Vec<f32>>> {
        let mut che_presence = [[0u8; MAX_ELEM_ID]; 4];
        let mut che_prev: Option<(u8, u8)> = None;
        let mut che_prev_type = TYPE_END;
        let mut samples = 0usize;
        let mut audio_found = false;
        let mut pce_found = false;
        let payload_alignment = gb.count();
        loop {
            let elem_type = gb.get(3) as u8;
            if elem_type == TYPE_END {
                break;
            }
            let mut elem_id = gb.get(4) as usize;
            if self.avctx_channels == 0 && elem_type != TYPE_PCE {
                bail!("AAC: no channel configuration");
            }
            let mut che_ref = None;
            if elem_type < TYPE_DSE {
                let p = &mut che_presence[elem_type as usize][elem_id];
                if *p > 1 {
                    bail!("AAC: channel element {elem_type}.{elem_id} duplicate");
                }
                *p += 1;
                let Some(r) = self.get_che(elem_type, elem_id) else {
                    bail!("AAC: channel element {elem_type}.{elem_id} is not allocated");
                };
                che_ref = Some(r);
                samples = if self.oc[1].m4ac.frame_length_short { 960 } else { 1024 };
            }
            let res: Result<()> = match elem_type {
                TYPE_SCE | TYPE_CPE | TYPE_CCE | TYPE_LFE => {
                    let (t, i) = che_ref.unwrap_or((0, 0));
                    let Some(mut che) = self.che[t as usize][i as usize].take() else {
                        bail!("AAC: channel element {elem_type}.{elem_id} is not allocated");
                    };
                    che.present = true;
                    let r = match elem_type {
                        TYPE_SCE | TYPE_LFE => {
                            audio_found = true;
                            self.decode_ics(&mut che.ch[0], gb, false)
                        }
                        TYPE_CPE => {
                            audio_found = true;
                            self.decode_cpe(gb, &mut che)
                        }
                        _ => self.decode_cce(gb, &mut che),
                    };
                    self.che[t as usize][i as usize] = Some(che);
                    r
                }
                TYPE_DSE => skip_data_stream_element(gb),
                TYPE_PCE => {
                    let mut layout_map: LayoutMap = [[0; 3]; MAX_ELEM_ID * 4];
                    let pushed = self.push_output_configuration();
                    if pce_found && !pushed {
                        bail!("AAC: a further program config element");
                    }
                    match decode_pce(&mut layout_map, gb, payload_alignment) {
                        Err(e) => Err(e),
                        Ok(tags) => {
                            if pce_found {
                                // "Not evaluating a further program_config_element"
                                self.pop_output_configuration();
                                Ok(())
                            } else {
                                let r = self.output_configure(Some(&layout_map[..tags]), tags, OC_TRIAL_PCE, true);
                                if r.is_ok() {
                                    self.oc[1].m4ac.chan_config = 0;
                                }
                                pce_found = true;
                                r
                            }
                        }
                    }
                }
                TYPE_FIL => {
                    if elem_id == 15 {
                        elem_id += gb.get(8) as usize;
                        elem_id -= 1;
                    }
                    if gb.left() < 8 * elem_id as i64 {
                        bail!("AAC: TYPE_FIL: input buffer exhausted");
                    }
                    let mut left = elem_id as i64;
                    let mut r = Ok(());
                    while left > 0 {
                        match self.decode_extension_payload(gb, left, che_prev, che_prev_type) {
                            Ok(n) => left -= n,
                            Err(e) => {
                                r = Err(e);
                                break;
                            }
                        }
                    }
                    r
                }
                _ => Err(anyhow!("AAC: invalid element")),
            };
            if elem_type < TYPE_DSE {
                che_prev = che_ref;
                che_prev_type = elem_type;
            }
            res?;
            if gb.left() < 3 {
                bail!("AAC: input buffer exhausted before END element found");
            }
        }

        if self.avctx_channels == 0 {
            return Ok(None);
        }
        let m = &self.oc[1].m4ac;
        let multiplier = if m.sbr == 1 { (m.ext_sample_rate > m.sample_rate) as u32 } else { 0 };
        samples <<= multiplier;
        self.spectral_to_sample(samples)?;

        if self.oc[1].status != OC_NONE && audio_found {
            // implicit SBR is only known once found in a frame
            self.avctx_sample_rate = (self.oc[1].m4ac.sample_rate << multiplier) as i32;
            self.oc[1].status = OC_LOCKED;
        }
        if samples != 0 && self.avctx_sample_rate <= 0 {
            bail!("AAC: cannot output a frame without a valid sample rate");
        }
        if samples == 0 {
            self.frame = None;
            return Ok(None);
        }
        let Some(frame) = self.frame.take() else { bail!("AAC: no frame data found") };
        let nch = self.frame_channels;
        let mut out = vec![0.0f32; samples * nch];
        for c in 0..nch {
            let plane = &frame[c * 2048..c * 2048 + samples];
            for (s, &v) in plane.iter().enumerate() {
                out[s * nch + c] = v;
            }
        }
        Ok(Some(out))
    }

    /// `decode_extension_payload`: the bytes it counts as used. `che` is the element before
    /// it and `elem_type` that element's type in the stream.
    fn decode_extension_payload(&mut self, gb: &mut Bits, cnt: i64, che: Option<(u8, u8)>, elem_type: u8) -> Result<i64> {
        let ty = gb.get(4);
        match ty {
            EXT_SBR_DATA | EXT_SBR_DATA_CRC => {
                let Some((t, i)) = che else {
                    // "SBR was found before the first channel element"
                    return Ok(cnt);
                };
                if self.oc[1].m4ac.sbr == 0 {
                    // "SBR signaled to be not-present but was found in the bitstream"
                    gb.skip_long(8 * cnt - 4);
                    return Ok(cnt);
                }
                if self.oc[1].m4ac.sbr == -1 && self.oc[1].status == OC_LOCKED {
                    // "Implicit SBR was found with a first occurrence after the first frame"
                    gb.skip_long(8 * cnt - 4);
                    return Ok(cnt);
                }
                if self.oc[1].m4ac.ps == -1 && self.oc[1].status < OC_LOCKED && self.avctx_channels == 1 {
                    // HE-AAC v2 found: mono becomes stereo (FFmpeg ignores the result)
                    self.oc[1].m4ac.sbr = 1;
                    self.oc[1].m4ac.ps = 1;
                    let (tags, status) = (self.oc[1].layout_map_tags, self.oc[1].status);
                    let _ = self.output_configure(None, tags, status, true);
                } else {
                    self.oc[1].m4ac.sbr = 1;
                }
                let fl960 = self.oc[1].m4ac.frame_length_short;
                match self.che[t as usize][i as usize].as_mut() {
                    Some(che) => {
                        let sbr = che.sbr.get_or_insert_with(|| sbr::SbrContext::new(t));
                        sbr::decode_extension(sbr, gb, ty == EXT_SBR_DATA_CRC, cnt, elem_type, fl960, &mut self.oc[1].m4ac);
                    }
                    // the element went away in the reconfiguration (FFmpeg keeps a stale one)
                    None => gb.skip_long(8 * cnt - 4),
                }
                Ok(cnt)
            }
            EXT_DYNAMIC_RANGE => Ok(decode_dynamic_range(gb)),
            EXT_FILL => {
                self.decode_fill(gb, 8 * cnt - 4);
                Ok(cnt)
            }
            _ => {
                gb.skip_long(8 * cnt - 4);
                Ok(cnt)
            }
        }
    }

    /// `decode_fill`: a "libfaac" string asks for 1024 samples to be skipped.
    fn decode_fill(&mut self, gb: &mut Bits, mut len: i64) {
        if len >= 13 + 7 * 8 {
            gb.skip(13);
            len -= 13;
            let mut buf = Vec::with_capacity(256);
            while buf.len() + 1 < 256 && len >= 8 {
                buf.push(gb.get(8) as u8);
                len -= 8;
            }
            if is_libfaac(&buf) {
                self.skip_samples = 1024;
            }
        }
        gb.skip_long(len);
    }

    /// `apply_channel_coupling` for the target element taken out of `che` at
    /// (`ty`, `elem_id`).
    fn apply_channel_coupling(&self, cc: &mut ChannelElement, ty: u8, elem_id: usize, coupling_point: i32, independent: bool) {
        let is_ltp = self.oc[1].m4ac.object_type == AOT_AAC_LTP;
        let len = 1024 << (self.oc[1].m4ac.sbr == 1) as usize;
        let apply = |target: &mut Sce, cce: &ChannelElement, index: usize| {
            if index >= 16 {
                return;
            }
            if independent {
                dsp::apply_independent_coupling(target, cce, index, len);
            } else {
                dsp::apply_dependent_coupling(is_ltp, target, cce, index);
            }
        };
        for cce in self.che[TYPE_CCE as usize].iter().flatten() {
            let mut index = 0usize;
            if cce.coup.coupling_point == coupling_point {
                let coup = &cce.coup;
                for c in 0..=coup.num_coupled {
                    if coup.type_[c] == ty && coup.id_select[c] == elem_id {
                        if coup.ch_select[c] != 1 {
                            apply(&mut cc.ch[0], cce, index);
                            if coup.ch_select[c] != 0 {
                                index += 1;
                            }
                        }
                        if coup.ch_select[c] != 2 {
                            apply(&mut cc.ch[1], cce, index);
                            index += 1;
                        }
                    } else {
                        index += 1 + (coup.ch_select[c] == 3) as usize;
                    }
                }
            }
        }
    }

    /// `spectral_to_sample`: the elements' tools, filterbank and coupling, in FFmpeg's order
    /// (LFE, CCE, CPE, SCE; by index), into their outputs and the frame.
    fn spectral_to_sample(&mut self, samples: usize) -> Result<()> {
        let aot = self.oc[1].m4ac.object_type;
        for ty in (0..4u8).rev() {
            for i in 0..MAX_ELEM_ID {
                let Some(mut che) = self.che[ty as usize][i].take() else { continue };
                let r = self.element_to_sample(&mut che, ty, i, aot, samples);
                if let Some(frame) = self.frame.as_mut() {
                    for ch in &che.ch {
                        if let Some(c) = ch.out_ch
                            && c < self.frame_channels
                        {
                            frame[c * 2048..c * 2048 + samples].copy_from_slice(&ch.ret_buf[..samples]);
                        }
                    }
                }
                self.che[ty as usize][i] = Some(che);
                r?;
            }
        }
        Ok(())
    }

    fn element_to_sample(&mut self, che: &mut ChannelElement, ty: u8, i: usize, aot: u32, samples: usize) -> Result<()> {
        if !che.present {
            // "ChannelElement missing"
            che.ch[0].ret_buf[..samples].fill(0.0);
            if ty == TYPE_CPE {
                che.ch[1].ret_buf[..samples].fill(0.0);
            }
            return Ok(());
        }
        if ty <= TYPE_CPE {
            self.apply_channel_coupling(che, ty, i, BEFORE_TNS, false);
        }
        if aot == AOT_AAC_LTP && che.ch[0].ics.predictor_present {
            if che.ch[0].ics.ltp.present {
                dsp::apply_ltp(&mut self.mdct_ltp, &mut che.ch[0], &mut self.buf_mdct[..]);
            }
            if che.ch[1].ics.ltp.present && ty == TYPE_CPE {
                dsp::apply_ltp(&mut self.mdct_ltp, &mut che.ch[1], &mut self.buf_mdct[..]);
            }
        }
        for ch in &mut che.ch {
            if ch.tns.present {
                let mut coeffs = std::mem::take(&mut ch.coeffs);
                dsp::apply_tns(&mut coeffs, ch, true);
                ch.coeffs = coeffs;
            }
        }
        if ty <= TYPE_CPE {
            self.apply_channel_coupling(che, ty, i, BETWEEN_TNS_AND_IMDCT, false);
        }
        if ty != TYPE_CCE || che.coup.coupling_point == AFTER_IMDCT {
            let n = if ty == TYPE_CPE { 2 } else { 1 };
            let short = self.oc[1].m4ac.frame_length_short;
            for ch in che.ch.iter_mut().take(n) {
                if short {
                    dsp::imdct_and_windowing_960(&mut self.mdct960, &mut self.mdct120, ch, &mut self.buf_mdct, &mut self.temp);
                } else {
                    dsp::imdct_and_windowing(&mut self.mdct1024, &mut self.mdct128, ch, &mut self.buf_mdct, &mut self.temp);
                }
                if aot == AOT_AAC_LTP {
                    dsp::update_ltp(ch, &self.buf_mdct[..]);
                }
            }
            if self.oc[1].m4ac.sbr > 0 {
                let m4ac = self.oc[1].m4ac;
                let sbr = che.sbr.get_or_insert_with(|| sbr::SbrContext::new(ty));
                let [c0, c1] = &mut che.ch;
                sbr::apply(sbr, ty, short, &m4ac, &mut c0.ret_buf, &mut c1.ret_buf);
            }
        }
        if ty <= TYPE_CCE {
            self.apply_channel_coupling(che, ty, i, AFTER_IMDCT, true);
        }
        // clip_output does nothing for float
        che.present = false;
        Ok(())
    }
}

/// Skips the AudioSpecificConfig up to its object type's specific config, as
/// `ff_mpeg4audio_get_config_gb` reads it.
fn skip_base_config(gb: &mut Bits) {
    let object_type = |gb: &mut Bits| {
        let o = gb.get(5);
        if o == 31 { 32 + gb.get(6) } else { o }
    };
    let sample_rate = |gb: &mut Bits| {
        if gb.get(4) == 0x0f {
            gb.skip(24);
        }
    };
    let ot = object_type(gb);
    sample_rate(gb);
    gb.skip(4); // chan_config
    // AOT_SBR, or AOT_PS unless it is the W6132 Annex YYYY draft MP3onMP4
    if ot == 5 || (ot == 29 && !(gb.show(3) & 0x03 != 0 && gb.show(9) & 0x3F == 0)) {
        sample_rate(gb);
        if object_type(gb) == 22 {
            gb.skip(4); // ext_chan_config
        }
    }
}

/// `skip_data_stream_element`.
fn skip_data_stream_element(gb: &mut Bits) -> Result<()> {
    let byte_align = gb.get1() != 0;
    let mut count = gb.get(8) as i64;
    if count == 255 {
        count += gb.get(8) as i64;
    }
    if byte_align {
        gb.align();
    }
    if gb.left() < 8 * count {
        bail!("AAC: skip_data_stream_element: input buffer exhausted");
    }
    gb.skip_long(8 * count);
    Ok(())
}

/// `decode_dynamic_range` (parsed, never applied): the bytes it used.
fn decode_dynamic_range(gb: &mut Bits) -> i64 {
    let mut n = 1i64;
    let mut drc_num_bands = 1usize;
    // pce_tag_present
    if gb.get1() != 0 {
        gb.skip(4); // pce_instance_tag
        gb.skip(4); // tag_reserved_bits
        n += 1;
    }
    // excluded_chns_present: decode_drc_channel_exclusions
    if gb.get1() != 0 {
        let mut num_excl_chan = 0usize;
        loop {
            gb.skip(7);
            num_excl_chan += 7;
            if !(num_excl_chan < MAX_CHANNELS - 7 && gb.get1() != 0) {
                break;
            }
        }
        n += (num_excl_chan / 7) as i64;
    }
    // drc_bands_present
    if gb.get1() != 0 {
        let band_incr = gb.get(4) as usize;
        gb.skip(4); // interpolation_scheme
        n += 1;
        drc_num_bands += band_incr;
        for _ in 0..drc_num_bands {
            gb.skip(8); // band_top
            n += 1;
        }
    }
    // prog_ref_level_present
    if gb.get1() != 0 {
        gb.skip(7); // prog_ref_level
        gb.skip(1); // prog_ref_level_reserved_bits
        n += 1;
    }
    for _ in 0..drc_num_bands {
        gb.skip(1); // dyn_rng_sgn
        gb.skip(7); // dyn_rng_ctl
        n += 1;
    }
    n
}
