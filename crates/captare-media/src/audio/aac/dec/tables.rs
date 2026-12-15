//! Decoder tables: the codebook symbol tables and values, scalefactor gains, the cube-root
//! table, windows, prediction / LTP / TNS constants, channel layouts, and the VLC readers.
//!
//! Follows FFmpeg n9.1 libavcodec/aactab.c (codebook_vector*_idx / _vals, aac_tableinit's
//! ff_aac_pow2sf_tab, ff_aac_pred_sfb_max, ff_ltp_coef, ff_tns_tmp2_map), libavcodec/aac/
//! aacdec_tab.c (ff_tags_per_config, ff_aac_channel_layout_map, ff_aac_channel_map,
//! init_base_tables), libavcodec/cbrt_tablegen.h + cbrt_tablegen_common.c (ff_cbrt_tab),
//! libavcodec/kbdwin.c and libavcodec/sinewin_tablegen.h (windows, via the encoder's
//! `mdct` module), libavcodec/aac/aacdec_float.c (cce_scale, the 960 / 120 windows) and
//! libavcodec/aactab.c / aactab.h for 960-sample frames (ff_aac_num_swb_960,
//! ff_swb_offset_960, ff_swb_offset_120, ff_aac_num_swb_120 = ff_aac_num_swb_128).
//! Rust port of FFmpeg (LGPL-2.1-or-later), see NOTICE.

use std::sync::OnceLock;

use super::super::mdct::{kbd_window, sine_window};
use super::super::tables::{SCALEFACTOR_BITS, SCALEFACTOR_CODE, SPECTRAL_BITS, SPECTRAL_CODES};
use super::bits::Vlc;

/// Raw data block element types.
pub(super) const TYPE_SCE: u8 = 0;
pub(super) const TYPE_CPE: u8 = 1;
pub(super) const TYPE_CCE: u8 = 2;
pub(super) const TYPE_LFE: u8 = 3;
pub(super) const TYPE_DSE: u8 = 4;
pub(super) const TYPE_PCE: u8 = 5;
pub(super) const TYPE_FIL: u8 = 6;
pub(super) const TYPE_END: u8 = 7;

/// `enum ChannelPosition`.
pub(super) const AAC_CHANNEL_OFF: u8 = 0;
pub(super) const AAC_CHANNEL_FRONT: u8 = 1;
pub(super) const AAC_CHANNEL_SIDE: u8 = 2;
pub(super) const AAC_CHANNEL_BACK: u8 = 3;
pub(super) const AAC_CHANNEL_LFE: u8 = 4;
pub(super) const AAC_CHANNEL_CC: u8 = 5;

/// `enum AVChannel` values used by the AAC channel map.
const FL: i16 = 0;
const FR: i16 = 1;
const FC: i16 = 2;
const LFE: i16 = 3;
const BL: i16 = 4;
const BR: i16 = 5;
const FLC: i16 = 6;
const FRC: i16 = 7;
const BC: i16 = 8;
const SL: i16 = 9;
const SR: i16 = 10;
const TC: i16 = 11;
const TFL: i16 = 12;
const TFC: i16 = 13;
const TFR: i16 = 14;
const TBL: i16 = 15;
const TBC: i16 = 16;
const TBR: i16 = 17;
const LFE2: i16 = 35;
const TSL: i16 = 36;
const TSR: i16 = 37;
const BFC: i16 = 38;
const BFL: i16 = 39;
const BFR: i16 = 40;
pub(super) const CHAN_NONE: i16 = -1;
pub(super) const CHAN_UNUSED: i16 = 0x200;
const NO: i16 = CHAN_NONE;
const UN: i16 = CHAN_UNUSED;

/// `AV_CH_FRONT_CENTER`, `AV_CH_LAYOUT_STEREO`, `AV_CH_LAYOUT_22POINT2`.
pub(super) const CH_FRONT_CENTER: u64 = 1 << FC;
pub(super) const CH_LAYOUT_STEREO: u64 = (1 << FL) | (1 << FR);
pub(super) const CH_LAYOUT_22POINT2: u64 = (1 << FL)
    | (1 << FR)
    | (1 << FC)
    | (1 << LFE)
    | (1 << BL)
    | (1 << BR)
    | (1 << SL)
    | (1 << SR)
    | (1 << TFL)
    | (1 << TFR)
    | (1 << TBL)
    | (1 << TBR)
    | (1 << FLC)
    | (1 << FRC)
    | (1 << TSL)
    | (1 << TSR)
    | (1 << BC)
    | (1 << LFE2)
    | (1 << TFC)
    | (1 << TC)
    | (1 << TBC)
    | (1 << BFC)
    | (1 << BFL)
    | (1 << BFR);

/// `ff_tags_per_config`.
pub(super) const TAGS_PER_CONFIG: [i8; 16] = [0, 1, 1, 2, 3, 3, 4, 5, 0, 0, 0, 5, 5, 16, 5, 0];

const S: u8 = TYPE_SCE;
const C: u8 = TYPE_CPE;
const L: u8 = TYPE_LFE;
const F: u8 = AAC_CHANNEL_FRONT;
const D: u8 = AAC_CHANNEL_SIDE;
const B: u8 = AAC_CHANNEL_BACK;
const E: u8 = AAC_CHANNEL_LFE;
const Z: [u8; 3] = [0, 0, 0];

/// `ff_aac_channel_layout_map`.
pub(super) const CHANNEL_LAYOUT_MAP: [[[u8; 3]; 16]; 16] = [
    [[S, 0, F], Z, Z, Z, Z, Z, Z, Z, Z, Z, Z, Z, Z, Z, Z, Z],
    [[C, 0, F], Z, Z, Z, Z, Z, Z, Z, Z, Z, Z, Z, Z, Z, Z, Z],
    [[S, 0, F], [C, 0, F], Z, Z, Z, Z, Z, Z, Z, Z, Z, Z, Z, Z, Z, Z],
    [[S, 0, F], [C, 0, F], [S, 1, B], Z, Z, Z, Z, Z, Z, Z, Z, Z, Z, Z, Z, Z],
    [[S, 0, F], [C, 0, F], [C, 1, B], Z, Z, Z, Z, Z, Z, Z, Z, Z, Z, Z, Z, Z],
    [[S, 0, F], [C, 0, F], [C, 1, B], [L, 0, E], Z, Z, Z, Z, Z, Z, Z, Z, Z, Z, Z, Z],
    [[S, 0, F], [C, 0, F], [C, 1, F], [C, 2, B], [L, 0, E], Z, Z, Z, Z, Z, Z, Z, Z, Z, Z, Z],
    [Z; 16],
    [Z; 16],
    [Z; 16],
    [[S, 0, F], [C, 0, F], [C, 1, B], [S, 1, B], [L, 0, E], Z, Z, Z, Z, Z, Z, Z, Z, Z, Z, Z],
    [[S, 0, F], [C, 0, F], [C, 1, B], [C, 2, B], [L, 0, E], Z, Z, Z, Z, Z, Z, Z, Z, Z, Z, Z],
    [
        [S, 0, F],
        [C, 0, F],
        [C, 1, F],
        [C, 2, B],
        [C, 3, B],
        [S, 1, B],
        [L, 0, E],
        [L, 1, E],
        [S, 2, F],
        [C, 4, F],
        [C, 5, D],
        [S, 3, D],
        [C, 6, B],
        [S, 4, B],
        [S, 5, F],
        [C, 7, F],
    ],
    [[S, 0, F], [C, 0, F], [C, 1, B], [L, 0, E], [C, 2, F], Z, Z, Z, Z, Z, Z, Z, Z, Z, Z, Z],
    [Z; 16],
    [Z; 16],
];

/// `ff_aac_channel_map[layer][position - 1]`.
pub(super) const CHANNEL_MAP: [[[i16; 6]; 4]; 3] = [
    [[FC, FLC, FRC, FL, FR, NO], [UN, SL, SR, NO, NO, NO], [UN, SL, SR, BL, BR, BC], [LFE, LFE2, NO, NO, NO, NO]],
    [[TFC, NO, NO, TFL, TFR, NO], [UN, TSL, TSR, NO, NO, TC], [UN, NO, NO, TBL, TBR, TBC], [NO, NO, NO, NO, NO, NO]],
    [[BFC, NO, NO, BFL, BFR, NO], [NO; 6], [NO; 6], [NO; 6]],
];

/// `ff_aac_pred_sfb_max`.
pub(super) const PRED_SFB_MAX: [u8; 13] = [33, 33, 38, 40, 40, 40, 41, 41, 37, 37, 37, 34, 34];

/// `ff_ltp_coef` (float values from double literals, as C converts them).
const LTP_COEF: [f64; 8] = [0.570829, 0.696616, 0.813004, 0.911304, 0.984900, 1.067894, 1.194601, 1.369533];

/// `ff_tns_tmp2_map` (index 2 * coef_compress + coef_res).
const TNS_TMP2_MAP_1_3: [f64; 4] = [0.00000000, -0.43388373, 0.64278758, 0.34202015];
const TNS_TMP2_MAP_0_3: [f64; 8] = [0.00000000, -0.43388373, -0.78183150, -0.97492790, 0.98480773, 0.86602539, 0.64278758, 0.34202015];
const TNS_TMP2_MAP_1_4: [f64; 8] = [0.00000000, -0.20791170, -0.40673664, -0.58778524, 0.67369562, 0.52643216, 0.36124167, 0.18374951];
const TNS_TMP2_MAP_0_4: [f64; 16] = [
    0.00000000, -0.20791170, -0.40673664, -0.58778524, -0.74314481, -0.86602539, -0.95105654, -0.99452192, 0.99573416, 0.96182561,
    0.89516330, 0.79801720, 0.67369562, 0.52643216, 0.36124167, 0.18374951,
];

/// `cce_scale` (aacdec_float.c): 2^(1/8), 2^(1/4), sqrt(2), 2 as floats.
const CCE_SCALE: [f64; 4] = [1.09050773266525765921, 1.18920711500272106672, std::f64::consts::SQRT_2, 2.0];

/// `exp2_lut` of `aac_tableinit`: 2^(i/16).
const EXP2_LUT: [f64; 16] = [
    1.00000000000000000000,
    1.04427378242741384032,
    1.09050773266525765921,
    1.13878863475669165370,
    1.18920711500272106672,
    1.24185781207348404859,
    1.29683955465100966593,
    1.35425554693689272830,
    std::f64::consts::SQRT_2,
    1.47682614593949931139,
    1.54221082540794082361,
    1.61049033194925430818,
    1.68179283050742908606,
    1.75625216037329948311,
    1.83400808640934246349,
    1.91520656139714729387,
];

/// `ff_aac_num_swb_960`.
pub(super) const NUM_SWB_960: [u8; 13] = [40, 40, 46, 49, 49, 49, 46, 46, 42, 42, 42, 40, 40];

/// `ff_aac_num_swb_120` (aactab.h defines it as `ff_aac_num_swb_128`).
pub(super) const NUM_SWB_120: [u8; 13] = [12, 12, 12, 14, 14, 14, 15, 15, 15, 15, 15, 15, 15];

#[rustfmt::skip]
const SWB_OFFSET_960_96: [u16; 41] = [
    0,   4,   8,   12,  16,  20,  24,  28,  32,  36,
    40,  44,  48,  52,  56,  64,  72,  80,  88,  96,
    108, 120, 132, 144, 156, 172, 188, 212, 240, 276,
    320, 384, 448, 512, 576, 640, 704, 768, 832, 896,
    960,
];

#[rustfmt::skip]
const SWB_OFFSET_960_64: [u16; 47] = [
    0,   4,   8,   12,  16,  20,  24,  28,  32,  36,
    40,  44,  48,  52,  56,  64,  72,  80,  88,  100,
    112, 124, 140, 156, 172, 192, 216, 240, 268, 304,
    344, 384, 424, 464, 504, 544, 584, 624, 664, 704,
    744, 784, 824, 864, 904, 944, 960,
];

#[rustfmt::skip]
const SWB_OFFSET_960_48: [u16; 50] = [
    0,   4,   8,   12,  16,  20,  24,  28,  32,  36,
    40,  48,  56,  64,  72,  80,  88,  96,  108, 120,
    132, 144, 160, 176, 196, 216, 240, 264, 292, 320,
    352, 384, 416, 448, 480, 512, 544, 576, 608, 640,
    672, 704, 736, 768, 800, 832, 864, 896, 928, 960,
];

#[rustfmt::skip]
const SWB_OFFSET_960_24: [u16; 47] = [
    0,   4,   8,   12,  16,  20,  24,  28,  32,  36,
    40,  44,  52,  60,  68,  76,  84,  92,  100, 108,
    116, 124, 136, 148, 160, 172, 188, 204, 220, 240,
    260, 284, 308, 336, 364, 396, 432, 468, 508, 552,
    600, 652, 704, 768, 832, 896, 960,
];

#[rustfmt::skip]
const SWB_OFFSET_960_16: [u16; 43] = [
    0,   8,   16,  24,  32,  40,  48,  56,  64,  72,
    80,  88,  100, 112, 124, 136, 148, 160, 172, 184,
    196, 212, 228, 244, 260, 280, 300, 320, 344, 368,
    396, 424, 456, 492, 532, 572, 616, 664, 716, 772,
    832, 896, 960,
];

#[rustfmt::skip]
const SWB_OFFSET_960_8: [u16; 41] = [
    0,   12,  24,  36,  48,  60,  72,  84,  96,  108,
    120, 132, 144, 156, 172, 188, 204, 220, 236, 252,
    268, 288, 308, 328, 348, 372, 396, 420, 448, 476,
    508, 544, 580, 620, 664, 712, 764, 820, 880, 944,
    960,
];

/// `ff_swb_offset_960` (32 kHz uses the 48 kHz table).
pub(super) const SWB_OFFSET_960: [&[u16]; 13] = [
    &SWB_OFFSET_960_96, &SWB_OFFSET_960_96, &SWB_OFFSET_960_64,
    &SWB_OFFSET_960_48, &SWB_OFFSET_960_48, &SWB_OFFSET_960_48,
    &SWB_OFFSET_960_24, &SWB_OFFSET_960_24, &SWB_OFFSET_960_16,
    &SWB_OFFSET_960_16, &SWB_OFFSET_960_16, &SWB_OFFSET_960_8,
    &SWB_OFFSET_960_8,
];

const SWB_OFFSET_120_96: [u16; 13] = [0, 4, 8, 12, 16, 20, 24, 32, 40, 48, 64, 92, 120];
const SWB_OFFSET_120_48: [u16; 15] = [0, 4, 8, 12, 16, 20, 28, 36, 44, 56, 68, 80, 96, 112, 120];
const SWB_OFFSET_120_24: [u16; 16] = [0, 4, 8, 12, 16, 20, 24, 28, 36, 44, 52, 64, 76, 92, 108, 120];
const SWB_OFFSET_120_16: [u16; 16] = [0, 4, 8, 12, 16, 20, 24, 28, 32, 40, 48, 60, 72, 88, 108, 120];
const SWB_OFFSET_120_8: [u16; 16] = [0, 4, 8, 12, 16, 20, 24, 28, 36, 44, 52, 60, 72, 88, 108, 120];

/// `ff_swb_offset_120` (64 kHz uses the 96 kHz table, as in FFmpeg).
pub(super) const SWB_OFFSET_120: [&[u16]; 13] = [
    &SWB_OFFSET_120_96, &SWB_OFFSET_120_96, &SWB_OFFSET_120_96,
    &SWB_OFFSET_120_48, &SWB_OFFSET_120_48, &SWB_OFFSET_120_48,
    &SWB_OFFSET_120_24, &SWB_OFFSET_120_24, &SWB_OFFSET_120_16,
    &SWB_OFFSET_120_16, &SWB_OFFSET_120_16, &SWB_OFFSET_120_8,
    &SWB_OFFSET_120_8,
];

pub(super) struct Tables {
    /// `ff_aac_pow2sf_tab`.
    pub pow2sf: [f32; 428],
    /// `ff_cbrt_tab`: float bit patterns of n^(4/3).
    pub cbrt: Vec<u32>,
    pub kbd_long_1024: Vec<f32>,
    pub kbd_short_128: Vec<f32>,
    pub sine_1024: Vec<f32>,
    pub sine_128: Vec<f32>,
    /// `aac_kbd_long_960`, `aac_kbd_short_120`, `sine_960`, `sine_120` (aacdec_float.c).
    pub kbd_long_960: Vec<f32>,
    pub kbd_short_120: Vec<f32>,
    pub sine_960: Vec<f32>,
    pub sine_120: Vec<f32>,
    pub ltp_coef: [f32; 8],
    pub tns_tmp2_map: [Vec<f32>; 4],
    pub cce_scale: [f32; 4],
    /// `ff_aac_codebook_vector_vals[cb - 1]`.
    pub vector_vals: [Vec<f32>; 11],
    /// `ff_vlc_spectral`.
    pub vlc_spectral: Vec<Vlc>,
    /// `ff_vlc_scalefactors`.
    pub vlc_sf: Vlc,
}

static TABLES: OnceLock<Tables> = OnceLock::new();

pub(super) fn tables() -> &'static Tables {
    TABLES.get_or_init(build)
}

/// `aac_tableinit`: ff_aac_pow2sf_tab[i] = 2^((i - 200) / 4) without pow().
fn pow2sf() -> [f32; 428] {
    let exp2 = EXP2_LUT.map(|v| v as f32);
    let mut tab = [0.0f32; 428];
    let mut t1: f32 = 8.8817841970012523233890533447265625e-16f64 as f32; // 2^(-50)
    let mut t1_inc_prev = 0;
    for (i, v) in tab.iter_mut().enumerate() {
        let t1_inc_cur = 4 * (i % 4);
        if t1_inc_cur < t1_inc_prev {
            t1 *= 2.0;
        }
        *v = t1 * exp2[t1_inc_cur];
        t1_inc_prev = t1_inc_cur;
    }
    tab
}

const LUT_SIZE: usize = 1 << 13;
const TMP_LUT_SIZE: usize = LUT_SIZE / 2;

/// `ff_cbrt_dbl_tableinit` then `ff_cbrt_tableinit` (float).
fn cbrt_tab() -> Vec<u32> {
    let mut tmp = vec![1.0f64; TMP_LUT_SIZE];
    // non-squarefree numbers: sqrt(LUT_SIZE) = 90, idx 44 is 89
    for idx in 1..45 {
        if tmp[idx] == 1.0 {
            let i = 2 * idx + 1;
            let cbrt_val = i as f64 * (i as f64).cbrt();
            let mut k = i;
            while k < LUT_SIZE {
                let mut idx2 = k >> 1;
                while idx2 < TMP_LUT_SIZE {
                    tmp[idx2] *= cbrt_val;
                    idx2 += k;
                }
                k *= i;
            }
        }
    }
    for idx in 45..TMP_LUT_SIZE {
        if tmp[idx] == 1.0 {
            let i = 2 * idx + 1;
            let cbrt_val = i as f64 * (i as f64).cbrt();
            let mut idx2 = idx;
            while idx2 < TMP_LUT_SIZE {
                tmp[idx2] *= cbrt_val;
                idx2 += i;
            }
        }
    }
    let mut tab = vec![0u32; LUT_SIZE];
    let cbrt_2 = 2.0 * 2.0f64.cbrt();
    for idx in (0..TMP_LUT_SIZE).rev() {
        let mut cbrt_val = tmp[idx];
        let mut i = 2 * idx + 1;
        while i < LUT_SIZE {
            tab[i] = (cbrt_val as f32).to_bits();
            cbrt_val *= cbrt_2;
            i *= 2;
        }
    }
    tab[0] = 0.0f32.to_bits();
    tab
}

fn build() -> Tables {
    let f = |v: &[f64]| v.iter().map(|&x| x as f32).collect::<Vec<f32>>();
    let vals0 = f(&CODEBOOK_VECTOR0_VALS);
    let vals4 = f(&CODEBOOK_VECTOR4_VALS);
    let vals10 = f(&CODEBOOK_VECTOR10_VALS);
    let idx: [&[u16]; 11] = [
        &CODEBOOK_VECTOR02_IDX,
        &CODEBOOK_VECTOR02_IDX,
        &CODEBOOK_VECTOR02_IDX,
        &CODEBOOK_VECTOR02_IDX,
        &CODEBOOK_VECTOR4_IDX,
        &CODEBOOK_VECTOR4_IDX,
        &CODEBOOK_VECTOR6_IDX,
        &CODEBOOK_VECTOR6_IDX,
        &CODEBOOK_VECTOR8_IDX,
        &CODEBOOK_VECTOR8_IDX,
        &CODEBOOK_VECTOR10_IDX,
    ];
    let vlc_spectral = (0..11)
        .map(|i| {
            let codes: Vec<u32> = SPECTRAL_CODES[i].iter().map(|&c| c as u32).collect();
            Vlc::new(&codes, SPECTRAL_BITS[i], idx[i])
        })
        .collect();
    let sf_syms: Vec<u16> = (0..121).collect();
    Tables {
        pow2sf: pow2sf(),
        cbrt: cbrt_tab(),
        kbd_long_1024: kbd_window(4.0, 1024),
        kbd_short_128: kbd_window(6.0, 128),
        sine_1024: sine_window(1024),
        sine_128: sine_window(128),
        kbd_long_960: kbd_window(4.0, 960),
        kbd_short_120: kbd_window(6.0, 120),
        sine_960: sine_window(960),
        sine_120: sine_window(120),
        ltp_coef: LTP_COEF.map(|v| v as f32),
        tns_tmp2_map: [f(&TNS_TMP2_MAP_0_3), f(&TNS_TMP2_MAP_0_4), f(&TNS_TMP2_MAP_1_3), f(&TNS_TMP2_MAP_1_4)],
        cce_scale: CCE_SCALE.map(|v| v as f32),
        vector_vals: [
            vals0.clone(),
            vals0,
            vals10.clone(),
            vals10.clone(),
            vals4.clone(),
            vals4,
            vals10.clone(),
            vals10.clone(),
            vals10.clone(),
            vals10.clone(),
            vals10,
        ],
        vlc_spectral,
        vlc_sf: Vlc::new(&SCALEFACTOR_CODE, &SCALEFACTOR_BITS, &sf_syms),
    }
}

pub(super) static CODEBOOK_VECTOR02_IDX: [u16; 81] = [
    0x0000, 0x8140, 0x8180, 0x4110, 0xc250, 0xc290, 0x4120, 0xc260, 0xc2a0, 0x2104, 0xa244, 0xa284,
    0x6214, 0xe354, 0xe394, 0x6224, 0xe364, 0xe3a4, 0x2108, 0xa248, 0xa288, 0x6218, 0xe358, 0xe398,
    0x6228, 0xe368, 0xe3a8, 0x1101, 0x9241, 0x9281, 0x5211, 0xd351, 0xd391, 0x5221, 0xd361, 0xd3a1,
    0x3205, 0xb345, 0xb385, 0x7315, 0xf455, 0xf495, 0x7325, 0xf465, 0xf4a5, 0x3209, 0xb349, 0xb389,
    0x7319, 0xf459, 0xf499, 0x7329, 0xf469, 0xf4a9, 0x1102, 0x9242, 0x9282, 0x5212, 0xd352, 0xd392,
    0x5222, 0xd362, 0xd3a2, 0x3206, 0xb346, 0xb386, 0x7316, 0xf456, 0xf496, 0x7326, 0xf466, 0xf4a6,
    0x320a, 0xb34a, 0xb38a, 0x731a, 0xf45a, 0xf49a, 0x732a, 0xf46a, 0xf4aa,
];

pub(super) static CODEBOOK_VECTOR4_IDX: [u16; 81] = [
    0x0000, 0x0010, 0x0020, 0x0030, 0x0040, 0x0050, 0x0060, 0x0070, 0x0080, 0x0001, 0x0011, 0x0021,
    0x0031, 0x0041, 0x0051, 0x0061, 0x0071, 0x0081, 0x0002, 0x0012, 0x0022, 0x0032, 0x0042, 0x0052,
    0x0062, 0x0072, 0x0082, 0x0003, 0x0013, 0x0023, 0x0033, 0x0043, 0x0053, 0x0063, 0x0073, 0x0083,
    0x0004, 0x0014, 0x0024, 0x0034, 0x0044, 0x0054, 0x0064, 0x0074, 0x0084, 0x0005, 0x0015, 0x0025,
    0x0035, 0x0045, 0x0055, 0x0065, 0x0075, 0x0085, 0x0006, 0x0016, 0x0026, 0x0036, 0x0046, 0x0056,
    0x0066, 0x0076, 0x0086, 0x0007, 0x0017, 0x0027, 0x0037, 0x0047, 0x0057, 0x0067, 0x0077, 0x0087,
    0x0008, 0x0018, 0x0028, 0x0038, 0x0048, 0x0058, 0x0068, 0x0078, 0x0088,
];

pub(super) static CODEBOOK_VECTOR6_IDX: [u16; 64] = [
    0x0000, 0x0110, 0x0120, 0x0130, 0x0140, 0x0150, 0x0160, 0x0170, 0x1101, 0x0211, 0x0221, 0x0231,
    0x0241, 0x0251, 0x0261, 0x0271, 0x1102, 0x0212, 0x0222, 0x0232, 0x0242, 0x0252, 0x0262, 0x0272,
    0x1103, 0x0213, 0x0223, 0x0233, 0x0243, 0x0253, 0x0263, 0x0273, 0x1104, 0x0214, 0x0224, 0x0234,
    0x0244, 0x0254, 0x0264, 0x0274, 0x1105, 0x0215, 0x0225, 0x0235, 0x0245, 0x0255, 0x0265, 0x0275,
    0x1106, 0x0216, 0x0226, 0x0236, 0x0246, 0x0256, 0x0266, 0x0276, 0x1107, 0x0217, 0x0227, 0x0237,
    0x0247, 0x0257, 0x0267, 0x0277,
];

pub(super) static CODEBOOK_VECTOR8_IDX: [u16; 169] = [
    0x0000, 0x0110, 0x0120, 0x0130, 0x0140, 0x0150, 0x0160, 0x0170, 0x0180, 0x0190, 0x01a0, 0x01b0,
    0x01c0, 0x1101, 0x0211, 0x0221, 0x0231, 0x0241, 0x0251, 0x0261, 0x0271, 0x0281, 0x0291, 0x02a1,
    0x02b1, 0x02c1, 0x1102, 0x0212, 0x0222, 0x0232, 0x0242, 0x0252, 0x0262, 0x0272, 0x0282, 0x0292,
    0x02a2, 0x02b2, 0x02c2, 0x1103, 0x0213, 0x0223, 0x0233, 0x0243, 0x0253, 0x0263, 0x0273, 0x0283,
    0x0293, 0x02a3, 0x02b3, 0x02c3, 0x1104, 0x0214, 0x0224, 0x0234, 0x0244, 0x0254, 0x0264, 0x0274,
    0x0284, 0x0294, 0x02a4, 0x02b4, 0x02c4, 0x1105, 0x0215, 0x0225, 0x0235, 0x0245, 0x0255, 0x0265,
    0x0275, 0x0285, 0x0295, 0x02a5, 0x02b5, 0x02c5, 0x1106, 0x0216, 0x0226, 0x0236, 0x0246, 0x0256,
    0x0266, 0x0276, 0x0286, 0x0296, 0x02a6, 0x02b6, 0x02c6, 0x1107, 0x0217, 0x0227, 0x0237, 0x0247,
    0x0257, 0x0267, 0x0277, 0x0287, 0x0297, 0x02a7, 0x02b7, 0x02c7, 0x1108, 0x0218, 0x0228, 0x0238,
    0x0248, 0x0258, 0x0268, 0x0278, 0x0288, 0x0298, 0x02a8, 0x02b8, 0x02c8, 0x1109, 0x0219, 0x0229,
    0x0239, 0x0249, 0x0259, 0x0269, 0x0279, 0x0289, 0x0299, 0x02a9, 0x02b9, 0x02c9, 0x110a, 0x021a,
    0x022a, 0x023a, 0x024a, 0x025a, 0x026a, 0x027a, 0x028a, 0x029a, 0x02aa, 0x02ba, 0x02ca, 0x110b,
    0x021b, 0x022b, 0x023b, 0x024b, 0x025b, 0x026b, 0x027b, 0x028b, 0x029b, 0x02ab, 0x02bb, 0x02cb,
    0x110c, 0x021c, 0x022c, 0x023c, 0x024c, 0x025c, 0x026c, 0x027c, 0x028c, 0x029c, 0x02ac, 0x02bc,
    0x02cc,
];

pub(super) static CODEBOOK_VECTOR10_IDX: [u16; 289] = [
    0x0000, 0x1010, 0x1020, 0x1030, 0x1040, 0x1050, 0x1060, 0x1070, 0x1080, 0x1090, 0x10a0, 0x10b0,
    0x10c0, 0x10d0, 0x10e0, 0x10f0, 0x1200, 0x1001, 0x2011, 0x2021, 0x2031, 0x2041, 0x2051, 0x2061,
    0x2071, 0x2081, 0x2091, 0x20a1, 0x20b1, 0x20c1, 0x20d1, 0x20e1, 0x20f1, 0x2201, 0x1002, 0x2012,
    0x2022, 0x2032, 0x2042, 0x2052, 0x2062, 0x2072, 0x2082, 0x2092, 0x20a2, 0x20b2, 0x20c2, 0x20d2,
    0x20e2, 0x20f2, 0x2202, 0x1003, 0x2013, 0x2023, 0x2033, 0x2043, 0x2053, 0x2063, 0x2073, 0x2083,
    0x2093, 0x20a3, 0x20b3, 0x20c3, 0x20d3, 0x20e3, 0x20f3, 0x2203, 0x1004, 0x2014, 0x2024, 0x2034,
    0x2044, 0x2054, 0x2064, 0x2074, 0x2084, 0x2094, 0x20a4, 0x20b4, 0x20c4, 0x20d4, 0x20e4, 0x20f4,
    0x2204, 0x1005, 0x2015, 0x2025, 0x2035, 0x2045, 0x2055, 0x2065, 0x2075, 0x2085, 0x2095, 0x20a5,
    0x20b5, 0x20c5, 0x20d5, 0x20e5, 0x20f5, 0x2205, 0x1006, 0x2016, 0x2026, 0x2036, 0x2046, 0x2056,
    0x2066, 0x2076, 0x2086, 0x2096, 0x20a6, 0x20b6, 0x20c6, 0x20d6, 0x20e6, 0x20f6, 0x2206, 0x1007,
    0x2017, 0x2027, 0x2037, 0x2047, 0x2057, 0x2067, 0x2077, 0x2087, 0x2097, 0x20a7, 0x20b7, 0x20c7,
    0x20d7, 0x20e7, 0x20f7, 0x2207, 0x1008, 0x2018, 0x2028, 0x2038, 0x2048, 0x2058, 0x2068, 0x2078,
    0x2088, 0x2098, 0x20a8, 0x20b8, 0x20c8, 0x20d8, 0x20e8, 0x20f8, 0x2208, 0x1009, 0x2019, 0x2029,
    0x2039, 0x2049, 0x2059, 0x2069, 0x2079, 0x2089, 0x2099, 0x20a9, 0x20b9, 0x20c9, 0x20d9, 0x20e9,
    0x20f9, 0x2209, 0x100a, 0x201a, 0x202a, 0x203a, 0x204a, 0x205a, 0x206a, 0x207a, 0x208a, 0x209a,
    0x20aa, 0x20ba, 0x20ca, 0x20da, 0x20ea, 0x20fa, 0x220a, 0x100b, 0x201b, 0x202b, 0x203b, 0x204b,
    0x205b, 0x206b, 0x207b, 0x208b, 0x209b, 0x20ab, 0x20bb, 0x20cb, 0x20db, 0x20eb, 0x20fb, 0x220b,
    0x100c, 0x201c, 0x202c, 0x203c, 0x204c, 0x205c, 0x206c, 0x207c, 0x208c, 0x209c, 0x20ac, 0x20bc,
    0x20cc, 0x20dc, 0x20ec, 0x20fc, 0x220c, 0x100d, 0x201d, 0x202d, 0x203d, 0x204d, 0x205d, 0x206d,
    0x207d, 0x208d, 0x209d, 0x20ad, 0x20bd, 0x20cd, 0x20dd, 0x20ed, 0x20fd, 0x220d, 0x100e, 0x201e,
    0x202e, 0x203e, 0x204e, 0x205e, 0x206e, 0x207e, 0x208e, 0x209e, 0x20ae, 0x20be, 0x20ce, 0x20de,
    0x20ee, 0x20fe, 0x220e, 0x100f, 0x201f, 0x202f, 0x203f, 0x204f, 0x205f, 0x206f, 0x207f, 0x208f,
    0x209f, 0x20af, 0x20bf, 0x20cf, 0x20df, 0x20ef, 0x20ff, 0x220f, 0x1100, 0x2110, 0x2120, 0x2130,
    0x2140, 0x2150, 0x2160, 0x2170, 0x2180, 0x2190, 0x21a0, 0x21b0, 0x21c0, 0x21d0, 0x21e0, 0x21f0,
    0x2300,
];

pub(super) static CODEBOOK_VECTOR0_VALS: [f64; 3] = [
    -1.0000000f64, 0.0000000f64, 1.0000000f64,
];

pub(super) static CODEBOOK_VECTOR4_VALS: [f64; 9] = [
    -6.3496042f64, -4.3267487f64, -2.5198421f64, -1.0000000f64,
    0.0000000f64, 1.0000000f64, 2.5198421f64, 4.3267487f64,
    6.3496042f64,
];

pub(super) static CODEBOOK_VECTOR10_VALS: [f64; 16] = [
    0.0000000f64, 1.0000000f64, 2.5198421f64, 4.3267487f64,
    6.3496042f64, 8.5498797f64, 10.9027236f64, 13.3905183f64,
    16.0000000f64, 18.7207544f64, 21.5443469f64, 24.4637810f64,
    27.4731418f64, 30.5673509f64, 33.7419917f64, 36.9931811f64,
];
