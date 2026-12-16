//! AAC-LC encoder: FFmpeg's native `aac` encoder as Captare used it (`-c:a aac -b:a 160k`).
//!
//! Follows FFmpeg n9.1 libavcodec/aacenc.c / aacenc.h (frame loop, windowing, stereo decision,
//! bitstream syntax, AudioSpecificConfig/PCE), libavcodec/audio_frame_queue.c (packet timing)
//! and libavcodec/mpeg4audio.c (sample-rate index). n9.1's defaults are ported: the NMR
//! scalefactor-trellis coder (`aac_coder nmr`, the n9.1 default, not twoloop), CBR rate control
//! (`aac_rc cbr`), `aac_nmr_speed 0`, PNS, intensity stereo, M/S auto, TNS, no prediction/LTP,
//! LC profile. The output matches `-flags +bitexact` (no "Lavc" FIL element every 256 frames,
//! "Lavc" as the PCE comment). Rust port of FFmpeg (LGPL-2.1-or-later), see NOTICE.

// Loops and comparisons mirror FFmpeg's C so the port can be checked line by line.
#![allow(
    clippy::needless_range_loop,
    clippy::manual_memcpy,
    clippy::assign_op_pattern,
    clippy::neg_cmp_op_on_partial_ord,
    clippy::excessive_precision
)]

mod bits;
mod coder;
pub mod dec;
pub(in crate::audio) mod mdct;
mod nmr;
mod psy;
mod tables;
mod tns;

#[cfg(test)]
mod tests;

use anyhow::{Result, bail, ensure};

use crate::types::Packet;
use bits::BitWriter;
use coder::{QuantCache, tabs};
use mdct::Mdct;
use nmr::Nmr;
use psy::{Psy, WindowInfo};
use tables::{NUM_SWB_1024, NUM_SWB_128, SWB_OFFSET_1024, SWB_OFFSET_128, SWB_SIZE_1024, SWB_SIZE_128};
use tables::{TNS_MAX_BANDS_1024, TNS_MAX_BANDS_128};
use tns::Lpc;

pub(crate) const ONLY_LONG_SEQUENCE: i32 = 0;
pub(crate) const LONG_START_SEQUENCE: i32 = 1;
pub(crate) const EIGHT_SHORT_SEQUENCE: i32 = 2;
pub(crate) const LONG_STOP_SEQUENCE: i32 = 3;

pub(crate) const RESERVED_BT: u8 = 12;
pub(crate) const NOISE_BT: u8 = 13;
pub(crate) const INTENSITY_BT2: u8 = 14;
pub(crate) const INTENSITY_BT: u8 = 15;

pub(crate) const SCALE_DIV_512: i32 = 36;
pub(crate) const SCALE_ONE_POS: i32 = 140;
pub(crate) const SCALE_MAX_POS: i32 = 255;
pub(crate) const SCALE_MAX_DIFF: i32 = 60;
pub(crate) const SCALE_DIFF_ZERO: i32 = 60;
pub(crate) const POW_SF2_ZERO: i32 = 200;
pub(crate) const NOISE_PRE: i32 = 256;
pub(crate) const NOISE_PRE_BITS: u32 = 9;
pub(crate) const NOISE_OFFSET: i32 = 90;
pub(crate) const TNS_MAX_ORDER: usize = 20;

const TYPE_SCE: u8 = 0;
const TYPE_CPE: u8 = 1;
const TYPE_LFE: u8 = 3;
const TYPE_END: u32 = 7;

const MPEG4_SAMPLE_RATES: [u32; 13] = [96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000, 7350];

/// Samples per AAC frame.
pub const FRAME_SIZE: usize = 1024;

#[derive(Clone)]
pub(crate) struct Ics {
    pub max_sfb: usize,
    pub window_sequence: [i32; 2],
    pub use_kb_window: [u8; 2],
    pub group_len: [u8; 8],
    pub swb_offset: &'static [u16],
    pub swb_sizes: &'static [u8],
    pub num_swb: usize,
    pub num_windows: usize,
    pub tns_max_bands: usize,
    pub window_clipping: [u8; 8],
    pub clip_avoidance_factor: f32,
}

#[derive(Clone, Default)]
pub(crate) struct Tns {
    pub present: bool,
    pub n_filt: [i32; 8],
    pub length: [[i32; 4]; 8],
    pub direction: [[i32; 4]; 8],
    pub order: [[i32; 4]; 8],
    pub coef_idx: [[[i32; TNS_MAX_ORDER]; 4]; 8],
    pub coef: [[[f32; TNS_MAX_ORDER]; 4]; 8],
}

/// One channel's coding state (SingleChannelElement).
#[derive(Clone)]
pub(crate) struct Sce {
    pub ics: Ics,
    pub tns: Tns,
    pub num_pulse: i32,
    pub band_type: [u8; 128],
    pub band_alt: [u8; 128],
    pub sf_idx: [i32; 128],
    pub zeroes: [u8; 128],
    pub can_pns: [u8; 128],
    pub is_ener: [f32; 128],
    pub pns_ener: [f32; 128],
    pub pcoeffs: [f32; 1024],
    pub coeffs: [f32; 1024],
    pub ret_buf: [f32; 2048],
}

impl Sce {
    fn new(sri: usize) -> Sce {
        Sce {
            ics: Ics {
                max_sfb: 0,
                window_sequence: [0; 2],
                use_kb_window: [0; 2],
                group_len: [0; 8],
                swb_offset: SWB_OFFSET_1024[sri],
                swb_sizes: SWB_SIZE_1024[sri],
                num_swb: 0,
                num_windows: 0,
                tns_max_bands: 0,
                window_clipping: [0; 8],
                clip_avoidance_factor: 0.0,
            },
            tns: Tns::default(),
            num_pulse: 0,
            band_type: [0; 128],
            band_alt: [0; 128],
            sf_idx: [0; 128],
            zeroes: [0; 128],
            can_pns: [0; 128],
            is_ener: [0.0; 128],
            pns_ener: [0.0; 128],
            pcoeffs: [0.0; 1024],
            coeffs: [0.0; 1024],
            ret_buf: [0.0; 2048],
        }
    }
}

/// A channel element: SCE, CPE or LFE (ChannelElement).
pub(crate) struct ChannelElement {
    pub common_window: bool,
    pub ms_mode: i32,
    pub is_mode: bool,
    pub ms_mask: [u8; 128],
    pub is_mask: [u8; 128],
    pub ch: [Sce; 2],
}

pub(crate) struct Options {
    pub pns: bool,
    pub tns: bool,
    /// -1 auto, 0 off, 1 forced.
    pub mid_side: i32,
    pub intensity_stereo: bool,
}

/// The encoder state the coding tools share (AACEncContext without the channel elements).
pub(crate) struct Ctx {
    pub sample_rate: i32,
    pub bit_rate: i64,
    pub channels: usize,
    pub samplerate_index: usize,
    pub bandwidth: i32,
    pub frame_num: i64,
    pub options: Options,
    pub psy: Psy,
    pub cur_channel: usize,
    pub lambda: f32,
    pub last_frame_pb_count: i32,
    pub cache: QuantCache,
    pub scoefs: Box<[f32; 1024]>,
    pub nmr: Box<Nmr>,
    pub lpc: Lpc,
    pub pb: BitWriter,
}

struct Layout {
    /// Channel configuration for the ASC, 0 = PCE.
    chcfg: u32,
    /// Element count, then the element types.
    config: &'static [u8],
    /// AAC channel -> input channel.
    reorder: &'static [usize],
    /// front, side, back, lfe element counts (PCE).
    num_ele: [u32; 4],
    pairing: [&'static [u32]; 3],
    index: [&'static [u32]; 4],
    /// PCE height extension (`needs_height_ext`: a top channel in the layout), per front,
    /// side and back element; `None` writes the "Lavc" comment instead.
    height: Option<[&'static [u32]; 3]>,
}

/// One of FFmpeg's `aac_pce_configs` (aacenc.c): a layout coded with a PCE.
struct Pce {
    mask: u64,
    num_ele: [u32; 4],
    pairing: [&'static [u32]; 3],
    index: [&'static [u32]; 4],
    height: [&'static [u32]; 3],
    config: &'static [u8],
    reorder: &'static [usize],
}

/// `aac_pce_configs` up to 8 channels (FFmpeg n9.1; Captare mixes more down; the ambisonic
/// ones have no channel mask), generated from aacenc.c.
#[rustfmt::skip]
const PCE_CONFIGS: &[Pce] = &[
    Pce { mask: 0x4, num_ele: [1, 0, 0, 0], pairing: [&[0], &[], &[]], index: [&[0], &[], &[], &[]], height: [&[], &[], &[]], config: &[1, TYPE_SCE], reorder: &[0] },
    Pce { mask: 0x3, num_ele: [1, 0, 0, 0], pairing: [&[1], &[], &[]], index: [&[0], &[], &[], &[]], height: [&[], &[], &[]], config: &[1, TYPE_CPE], reorder: &[0, 1] },
    Pce { mask: 0xb, num_ele: [1, 0, 0, 1], pairing: [&[1], &[], &[]], index: [&[0], &[], &[], &[0]], height: [&[], &[], &[]], config: &[2, TYPE_CPE, TYPE_LFE], reorder: &[0, 1, 2] },
    Pce { mask: 0x103, num_ele: [1, 0, 1, 0], pairing: [&[1], &[], &[0]], index: [&[0], &[], &[0], &[]], height: [&[], &[], &[]], config: &[2, TYPE_CPE, TYPE_SCE], reorder: &[0, 1, 2] },
    Pce { mask: 0x7, num_ele: [2, 0, 0, 0], pairing: [&[0, 1], &[], &[]], index: [&[0, 0], &[], &[], &[]], height: [&[], &[], &[]], config: &[2, TYPE_SCE, TYPE_CPE], reorder: &[2, 0, 1] },
    Pce { mask: 0xf, num_ele: [2, 0, 0, 1], pairing: [&[0, 1], &[], &[]], index: [&[0, 0], &[], &[], &[0]], height: [&[], &[], &[]], config: &[3, TYPE_SCE, TYPE_CPE, TYPE_LFE], reorder: &[2, 0, 1, 3] },
    Pce { mask: 0x107, num_ele: [2, 0, 1, 0], pairing: [&[0, 1], &[], &[0]], index: [&[0, 0], &[], &[1], &[]], height: [&[], &[], &[]], config: &[3, TYPE_SCE, TYPE_CPE, TYPE_SCE], reorder: &[2, 0, 1, 3] },
    Pce { mask: 0x10f, num_ele: [2, 0, 1, 1], pairing: [&[0, 1], &[], &[0]], index: [&[0, 0], &[], &[1], &[0]], height: [&[], &[], &[]], config: &[4, TYPE_SCE, TYPE_CPE, TYPE_SCE, TYPE_LFE], reorder: &[2, 0, 1, 4, 3] },
    Pce { mask: 0x603, num_ele: [1, 0, 1, 0], pairing: [&[1], &[], &[1]], index: [&[0], &[], &[1], &[]], height: [&[], &[], &[]], config: &[2, TYPE_CPE, TYPE_CPE], reorder: &[0, 1, 2, 3] },
    Pce { mask: 0x33, num_ele: [1, 0, 1, 0], pairing: [&[1], &[], &[1]], index: [&[0], &[], &[1], &[]], height: [&[], &[], &[]], config: &[2, TYPE_CPE, TYPE_CPE], reorder: &[0, 1, 2, 3] },
    Pce { mask: 0x607, num_ele: [2, 0, 1, 0], pairing: [&[0, 1], &[], &[1]], index: [&[0, 0], &[], &[1], &[]], height: [&[], &[], &[]], config: &[3, TYPE_SCE, TYPE_CPE, TYPE_CPE], reorder: &[2, 0, 1, 3, 4] },
    Pce { mask: 0x60f, num_ele: [2, 0, 1, 1], pairing: [&[0, 1], &[], &[1]], index: [&[0, 0], &[], &[1], &[0]], height: [&[], &[], &[]], config: &[4, TYPE_SCE, TYPE_CPE, TYPE_CPE, TYPE_LFE], reorder: &[2, 0, 1, 4, 5, 3] },
    Pce { mask: 0x37, num_ele: [2, 0, 1, 0], pairing: [&[0, 1], &[], &[1]], index: [&[0, 0], &[], &[1], &[]], height: [&[], &[], &[]], config: &[3, TYPE_SCE, TYPE_CPE, TYPE_CPE], reorder: &[2, 0, 1, 3, 4] },
    Pce { mask: 0x3f, num_ele: [2, 0, 1, 1], pairing: [&[0, 1], &[], &[1]], index: [&[0, 0], &[], &[1], &[0]], height: [&[], &[], &[]], config: &[4, TYPE_SCE, TYPE_CPE, TYPE_CPE, TYPE_LFE], reorder: &[2, 0, 1, 4, 5, 3] },
    Pce { mask: 0x707, num_ele: [2, 0, 2, 0], pairing: [&[0, 1], &[], &[1, 0]], index: [&[0, 0], &[], &[1, 1], &[]], height: [&[], &[], &[]], config: &[4, TYPE_SCE, TYPE_CPE, TYPE_CPE, TYPE_SCE], reorder: &[2, 0, 1, 4, 5, 3] },
    Pce { mask: 0x6c3, num_ele: [2, 0, 1, 0], pairing: [&[1, 1], &[], &[1]], index: [&[0, 1], &[], &[2], &[]], height: [&[], &[], &[]], config: &[3, TYPE_CPE, TYPE_CPE, TYPE_CPE], reorder: &[2, 3, 0, 1, 4, 5] },
    Pce { mask: 0x137, num_ele: [2, 0, 2, 0], pairing: [&[0, 1], &[], &[1, 0]], index: [&[0, 0], &[], &[1, 1], &[]], height: [&[], &[], &[]], config: &[4, TYPE_SCE, TYPE_CPE, TYPE_CPE, TYPE_SCE], reorder: &[2, 0, 1, 3, 4, 5] },
    Pce { mask: 0x70f, num_ele: [2, 0, 2, 1], pairing: [&[0, 1], &[], &[1, 0]], index: [&[0, 0], &[], &[1, 1], &[0]], height: [&[], &[], &[]], config: &[5, TYPE_SCE, TYPE_CPE, TYPE_CPE, TYPE_SCE, TYPE_LFE], reorder: &[2, 0, 1, 5, 6, 4, 3] },
    Pce { mask: 0x13f, num_ele: [2, 0, 2, 1], pairing: [&[0, 1], &[], &[1, 0]], index: [&[0, 0], &[], &[1, 1], &[0]], height: [&[], &[], &[]], config: &[5, TYPE_SCE, TYPE_CPE, TYPE_CPE, TYPE_SCE, TYPE_LFE], reorder: &[2, 0, 1, 4, 5, 6, 3] },
    Pce { mask: 0x6cb, num_ele: [2, 0, 1, 1], pairing: [&[1, 1], &[], &[1]], index: [&[0, 1], &[], &[2], &[0]], height: [&[], &[], &[]], config: &[4, TYPE_CPE, TYPE_CPE, TYPE_CPE, TYPE_LFE], reorder: &[3, 4, 0, 1, 5, 6, 2] },
    Pce { mask: 0x637, num_ele: [2, 0, 2, 0], pairing: [&[0, 1], &[], &[1, 1]], index: [&[0, 0], &[], &[2, 1], &[]], height: [&[], &[], &[]], config: &[4, TYPE_SCE, TYPE_CPE, TYPE_CPE, TYPE_CPE], reorder: &[2, 0, 1, 3, 4, 5, 6] },
    Pce { mask: 0x6c7, num_ele: [3, 0, 1, 0], pairing: [&[0, 1, 1], &[], &[1]], index: [&[0, 0, 1], &[], &[2], &[]], height: [&[], &[], &[]], config: &[4, TYPE_SCE, TYPE_CPE, TYPE_CPE, TYPE_CPE], reorder: &[2, 3, 4, 0, 1, 5, 6] },
    Pce { mask: 0x63f, num_ele: [2, 0, 2, 1], pairing: [&[0, 1], &[], &[1, 1]], index: [&[0, 0], &[], &[2, 1], &[0]], height: [&[], &[], &[]], config: &[5, TYPE_SCE, TYPE_CPE, TYPE_CPE, TYPE_CPE, TYPE_LFE], reorder: &[2, 0, 1, 4, 5, 6, 7, 3] },
    Pce { mask: 0x6cf, num_ele: [3, 0, 1, 1], pairing: [&[0, 1, 1], &[], &[1]], index: [&[0, 0, 1], &[], &[2], &[0]], height: [&[], &[], &[]], config: &[5, TYPE_SCE, TYPE_CPE, TYPE_CPE, TYPE_CPE, TYPE_LFE], reorder: &[2, 4, 5, 0, 1, 6, 7, 3] },
    Pce { mask: 0xff, num_ele: [3, 0, 1, 1], pairing: [&[0, 1, 1], &[], &[1]], index: [&[0, 0, 1], &[], &[2], &[0]], height: [&[], &[], &[]], config: &[5, TYPE_SCE, TYPE_CPE, TYPE_CPE, TYPE_CPE, TYPE_LFE], reorder: &[2, 6, 7, 0, 1, 4, 5, 3] },
    Pce { mask: 0x737, num_ele: [2, 0, 3, 0], pairing: [&[0, 1], &[], &[1, 1, 0]], index: [&[0, 0], &[], &[1, 2, 1], &[]], height: [&[], &[], &[]], config: &[5, TYPE_SCE, TYPE_CPE, TYPE_CPE, TYPE_CPE, TYPE_SCE], reorder: &[2, 0, 1, 6, 7, 3, 4, 5] },
    Pce { mask: 0x560f, num_ele: [3, 0, 1, 1], pairing: [&[0, 1, 1], &[], &[1]], index: [&[0, 0, 2], &[], &[1], &[0]], height: [&[0, 0, 1], &[], &[0]], config: &[5, TYPE_SCE, TYPE_CPE, TYPE_CPE, TYPE_LFE, TYPE_CPE], reorder: &[2, 0, 1, 4, 5, 3, 6, 7] },
    Pce { mask: 0x503f, num_ele: [3, 0, 1, 1], pairing: [&[0, 1, 1], &[], &[1]], index: [&[0, 0, 2], &[], &[1], &[0]], height: [&[0, 0, 1], &[], &[0]], config: &[5, TYPE_SCE, TYPE_CPE, TYPE_CPE, TYPE_LFE, TYPE_CPE], reorder: &[2, 0, 1, 4, 5, 3, 6, 7] },
];

/// `aac_normal_chan_layouts` with `aac_chan_configs` / `aac_chan_maps`: (channel
/// configuration, layout, elements, reorder). 7.1 (wide, back), configuration 7, is left out:
/// FFmpeg codes it with a PCE unless told otherwise (`aac_allow_71wide`).
#[rustfmt::skip]
const NORMAL_CONFIGS: &[(u32, u64, &[u8], &[usize])] = &[
    (1, 0x4, &[1, TYPE_SCE], &[0]),
    (2, 0x3, &[1, TYPE_CPE], &[0, 1]),
    (3, 0x7, &[2, TYPE_SCE, TYPE_CPE], &[2, 0, 1]),
    (4, 0x107, &[3, TYPE_SCE, TYPE_CPE, TYPE_SCE], &[2, 0, 1, 3]),
    (5, 0x37, &[3, TYPE_SCE, TYPE_CPE, TYPE_CPE], &[2, 0, 1, 3, 4]),
    (6, 0x3f, &[4, TYPE_SCE, TYPE_CPE, TYPE_CPE, TYPE_LFE], &[2, 0, 1, 4, 5, 3]),
    (11, 0x13f, &[5, TYPE_SCE, TYPE_CPE, TYPE_CPE, TYPE_SCE, TYPE_LFE], &[2, 0, 1, 4, 5, 6, 3]),
    (12, 0x63f, &[5, TYPE_SCE, TYPE_CPE, TYPE_CPE, TYPE_CPE, TYPE_LFE], &[2, 0, 1, 6, 7, 4, 5, 3]),
    (14, 0x503f, &[5, TYPE_SCE, TYPE_CPE, TYPE_CPE, TYPE_LFE, TYPE_CPE], &[2, 0, 1, 4, 5, 3, 6, 7]),
];

/// Whether FFmpeg's encoder takes the layout `mask` names (FFmpeg's channel bits).
pub fn layout_supported(mask: u64) -> bool {
    layout_for_mask(mask).is_ok()
}

/// `aac_encode_init`'s choice for a layout given as FFmpeg channel bits: a standard channel
/// configuration, else a PCE (with the height extension when a top channel is in it), else
/// FFmpeg's "Unsupported channel layout".
fn layout_for_mask(mask: u64) -> Result<Layout> {
    const E: &[u32] = &[];
    if let Some(&(chcfg, _, config, reorder)) = NORMAL_CONFIGS.iter().find(|c| c.1 == mask) {
        return Ok(Layout { chcfg, config, reorder, num_ele: [0; 4], pairing: [E; 3], index: [E; 4], height: None });
    }
    let Some(p) = PCE_CONFIGS.iter().find(|p| p.mask == mask) else {
        bail!("AAC: unsupported channel layout \"{}\"", crate::audio::resample::ch::describe(mask));
    };
    // check_height_ext: TOP_FRONT_LEFT .. TOP_BACK_RIGHT
    let height_ext = mask & (0x3f << 12) != 0;
    Ok(Layout { chcfg: 0, config: p.config, reorder: p.reorder, num_ele: p.num_ele, pairing: p.pairing, index: p.index, height: height_ext.then_some(p.height) })
}

/// The layout FFmpeg picks for raw input with `-ac N` (av_channel_layout_default) and how its
/// encoder maps it (aac_chan_configs / aac_chan_maps, or a PCE from aac_pce_configs).
fn layout_for(channels: usize) -> Option<Layout> {
    const E: &[u32] = &[];
    Some(match channels {
        1 => Layout { chcfg: 1, config: &[1, TYPE_SCE], reorder: &[0], num_ele: [0; 4], pairing: [E; 3], index: [E; 4], height: None },
        2 => Layout { chcfg: 2, config: &[1, TYPE_CPE], reorder: &[0, 1], num_ele: [0; 4], pairing: [E; 3], index: [E; 4], height: None },
        // "2.1": not a standard configuration, coded with a PCE
        3 => Layout {
            chcfg: 0,
            config: &[2, TYPE_CPE, TYPE_LFE],
            reorder: &[0, 1, 2],
            num_ele: [1, 0, 0, 1],
            pairing: [&[1], &[0], &[0]],
            index: [&[0], &[0], &[0], &[0]],
            height: None,
        },
        // "4.0"
        4 => Layout {
            chcfg: 4,
            config: &[3, TYPE_SCE, TYPE_CPE, TYPE_SCE],
            reorder: &[2, 0, 1, 3],
            num_ele: [0; 4],
            pairing: [E; 3],
            index: [E; 4],
            height: None,
        },
        // "5.0" (back)
        5 => Layout {
            chcfg: 5,
            config: &[3, TYPE_SCE, TYPE_CPE, TYPE_CPE],
            reorder: &[2, 0, 1, 3, 4],
            num_ele: [0; 4],
            pairing: [E; 3],
            index: [E; 4],
            height: None,
        },
        // "5.1" (back)
        6 => Layout {
            chcfg: 6,
            config: &[4, TYPE_SCE, TYPE_CPE, TYPE_CPE, TYPE_LFE],
            reorder: &[2, 0, 1, 4, 5, 3],
            num_ele: [0; 4],
            pairing: [E; 3],
            index: [E; 4],
            height: None,
        },
        // "6.1" (FL FR FC LFE BC SL SR): PCE
        7 => Layout {
            chcfg: 0,
            config: &[5, TYPE_SCE, TYPE_CPE, TYPE_CPE, TYPE_SCE, TYPE_LFE],
            reorder: &[2, 0, 1, 5, 6, 4, 3],
            num_ele: [2, 0, 2, 1],
            pairing: [&[0, 1], &[0], &[1, 0]],
            index: [&[0, 0], &[0], &[1, 1], &[0]],
            height: None,
        },
        // "7.1"
        8 => Layout {
            chcfg: 12,
            config: &[5, TYPE_SCE, TYPE_CPE, TYPE_CPE, TYPE_CPE, TYPE_LFE],
            reorder: &[2, 0, 1, 6, 7, 4, 5, 3],
            num_ele: [0; 4],
            pairing: [E; 3],
            index: [E; 4],
            height: None,
        },
        _ => return None,
    })
}

/// FFmpeg's AAC encoder (n9.1 defaults, constant bitrate).
pub struct AacEncoder {
    s: Ctx,
    cpe: Vec<Box<ChannelElement>>,
    chan_map: &'static [u8],
    reorder: &'static [usize],
    extradata: Vec<u8>,
    planar: Vec<Box<[f32; 3072]>>,
    windows: [WindowInfo; 16],
    kbd_long: Vec<f32>,
    kbd_short: Vec<f32>,
    sine_long: Vec<f32>,
    sine_short: Vec<f32>,
    mdct1024: Mdct,
    mdct128: Mdct,
    /// Interleaved samples waiting for a whole frame.
    pending: Vec<f32>,
    /// Encode calls made (FFmpeg's avctx->frame_num at the next call).
    calls: i64,
    frames_sent: i64,
    /// Samples still owed packets (audio frame queue).
    remaining_samples: i64,
    next_pts: i64,
    flushed: bool,
}

impl AacEncoder {
    /// An encoder for interleaved f32 input. `bitrate` in bits/s (Captare: 160000; 0 = FFmpeg's
    /// per-element default). Sample rates: the MPEG-4 ones (96000 ... 7350); channels 1 to 8 in
    /// FFmpeg's default order for that count (mono, stereo, 2.1, 4.0, 5.0, 5.1, 6.1, 7.1).
    pub fn new(sample_rate: u32, channels: u16, bitrate: u32) -> Result<AacEncoder> {
        AacEncoder::with_layout(sample_rate, channels, 0, bitrate)
    }

    /// As [`AacEncoder::new`] for input whose channels are at the positions `mask` names
    /// (FFmpeg's channel bits, in their order; 0: FFmpeg's default for the count), coded as
    /// FFmpeg's encoder codes that layout or refused as it refuses it.
    pub fn with_layout(sample_rate: u32, channels: u16, mask: u64, bitrate: u32) -> Result<AacEncoder> {
        let channels = channels as usize;
        let layout = if mask == 0 {
            match layout_for(channels) {
                Some(l) => l,
                None => bail!("AAC: unsupported channel count {channels}"),
            }
        } else {
            ensure!(mask.count_ones() as usize == channels, "AAC: {channels} channels but a layout of {}", mask.count_ones());
            layout_for_mask(mask)?
        };
        let Some(sri) = MPEG4_SAMPLE_RATES.iter().position(|&r| r == sample_rate) else {
            bail!("AAC: unsupported sample rate {sample_rate}");
        };
        let chan_map = layout.config;
        let mut bit_rate = bitrate as i64;
        if bit_rate == 0 {
            for &t in &chan_map[1..] {
                bit_rate += match t {
                    TYPE_CPE => 128000,
                    TYPE_LFE => 16000,
                    _ => 69000,
                };
            }
        }
        let max = 6144.0 * channels as f64 / 1024.0 * sample_rate as f64;
        bit_rate = (max.min(bit_rate as f64)) as i64;

        let mut options = Options { pns: true, tns: true, mid_side: -1, intensity_stereo: true };
        if channels > 3 {
            options.mid_side = 0;
        }

        // coding bandwidth (NMR coder table, ear-tuned)
        let mut bandwidth;
        {
            let mut frame_br = (bit_rate / channels as i64) as i32;
            if frame_br >= 24000 {
                const RATES: [i32; 6] = [24000, 32000, 48000, 64000, 96000, 192000];
                const BWS: [i32; 6] = [14000, 14000, 15000, 16000, 19500, 22000];
                let mut i = 0;
                while i < RATES.len() - 2 && frame_br > RATES[i + 1] {
                    i += 1;
                }
                bandwidth = BWS[i]
                    + ((BWS[i + 1] - BWS[i]) as i64 * (frame_br - RATES[i]) as i64 / (RATES[i + 1] - RATES[i]) as i64) as i32;
                bandwidth = bandwidth.min(22000).min(sample_rate as i32 / 2);
            } else {
                if options.pns || options.intensity_stereo {
                    frame_br = (frame_br as f32 * 1.15) as i32;
                }
                bandwidth = 3000.max(cutoff_from_bitrate(frame_br, sample_rate as i32));
            }
            bandwidth = bandwidth.max(8000).min(sample_rate as i32 / 2);
        }

        let extradata = audio_specific_config(&layout, sri);

        let group_map: Vec<u8> = chan_map[1..].iter().map(|&t| (t == TYPE_CPE) as u8).collect();
        let psy = Psy::new(
            sample_rate as i32,
            bit_rate,
            channels,
            [SWB_SIZE_1024[sri], SWB_SIZE_128[sri]],
            [NUM_SWB_1024[sri] as usize, NUM_SWB_128[sri] as usize],
            &group_map,
            bandwidth,
        );
        let _ = tabs();
        let s = Ctx {
            sample_rate: sample_rate as i32,
            bit_rate,
            channels,
            samplerate_index: sri,
            bandwidth,
            frame_num: 0,
            options,
            psy,
            cur_channel: 0,
            lambda: 120.0,
            last_frame_pb_count: 0,
            cache: QuantCache::new(),
            scoefs: Box::new([0.0; 1024]),
            nmr: Nmr::new(),
            lpc: Lpc::new(2 * FRAME_SIZE),
            pb: BitWriter::with_capacity(8192 * channels),
        };
        let cpe = (0..chan_map[0] as usize)
            .map(|_| {
                Box::new(ChannelElement {
                    common_window: false,
                    ms_mode: 0,
                    is_mode: false,
                    ms_mask: [0; 128],
                    is_mask: [0; 128],
                    ch: [Sce::new(sri), Sce::new(sri)],
                })
            })
            .collect();
        Ok(AacEncoder {
            s,
            cpe,
            chan_map,
            reorder: layout.reorder,
            extradata,
            planar: (0..channels).map(|_| Box::new([0.0f32; 3072])).collect(),
            windows: [WindowInfo::default(); 16],
            kbd_long: mdct::kbd_window(4.0, 1024),
            kbd_short: mdct::kbd_window(6.0, 128),
            sine_long: mdct::sine_window(1024),
            sine_short: mdct::sine_window(128),
            mdct1024: Mdct::new(1024, 32768.0),
            mdct128: Mdct::new(128, 32768.0),
            pending: Vec::with_capacity(FRAME_SIZE * channels),
            calls: 0,
            frames_sent: 0,
            remaining_samples: FRAME_SIZE as i64,
            next_pts: -(FRAME_SIZE as i64),
            flushed: false,
        })
    }

    /// The AudioSpecificConfig (MP4 esds / Matroska CodecPrivate).
    pub fn extradata(&self) -> &[u8] {
        &self.extradata
    }

    /// Encoder delay in samples (1024): the first packet's pts is -1024; containers trim it
    /// with an edit list / CodecDelay.
    pub fn initial_padding(&self) -> u32 {
        FRAME_SIZE as u32
    }

    /// The bit rate the encoder works to (after FFmpeg's clamping).
    pub fn bit_rate(&self) -> i64 {
        self.s.bit_rate
    }

    /// Feed interleaved samples (any count); returns the packets that became ready. Packet
    /// times are in samples (time base 1/sample_rate), as FFmpeg's.
    pub fn encode(&mut self, samples: &[f32]) -> Result<Vec<Packet>> {
        if self.flushed {
            bail!("AAC: encode after flush");
        }
        let nch = self.s.channels;
        let frame_len = FRAME_SIZE * nch;
        let mut out = Vec::new();
        let mut rest = samples;
        if !self.pending.is_empty() {
            let take = (frame_len - self.pending.len()).min(rest.len());
            self.pending.extend_from_slice(&rest[..take]);
            rest = &rest[take..];
            if self.pending.len() == frame_len {
                let frame = std::mem::take(&mut self.pending);
                self.send_frame(Some(&frame), &mut out)?;
                self.pending = frame;
                self.pending.clear();
            }
        }
        while rest.len() >= frame_len {
            let (frame, tail) = rest.split_at(frame_len);
            self.send_frame(Some(frame), &mut out)?;
            rest = tail;
        }
        self.pending.extend_from_slice(rest);
        Ok(out)
    }

    /// End of input: encodes what is buffered and drains the encoder (the last packet is
    /// shorter when the input did not fill it). Packet count = ceil((samples + 1024) / 1024).
    pub fn flush(&mut self) -> Result<Vec<Packet>> {
        let mut out = Vec::new();
        if self.flushed {
            return Ok(out);
        }
        self.flushed = true;
        if !self.pending.is_empty() {
            let frame = std::mem::take(&mut self.pending);
            let n = frame.len() / self.s.channels;
            let frame = &frame[..n * self.s.channels];
            self.send_frame(Some(frame), &mut out)?;
        }
        if self.frames_sent == 0 {
            return Ok(out);
        }
        // avcodec_send_frame(NULL): one call at frame_num F, the rest at F + 1
        let mut fnum = self.calls;
        while self.remaining_samples > 0 {
            match self.encode_frame(None, fnum)? {
                Some(p) => self.push_packet(p, &mut out),
                None => break,
            }
            fnum = self.calls + 1;
        }
        Ok(out)
    }

    fn send_frame(&mut self, frame: Option<&[f32]>, out: &mut Vec<Packet>) -> Result<()> {
        let fnum = self.calls;
        if let Some(f) = frame {
            self.frames_sent += 1;
            self.remaining_samples += (f.len() / self.s.channels) as i64;
        }
        let r = self.encode_frame(frame, fnum)?;
        self.calls += 1;
        if let Some(p) = r {
            self.push_packet(p, out);
        }
        Ok(())
    }

    fn push_packet(&mut self, data: Vec<u8>, out: &mut Vec<Packet>) {
        let removed = self.remaining_samples.min(FRAME_SIZE as i64);
        self.remaining_samples -= removed;
        out.push(Packet { track: 0, pts: self.next_pts, dts: self.next_pts, duration: removed, keyframe: true, data });
        self.next_pts += FRAME_SIZE as i64;
    }

    /// copy_input_samples: shift the planar history and append a frame (zero-padded).
    fn copy_input_samples(&mut self, frame: Option<&[f32]>) {
        let nch = self.s.channels;
        let n = frame.map_or(0, |f| f.len() / nch);
        let end = 2048 + n;
        for ch in 0..nch {
            let p = &mut self.planar[ch];
            p.copy_within(2048..3072, 1024);
            if let Some(f) = frame {
                let src = self.reorder[ch];
                for i in 0..n {
                    p[2048 + i] = f[i * nch + src];
                }
            }
            p[end..3072].fill(0.0);
        }
    }

    fn apply_window_and_mdct(&mut self, ei: usize, ch: usize, pch: usize) {
        let sce = &mut self.cpe[ei].ch[ch];
        let audio = &mut self.planar[pch];
        let out = &mut sce.ret_buf;
        let kb = sce.ics.use_kb_window;
        let long = |k: u8| if k != 0 { &self.kbd_long } else { &self.sine_long };
        let short = |k: u8| if k != 0 { &self.kbd_short } else { &self.sine_short };
        match sce.ics.window_sequence[0] {
            ONLY_LONG_SEQUENCE => {
                let lw = long(kb[0]);
                let pw = long(kb[1]);
                for i in 0..1024 {
                    out[i] = audio[i] * lw[i];
                    out[1024 + i] = audio[1024 + i] * pw[1023 - i];
                }
            }
            LONG_START_SEQUENCE => {
                let lw = long(kb[1]);
                let sw = short(kb[0]);
                for i in 0..1024 {
                    out[i] = audio[i] * lw[i];
                }
                out[1024..1024 + 448].copy_from_slice(&audio[1024..1024 + 448]);
                for i in 0..128 {
                    out[1024 + 448 + i] = audio[1024 + 448 + i] * sw[127 - i];
                }
                out[1024 + 576..2048].fill(0.0);
            }
            LONG_STOP_SEQUENCE => {
                let lw = long(kb[0]);
                let sw = short(kb[1]);
                out[..448].fill(0.0);
                for i in 0..128 {
                    out[448 + i] = audio[448 + i] * sw[i];
                }
                out[576..1024].copy_from_slice(&audio[576..1024]);
                for i in 0..1024 {
                    out[1024 + i] = audio[1024 + i] * lw[1023 - i];
                }
            }
            _ => {
                let sw = short(kb[0]);
                let pw = short(kb[1]);
                for w in 0..8 {
                    let inp = 448 + w * 128;
                    let o = w * 256;
                    let first = if w != 0 { pw } else { sw };
                    for i in 0..128 {
                        out[o + i] = audio[inp + i] * first[i];
                        out[o + 128 + i] = audio[inp + 128 + i] * sw[127 - i];
                    }
                }
            }
        }
        if sce.ics.window_sequence[0] != EIGHT_SHORT_SEQUENCE {
            self.mdct1024.forward(&out[..], &mut sce.coeffs[..]);
        } else {
            for i in (0..1024).step_by(128) {
                self.mdct128.forward(&out[i * 2..i * 2 + 256], &mut sce.coeffs[i..i + 128]);
            }
        }
        audio.copy_within(1024..2048, 0);
        sce.pcoeffs = sce.coeffs;
    }

    /// aac_encode_frame: one call of FFmpeg's encode callback. `frame_num` as FFmpeg's.
    fn encode_frame(&mut self, frame: Option<&[f32]>, frame_num: i64) -> Result<Option<Vec<u8>>> {
        self.copy_input_samples(frame);
        if frame_num == 0 {
            return Ok(None);
        }
        self.s.frame_num = frame_num;
        let have_frame = frame.is_some();
        let sri = self.s.samplerate_index;
        let nelem = self.chan_map[0] as usize;

        let mut start_ch = 0;
        for i in 0..nelem {
            let tag = self.chan_map[i + 1];
            let chans = if tag == TYPE_CPE { 2 } else { 1 };
            let mut wi_paired = false;
            if chans == 2 && tag != TYPE_LFE && have_frame {
                let prev0 = self.cpe[i].ch[0].ics.window_sequence[0];
                let prev1 = self.cpe[i].ch[1].ics.window_sequence[0];
                let r = self.s.psy.window_pair(
                    &self.planar[start_ch][1536..],
                    &self.planar[start_ch + 1][1536..],
                    start_ch,
                    start_ch + 1,
                    prev0,
                    prev1,
                );
                self.windows[start_ch] = r[0];
                self.windows[start_ch + 1] = r[1];
                wi_paired = true;
            }
            for ch in 0..chans {
                let cur = start_ch + ch;
                self.s.cur_channel = cur;
                if tag == TYPE_LFE {
                    let wi = &mut self.windows[cur];
                    wi.window_type[0] = ONLY_LONG_SEQUENCE;
                    wi.window_type[1] = ONLY_LONG_SEQUENCE;
                    wi.window_shape = 0;
                    wi.num_windows = 1;
                    wi.grouping[0] = 1;
                    wi.clipping[0] = 0.0;
                    self.cpe[i].ch[ch].ics.num_swb = if sri >= 8 { 1 } else { 3 };
                } else if !wi_paired {
                    let prev = self.cpe[i].ch[ch].ics.window_sequence[0];
                    let la = if have_frame { Some(&self.planar[cur][1536..]) } else { None };
                    self.windows[cur] = self.s.psy.window(la, cur, prev);
                }
                let wi = self.windows[cur];
                {
                    let ics = &mut self.cpe[i].ch[ch].ics;
                    ics.window_sequence[1] = ics.window_sequence[0];
                    ics.window_sequence[0] = wi.window_type[0];
                    ics.use_kb_window[1] = ics.use_kb_window[0];
                    ics.use_kb_window[0] = wi.window_shape as u8;
                    ics.num_windows = wi.num_windows as usize;
                    let short = ics.num_windows == 8;
                    ics.swb_sizes = self.s.psy.bands[short as usize];
                    if tag != TYPE_LFE {
                        ics.num_swb = self.s.psy.num_bands[short as usize];
                    }
                    ics.max_sfb = ics.max_sfb.min(ics.num_swb);
                    ics.swb_offset = if wi.window_type[0] == EIGHT_SHORT_SEQUENCE {
                        SWB_OFFSET_128[sri]
                    } else {
                        SWB_OFFSET_1024[sri]
                    };
                    ics.tns_max_bands = if wi.window_type[0] == EIGHT_SHORT_SEQUENCE {
                        TNS_MAX_BANDS_128[sri] as usize
                    } else {
                        TNS_MAX_BANDS_1024[sri] as usize
                    };
                    for w in 0..ics.num_windows {
                        ics.group_len[w] = wi.grouping[w] as u8;
                    }
                    // The NMR coder never pre-attenuates hot frames (clipping zeroed).
                    for w in 0..ics.num_windows {
                        self.windows[cur].clipping[w] = 0.0;
                        ics.window_clipping[w] = 0;
                    }
                    ics.clip_avoidance_factor = 1.0;
                }
                self.apply_window_and_mdct(i, ch, cur);
                if self.cpe[i].ch[ch].coeffs.iter().any(|c| !(c.abs() < 1e16)) {
                    bail!("AAC: input contains (near) NaN/+-Inf");
                }
            }
            start_ch += chans;
        }

        let nch = self.s.channels;
        let cap = 6144 * nch as i32 - 3;
        let mut its = 0;
        let (mut ms_mode, mut is_mode, mut tns_mode) = (false, false, false);
        let mut tag = 0u8;
        loop {
            self.s.pb.reset();
            start_ch = 0;
            let mut target_bits = 0i32;
            let mut chan_el_counter = [0u32; 4];
            for i in 0..nelem {
                tag = self.chan_map[i + 1];
                let chans = if tag == TYPE_CPE { 2 } else { 1 };
                let s = &mut self.s;
                let cpe = &mut *self.cpe[i];
                cpe.common_window = false;
                cpe.is_mask = [0; 128];
                cpe.ms_mask = [0; 128];
                s.pb.put(3, tag as u32);
                s.pb.put(4, chan_el_counter[tag as usize]);
                chan_el_counter[tag as usize] += 1;
                for ch in 0..chans {
                    let sce = &mut cpe.ch[ch];
                    sce.tns = Tns::default();
                    for bt in sce.band_type.iter_mut() {
                        if *bt > RESERVED_BT {
                            *bt = 0;
                        }
                    }
                }
                s.psy.bitres.alloc = -1;
                s.psy.bitres.bits = s.last_frame_pb_count / nch as i32;
                {
                    let c1: &[f32] = if chans == 2 { &cpe.ch[1].coeffs } else { &[] };
                    s.psy.analyze(frame_num, start_ch, [&cpe.ch[0].coeffs, c1], &self.windows[start_ch..]);
                }
                if s.psy.bitres.alloc > 0 {
                    target_bits = (target_bits as f32 + s.psy.bitres.alloc as f32 * (s.lambda / 120.0)) as i32;
                    s.psy.bitres.alloc /= chans as i32;
                }
                let wi0 = self.windows[start_ch];
                if chans > 1 {
                    let wi1 = self.windows[start_ch + 1];
                    if wi0.window_type[0] == wi1.window_type[0] && wi0.window_shape == wi1.window_shape {
                        cpe.common_window = true;
                        for w in 0..wi0.num_windows as usize {
                            if wi0.grouping[w] != wi1.grouping[w] {
                                cpe.common_window = false;
                                break;
                            }
                        }
                    }
                }

                // NMR: TNS runs before the quantizer
                if s.options.tns {
                    for ch in 0..chans {
                        s.cur_channel = start_ch + ch;
                        let sce = &mut cpe.ch[ch];
                        if chans == 1 && s.options.pns {
                            coder::mark_pns(s, sce);
                        }
                        tns::search_for_tns(s, sce);
                        tns::apply_tns(sce);
                        if sce.tns.present {
                            tns_mode = true;
                        }
                    }
                }
                if chans == 2 && cpe.common_window && s.options.pns {
                    s.cur_channel = start_ch;
                    coder::mark_pns(s, &mut cpe.ch[0]);
                    s.cur_channel = start_ch + 1;
                    coder::mark_pns(s, &mut cpe.ch[1]);
                    for b in 0..128 {
                        if cpe.ch[0].can_pns[b] == 0 || cpe.ch[1].can_pns[b] == 0 {
                            cpe.ch[0].can_pns[b] = 0;
                            cpe.ch[1].can_pns[b] = 0;
                        }
                    }
                }
                if chans == 2 && cpe.common_window && (s.options.mid_side != 0 || s.options.intensity_stereo) {
                    s.cur_channel = start_ch;
                    nmr::decide_stereo(s, cpe);
                }
                s.nmr.pair = chans == 2;
                for ch in 0..chans {
                    s.cur_channel = start_ch + ch;
                    let lambda = s.lambda;
                    nmr::search_for_quantizers(s, &mut cpe.ch, ch, lambda);
                }
                s.cur_channel = start_ch;
                if s.options.intensity_stereo && cpe.is_mode {
                    is_mode = true;
                }
                adjust_frame_information(cpe, chans);
                if chans == 2 {
                    s.pb.put(1, cpe.common_window as u32);
                    if cpe.common_window {
                        put_ics_info(&mut s.pb, &cpe.ch[0].ics);
                        encode_ms_info(&mut s.pb, cpe);
                        if cpe.ms_mode != 0 {
                            ms_mode = true;
                        }
                    }
                }
                for ch in 0..chans {
                    s.cur_channel = start_ch + ch;
                    let common = cpe.common_window;
                    encode_individual_channel(s, &mut cpe.ch[ch], common);
                }
                start_ch += chans;
            }

            let frame_bits = self.s.pb.count() as i32;
            // The NMR coder rate-controls itself: only a hard overflow re-encodes.
            if frame_bits < cap {
                break;
            }
            let s = &mut self.s;
            let mut rate_bits = (s.bit_rate * 1024 / s.sample_rate as i64) as i32;
            rate_bits = rate_bits.min(cap);
            let mut too_many_bits = target_bits.max(rate_bits);
            too_many_bits = too_many_bits.min(cap);
            let mut too_few_bits = (rate_bits - rate_bits / 4).max(target_bits).min(too_many_bits);
            too_few_bits -= too_few_bits / 8;
            too_many_bits += too_many_bits / 2;
            if its == 0 || (its < 5 && (frame_bits < too_few_bits || frame_bits > too_many_bits)) || frame_bits >= cap {
                let mut ratio = rate_bits as f32 / frame_bits as f32;
                if frame_bits >= too_few_bits && frame_bits <= too_many_bits {
                    ratio = ratio.sqrt().sqrt();
                    ratio = ratio.clamp(0.9, 1.1);
                } else {
                    ratio = ratio.sqrt();
                }
                s.lambda = (s.lambda * ratio).clamp(f32::EPSILON, 65536.0);
                if ratio > 0.9 && ratio < 1.1 {
                    break;
                }
                if is_mode || ms_mode || tns_mode {
                    for i in 0..nelem {
                        // FFmpeg restores with the last element's tag here
                        let chans = if tag == TYPE_CPE { 2 } else { 1 };
                        for ch in 0..chans {
                            let sce = &mut self.cpe[i].ch[ch];
                            sce.coeffs = sce.pcoeffs;
                        }
                    }
                }
                its += 1;
                if its > 64 {
                    // safety stop (FFmpeg has none); legality caps converge long before
                    break;
                }
            } else {
                break;
            }
        }

        self.s.pb.put(3, TYPE_END);
        let data = self.s.pb.bytes().to_vec();
        self.s.last_frame_pb_count = (data.len() * 8) as i32;

        let n = &mut self.s.nmr;
        let counted: i32 = n.counted[..nch].iter().sum();
        if counted > 0 {
            let side = self.s.last_frame_pb_count as f32 - counted as f32;
            if n.side_inited {
                n.side_ema += 0.125 * (side - n.side_ema);
            } else {
                n.side_ema = side;
                n.side_inited = true;
            }
        }
        Ok(Some(data))
    }
}

/// AAC_CUTOFF_FROM_BITRATE(bit_rate, 1, sample_rate)
fn cutoff_from_bitrate(br: i32, sample_rate: i32) -> i32 {
    if br == 0 {
        return sample_rate / 2;
    }
    let a = (br / 5).max(br * 15 / 32 - 5500).min(3000 + br / 4).min(12000 + br / 16);
    a.min(22000).min(sample_rate / 2)
}

/// put_audio_specific_config (+ put_pce).
fn audio_specific_config(layout: &Layout, sri: usize) -> Vec<u8> {
    let mut pb = BitWriter::with_capacity(32);
    pb.put(5, 2); // AAC LC (profile + 1)
    pb.put(4, sri as u32);
    pb.put(4, layout.chcfg);
    pb.put(1, 0); // 1024-sample frames
    pb.put(1, 0); // no core coder
    pb.put(1, 0); // no extension
    if layout.chcfg == 0 {
        let aux = b"Lavc";
        pb.put(4, 0);
        pb.put(2, 1); // profile LC
        pb.put(4, sri as u32);
        pb.put(4, layout.num_ele[0]);
        pb.put(4, layout.num_ele[1]);
        pb.put(4, layout.num_ele[2]);
        pb.put(2, layout.num_ele[3]);
        pb.put(3, 0);
        pb.put(4, 0);
        pb.put(1, 0);
        pb.put(1, 0);
        pb.put(1, 0);
        for i in 0..4 {
            for j in 0..layout.num_ele[i] as usize {
                if i < 3 {
                    pb.put(1, layout.pairing[i][j]);
                }
                pb.put(4, layout.index[i][j]);
            }
        }
        pb.align();
        if let Some(height) = layout.height {
            // the height extension: 0xAC, two bits per front/side/back element, CRC-8 (ATM)
            let mut h = BitWriter::with_capacity(16);
            h.put(8, 0xAC);
            for i in 0..3 {
                for j in 0..layout.num_ele[i] as usize {
                    h.put(2, height[i][j]);
                }
            }
            let bits = 8 + 2 * (layout.num_ele[0] + layout.num_ele[1] + layout.num_ele[2]) as usize;
            h.align();
            let buf = h.bytes().to_vec();
            pb.put(8, buf.len() as u32 + 1);
            for k in 0..bits {
                pb.put(1, (buf[k / 8] >> (7 - k % 8) & 1) as u32);
            }
            pb.align();
            pb.put(8, crc8_atm(&buf) as u32);
        } else {
            pb.put(8, aux.len() as u32);
            for &c in aux {
                pb.put(8, c as u32);
            }
        }
    }
    pb.put(11, 0x2b7); // sync extension
    pb.put(5, 5); // AOT_SBR
    pb.put(1, 0); // SBR absent
    pb.bytes().to_vec()
}

/// `av_crc` with AV_CRC_8_ATM (polynomial 0x07) from 0xFF.
fn crc8_atm(data: &[u8]) -> u8 {
    let mut crc = 0xFFu8;
    for &b in data {
        crc ^= b;
        for _ in 0..8 {
            crc = if crc & 0x80 != 0 { (crc << 1) ^ 0x07 } else { crc << 1 };
        }
    }
    crc
}

/// put_ics_info (Table 4.6).
fn put_ics_info(pb: &mut BitWriter, info: &Ics) {
    pb.put(1, 0);
    pb.put(2, info.window_sequence[0] as u32);
    pb.put(1, info.use_kb_window[0] as u32);
    if info.window_sequence[0] != EIGHT_SHORT_SEQUENCE {
        pb.put(6, info.max_sfb as u32);
        pb.put(1, 0);
    } else {
        pb.put(4, info.max_sfb as u32);
        for w in 1..8 {
            pb.put(1, (info.group_len[w] == 0) as u32);
        }
    }
}

/// encode_ms_info (4.6.8.1).
fn encode_ms_info(pb: &mut BitWriter, cpe: &ChannelElement) {
    pb.put(2, cpe.ms_mode as u32);
    if cpe.ms_mode == 1 {
        let ics = &cpe.ch[0].ics;
        let mut w = 0;
        while w < ics.num_windows {
            for i in 0..ics.max_sfb {
                pb.put(1, cpe.ms_mask[w * 16 + i] as u32);
            }
            w += ics.group_len[w] as usize;
        }
    }
}

/// adjust_frame_information: max_sfb, grouped zero flags, ms_mode.
fn adjust_frame_information(cpe: &mut ChannelElement, chans: usize) {
    for ch in 0..chans {
        let sce = &mut cpe.ch[ch];
        let ics = &mut sce.ics;
        let mut maxsfb = 0;
        sce.num_pulse = 0;
        let mut w = 0;
        while w < ics.num_windows {
            let mut cmaxsfb = ics.num_swb;
            while cmaxsfb > 0 && sce.zeroes[w * 16 + cmaxsfb - 1] != 0 {
                cmaxsfb -= 1;
            }
            maxsfb = maxsfb.max(cmaxsfb);
            w += ics.group_len[w] as usize;
        }
        ics.max_sfb = maxsfb;
        let mut w = 0;
        while w < ics.num_windows {
            for g in 0..ics.max_sfb {
                let mut z = 1;
                for w2 in w..w + ics.group_len[w] as usize {
                    if sce.zeroes[w2 * 16 + g] == 0 {
                        z = 0;
                        break;
                    }
                }
                sce.zeroes[w * 16 + g] = z;
            }
            w += ics.group_len[w] as usize;
        }
    }
    if chans > 1 && cpe.common_window {
        let m = cpe.ch[0].ics.max_sfb.max(cpe.ch[1].ics.max_sfb);
        cpe.ch[0].ics.max_sfb = m;
        cpe.ch[1].ics.max_sfb = m;
        let nw = cpe.ch[0].ics.num_windows;
        let mut msc = 0;
        for w in (0..nw * 16).step_by(16) {
            for i in 0..m {
                if cpe.ms_mask[w + i] != 0 {
                    msc += 1;
                }
            }
        }
        cpe.ms_mode = if msc == 0 || m == 0 {
            0
        } else if msc < m * nw {
            1
        } else {
            2
        };
    }
}

/// encode_scale_factors.
fn encode_scale_factors(pb: &mut BitWriter, sce: &Sce) {
    let mut off_sf = sce.sf_idx[0];
    let mut off_pns = sce.sf_idx[0] - NOISE_OFFSET;
    let mut off_is = 0;
    let mut noise_flag = 1;
    let mut w = 0;
    while w < sce.ics.num_windows {
        for i in 0..sce.ics.max_sfb {
            let b = w * 16 + i;
            if sce.zeroes[b] != 0 {
                continue;
            }
            let mut diff;
            if sce.band_type[b] == NOISE_BT {
                diff = sce.sf_idx[b] - off_pns;
                off_pns = sce.sf_idx[b];
                let first = noise_flag > 0;
                noise_flag -= 1;
                if first {
                    pb.put(NOISE_PRE_BITS, (diff + NOISE_PRE) as u32);
                    continue;
                }
            } else if sce.band_type[b] == INTENSITY_BT || sce.band_type[b] == INTENSITY_BT2 {
                diff = sce.sf_idx[b] - off_is;
                off_is = sce.sf_idx[b];
            } else {
                diff = sce.sf_idx[b] - off_sf;
                off_sf = sce.sf_idx[b];
            }
            diff += SCALE_DIFF_ZERO;
            assert!((0..=120).contains(&diff), "AAC: scalefactor delta out of range");
            pb.put(tables::SCALEFACTOR_BITS[diff as usize] as u32, tables::SCALEFACTOR_CODE[diff as usize]);
        }
        w += sce.ics.group_len[w] as usize;
    }
}

/// encode_individual_channel.
fn encode_individual_channel(s: &mut Ctx, sce: &mut Sce, common_window: bool) {
    s.pb.put(8, sce.sf_idx[0] as u32);
    if !common_window {
        put_ics_info(&mut s.pb, &sce.ics);
    }
    // encode_band_info
    coder::set_special_band_scalefactors(sce);
    let mut w = 0;
    while w < sce.ics.num_windows {
        let gl = sce.ics.group_len[w] as usize;
        coder::codebook_trellis_rate(&mut s.pb, &mut s.scoefs, sce, w, gl);
        w += gl;
    }
    encode_scale_factors(&mut s.pb, sce);
    // pulses: none
    s.pb.put(1, (sce.num_pulse != 0) as u32);
    s.pb.put(1, sce.tns.present as u32);
    tns::encode_tns_info(&mut s.pb, sce);
    s.pb.put(1, 0); // gain control
    // encode_spectral_coeffs
    let mut w = 0;
    while w < sce.ics.num_windows {
        let gl = sce.ics.group_len[w] as usize;
        let mut start = 0;
        for i in 0..sce.ics.max_sfb {
            let size = sce.ics.swb_sizes[i] as usize;
            if sce.zeroes[w * 16 + i] != 0 {
                start += size;
                continue;
            }
            for w2 in w..w + gl {
                let off = start + w2 * 128;
                coder::quantize_and_encode_band(
                    &mut s.pb,
                    &sce.coeffs[off..off + size],
                    size,
                    sce.sf_idx[w * 16 + i],
                    sce.band_type[w * 16 + i] as usize,
                    s.lambda,
                    sce.ics.window_clipping[w] != 0,
                );
            }
            start += size;
        }
        w += gl;
    }
}
