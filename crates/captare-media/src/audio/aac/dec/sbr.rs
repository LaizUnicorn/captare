//! Spectral Band Replication (HE-AAC), FFmpeg's float SBR decoder: the SBR header and data
//! (time grid, delta coding, inverse filtering modes, envelopes, noise floors, harmonics and
//! the PS extension), the frequency band tables, dequantisation, the 32-band analysis and
//! 64-band (or downsampled 32-band) synthesis QMF banks on libavutil's 64-point MDCT, HF
//! generation and HF adjustment, for 1024- and 960-sample frames (16 or 15 time slots).
//!
//! FFmpeg's AAC decoder reaches SBR through four calls in `AACDecProc`
//! (libavcodec/aac/aacdec.h), mirrored here:
//!
//! - `sbr_ctx_alloc_init`: [`SbrContext::new`]. FFmpeg makes one with every channel element;
//!   the decoder here makes it when the element first needs it (its first SBR payload or
//!   `sbr_apply`), which starts from the same state, and drops it with the element.
//! - `sbr_decode_extension` in `decode_extension_payload`: [`decode_extension`].
//! - `sbr_apply` in `spectral_to_sample` when `m4ac.sbr > 0`: [`apply`].
//! - `sbr_ctx_close`: dropping the [`SbrContext`].
//!
//! Follows FFmpeg n9.1 libavcodec/aacsbr.c (exp2fi, make_bands, sbr_dequant,
//! sbr_hf_inverse_filter, sbr_chirp, sbr_gain_calc, sbr_hf_assemble),
//! libavcodec/aacsbr_template.c (sbr_turnoff, ff_aac_sbr_ctx_alloc_init, sbr_make_f_tablelim,
//! read_sbr_header, check_n_master, sbr_make_f_master, sbr_hf_calc_npatches,
//! sbr_make_f_derived, read_sbr_grid, copy_sbr_grid, read_sbr_dtdf, read_sbr_invf,
//! read_sbr_envelope, read_sbr_noise, read_sbr_extension, read_sbr_single_channel_element,
//! read_sbr_channel_pair_element, read_sbr_data, sbr_reset, ff_aac_sbr_decode_extension,
//! sbr_qmf_analysis, sbr_qmf_synthesis, sbr_lf_gen, sbr_hf_gen, sbr_x_gen, sbr_mapping,
//! sbr_env_estimate, ff_aac_sbr_apply), libavcodec/sbrdsp.c and sbrdsp_template.c (the C
//! versions of sum64x5, sum_square, neg_odd_64, qmf_pre_shuffle, qmf_post_shuffle,
//! qmf_deint_neg, qmf_deint_bfly, autocorrelate, hf_gen, hf_g_filt, hf_apply_noise_0..3),
//! libavutil/float_dsp.c (vector_fmul, vector_fmul_add, vector_fmul_reverse) and
//! libavcodec/aac/aacdec_tab.c (the SBR VLCs). The USAC paths are not ported.
//! Rust port of FFmpeg (LGPL-2.1-or-later), see NOTICE.

use std::sync::OnceLock;

use super::M4ac;
use super::bits::{Bits, Vlc};
use super::ps::PsContext;
use super::sbr_tables::{NOISE_TABLE, QMF_WINDOW_DS, QMF_WINDOW_US, SBR_HUFFMAN, SBR_HUFFMAN_NB_CODES, SBR_OFFSET, SBR_VLC_OFFSETS};
use super::tables::{TYPE_CCE, TYPE_CPE, TYPE_SCE};
use super::tx::Mdct;

const SBR_SYNTHESIS_BUF_SIZE: usize = (1280 - 128) * 2;
const ENVELOPE_ADJUSTMENT_OFFSET: usize = 2;
const NOISE_FLOOR_OFFSET: i32 = 6;

/// `bs_frame_class`.
const FIXFIX: u32 = 0;
const FIXVAR: u32 = 1;
const VARFIX: u32 = 2;

const EXTENSION_ID_PS: u32 = 2;

/// The SBR VLC tables (aacsbr.h).
const T_HUFFMAN_ENV_1_5DB: usize = 0;
const F_HUFFMAN_ENV_1_5DB: usize = 1;
const T_HUFFMAN_ENV_BAL_1_5DB: usize = 2;
const F_HUFFMAN_ENV_BAL_1_5DB: usize = 3;
const T_HUFFMAN_ENV_3_0DB: usize = 4;
const F_HUFFMAN_ENV_3_0DB: usize = 5;
const T_HUFFMAN_ENV_BAL_3_0DB: usize = 6;
const F_HUFFMAN_ENV_BAL_3_0DB: usize = 7;
const T_HUFFMAN_NOISE_3_0DB: usize = 8;
const T_HUFFMAN_NOISE_BAL_3_0DB: usize = 9;

/// ceil(log2(index + 1)).
const CEIL_LOG2: [u32; 6] = [0, 1, 2, 2, 3, 3];

/// The spectrum parameters `sbr_turnoff` sets (`memset(-1)`): they differ from every header.
const SPECTRUM_RESET: SpectrumParameters = SpectrumParameters { bs_start_freq: 255, bs_stop_freq: 255, bs_xover_band: 255, bs_freq_scale: 255, bs_alter_scale: 255, bs_noise_bands: 255 };

/// `init_sbr_tables`: `ff_aac_sbr_vlc`.
fn sbr_vlc() -> &'static [Vlc; 10] {
    static V: OnceLock<[Vlc; 10]> = OnceLock::new();
    V.get_or_init(|| {
        let mut start = 0;
        std::array::from_fn(|i| {
            let n = SBR_HUFFMAN_NB_CODES[i];
            let v = Vlc::from_lengths(&SBR_HUFFMAN[start..start + n], SBR_VLC_OFFSETS[i]);
            start += n;
            v
        })
    })
}

/// `FFMIN` of floats: `a > b ? b : a`.
#[inline]
pub(super) fn ffmin(a: f32, b: f32) -> f32 {
    if a > b { b } else { a }
}

/// `FFMAX` of floats: `a > b ? a : b`.
#[inline]
pub(super) fn ffmax(a: f32, b: f32) -> f32 {
    if a > b { a } else { b }
}

/// `lrintf` (round half to even, the default rounding mode).
#[inline]
fn lrintf(x: f32) -> i32 {
    x.round_ties_even() as i32
}

/// `exp2fi`: 2^x for integer x, correctly rounded.
fn exp2fi(x: i32) -> f32 {
    if (-126..=128).contains(&x) {
        // normal range; 128 gives the all-ones exponent with a zero mantissa: infinity
        f32::from_bits(((x + 127) as u32) << 23)
    } else if x > 128 {
        f32::INFINITY
    } else if x > -150 {
        // subnormal numbers
        f32::from_bits(1 << (x + 149))
    } else {
        // negligibly small
        0.0
    }
}

/// Sets every value of a nested float array to zero.
fn zero<const A: usize, const B: usize>(x: &mut [[f32; A]; B]) {
    for r in x.iter_mut() {
        r.fill(0.0);
    }
}

/// `SpectrumParameters`: a change resets the frequency tables.
#[derive(Clone, Copy, PartialEq, Eq)]
struct SpectrumParameters {
    bs_start_freq: u8,
    bs_stop_freq: u8,
    bs_xover_band: u8,
    bs_freq_scale: u8,
    bs_alter_scale: u8,
    bs_noise_bands: u8,
}

/// `SBRData`: the state of one channel.
struct SbrData {
    bs_frame_class: u32,
    bs_add_harmonic_flag: bool,
    bs_num_env: usize,
    bs_freq_res: [u8; 9],
    bs_num_noise: usize,
    bs_df_env: [u8; 9],
    bs_df_noise: [u8; 2],
    bs_invf_mode: [[u8; 5]; 2],
    bs_add_harmonic: [u8; 48],
    bs_amp_res: u32,
    synthesis_filterbank_samples: Box<[f32; SBR_SYNTHESIS_BUF_SIZE]>,
    analysis_filterbank_samples: Box<[f32; 1312]>,
    synthesis_filterbank_samples_offset: usize,
    /// l_APrev and l_A.
    e_a: [i32; 2],
    /// Chirp factors.
    bw_array: [f32; 5],
    /// QMF values of the original signal.
    w: Box<[[[[f32; 2]; 32]; 32]; 2]>,
    /// QMF output of the HF adjustor.
    ypos: usize,
    y: Box<[[[[f32; 2]; 64]; 38]; 2]>,
    g_temp: Box<[[f32; 48]; 42]>,
    q_temp: Box<[[f32; 48]; 42]>,
    s_indexmapped: [[u8; 48]; 9],
    env_facs_q: [[u8; 48]; 9],
    env_facs: [[f32; 48]; 9],
    noise_facs_q: [[u8; 5]; 3],
    noise_facs: [[f32; 5]; 3],
    t_env: [u8; 9],
    t_env_num_env_old: u8,
    t_q: [u8; 3],
    f_indexnoise: u32,
    f_indexsine: u32,
}

impl SbrData {
    fn new() -> SbrData {
        SbrData {
            bs_frame_class: 0,
            bs_add_harmonic_flag: false,
            bs_num_env: 0,
            bs_freq_res: [0; 9],
            bs_num_noise: 0,
            bs_df_env: [0; 9],
            bs_df_noise: [0; 2],
            bs_invf_mode: [[0; 5]; 2],
            bs_add_harmonic: [0; 48],
            bs_amp_res: 0,
            synthesis_filterbank_samples: Box::new([0.0; SBR_SYNTHESIS_BUF_SIZE]),
            analysis_filterbank_samples: Box::new([0.0; 1312]),
            synthesis_filterbank_samples_offset: SBR_SYNTHESIS_BUF_SIZE - (1280 - 128),
            e_a: [0; 2],
            bw_array: [0.0; 5],
            w: Box::new([[[[0.0; 2]; 32]; 32]; 2]),
            ypos: 0,
            y: Box::new([[[[0.0; 2]; 64]; 38]; 2]),
            g_temp: Box::new([[0.0; 48]; 42]),
            q_temp: Box::new([[0.0; 48]; 42]),
            s_indexmapped: [[0; 48]; 9],
            env_facs_q: [[0; 48]; 9],
            env_facs: [[0.0; 48]; 9],
            noise_facs_q: [[0; 5]; 3],
            noise_facs: [[0.0; 5]; 3],
            t_env: [0; 9],
            t_env_num_env_old: 0,
            t_q: [0; 3],
            f_indexnoise: 0,
            f_indexsine: 0,
        }
    }
}

/// `SpectralBandReplication` of one channel element.
pub(super) struct SbrContext {
    sample_rate: i32,
    start: bool,
    ready_for_dequant: bool,
    id_aac: u8,
    reset: bool,
    spectrum_params: SpectrumParameters,
    bs_amp_res_header: u32,
    bs_limiter_bands: u32,
    bs_limiter_gains: u32,
    bs_interpol_freq: u32,
    bs_smoothing_mode: u32,
    bs_coupling: u32,
    /// k0, k1, k2.
    k: [i32; 3],
    /// kx' and kx: the first QMF subband SBR uses (previous frame, current frame).
    kx: [i32; 2],
    /// M' and M: the number of QMF subbands SBR uses.
    m: [i32; 2],
    kx_and_m_pushed: bool,
    n_master: i32,
    data: [SbrData; 2],
    ps: PsContext,
    /// N_Low and N_High.
    n: [i32; 2],
    n_q: i32,
    n_lim: i32,
    f_master: [u16; 49],
    f_tablelow: [u16; 25],
    f_tablehigh: [u16; 49],
    f_tablenoise: [u16; 6],
    f_tablelim: [u16; 30],
    num_patches: i32,
    patch_num_subbands: [u8; 6],
    patch_start_subband: [u8; 6],
    x_low: Box<[[[f32; 2]; 40]; 32]>,
    x_high: Box<[[[f32; 2]; 40]; 64]>,
    x: Box<[[[[f32; 64]; 38]; 2]; 2]>,
    alpha0: [[f32; 2]; 64],
    alpha1: [[f32; 2]; 64],
    e_origmapped: [[f32; 48]; 8],
    q_mapped: [[f32; 48]; 8],
    s_mapped: [[u8; 48]; 8],
    e_curr: [[f32; 48]; 8],
    q_m: [[f32; 48]; 8],
    s_m: [[f32; 48]; 8],
    gain: [[f32; 48]; 8],
    qmf_filter_scratch: [f32; 320],
    mdct_ana: Mdct,
    mdct: Mdct,
}

impl SbrContext {
    /// `ff_aac_sbr_ctx_alloc_init` for an element of type `id_aac`.
    pub(super) fn new(id_aac: u8) -> Box<SbrContext> {
        let mut sbr = Box::new(SbrContext {
            sample_rate: 0,
            start: false,
            ready_for_dequant: false,
            id_aac,
            reset: false,
            spectrum_params: SpectrumParameters { bs_start_freq: 0, bs_stop_freq: 0, bs_xover_band: 0, bs_freq_scale: 0, bs_alter_scale: 0, bs_noise_bands: 0 },
            bs_amp_res_header: 0,
            bs_limiter_bands: 0,
            bs_limiter_gains: 0,
            bs_interpol_freq: 0,
            bs_smoothing_mode: 0,
            bs_coupling: 0,
            k: [0; 3],
            kx: [0; 2],
            m: [0; 2],
            kx_and_m_pushed: false,
            n_master: 0,
            data: [SbrData::new(), SbrData::new()],
            ps: PsContext::new(),
            n: [0; 2],
            n_q: 0,
            n_lim: 0,
            f_master: [0; 49],
            f_tablelow: [0; 25],
            f_tablehigh: [0; 49],
            f_tablenoise: [0; 6],
            f_tablelim: [0; 30],
            num_patches: 0,
            patch_num_subbands: [0; 6],
            patch_start_subband: [0; 6],
            x_low: Box::new([[[0.0; 2]; 40]; 32]),
            x_high: Box::new([[[0.0; 2]; 40]; 64]),
            x: Box::new([[[[0.0; 64]; 38]; 2]; 2]),
            alpha0: [[0.0; 2]; 64],
            alpha1: [[0.0; 2]; 64],
            e_origmapped: [[0.0; 48]; 8],
            q_mapped: [[0.0; 48]; 8],
            s_mapped: [[0; 48]; 8],
            e_curr: [[0.0; 48]; 8],
            q_m: [[0.0; 48]; 8],
            s_m: [[0.0; 48]; 8],
            gain: [[0.0; 48]; 8],
            qmf_filter_scratch: [0.0; 320],
            // SBR requires samples to be scaled to +/-32768.0 to work correctly: the analysis
            // scales up from +/-1.0, the synthesis back down
            mdct_ana: Mdct::new(64, true, (-2.0f64 * 32768.0) as f32),
            mdct: Mdct::new(64, true, (1.0f64 / (64.0 * 32768.0)) as f32),
        });
        sbr.kx[0] = sbr.kx[1];
        sbr.turnoff();
        sbr
    }

    /// `sbr_turnoff`: pure upsampling mode.
    fn turnoff(&mut self) {
        self.start = false;
        self.ready_for_dequant = false;
        // Init defaults used in pure upsampling mode (typo in spec, kx' inits to 32)
        self.kx[1] = 32;
        self.m[1] = 0;
        // Reset values for first SBR header
        self.data[0].e_a[1] = -1;
        self.data[1].e_a[1] = -1;
        self.spectrum_params = SPECTRUM_RESET;
    }

    /// `sbr_make_f_tablelim`: the limiter frequency band table (14496-3 sp04 p198).
    fn make_f_tablelim(&mut self) {
        if self.bs_limiter_bands > 0 {
            const BANDS_WARPED: [f32; 3] = [
                1.32715174233856803909, // 2^(0.49/1.2)
                1.18509277094158210129, // 2^(0.49/2)
                1.11987160404675912501, // 2^(0.49/3)
            ];
            let lim_bands_per_octave_warped = BANDS_WARPED[self.bs_limiter_bands as usize - 1];
            let np = self.num_patches.clamp(0, 6) as usize;
            let mut patch_borders = [0i16; 7];
            patch_borders[0] = self.kx[1] as i16;
            for k in 1..=np {
                patch_borders[k] = patch_borders[k - 1].wrapping_add(self.patch_num_subbands[k - 1] as i16);
            }
            let n0 = self.n[0].clamp(0, 24) as usize;
            self.f_tablelim[..n0 + 1].copy_from_slice(&self.f_tablelow[..n0 + 1]);
            if np > 1 {
                for (d, &s) in self.f_tablelim[n0 + 1..n0 + np].iter_mut().zip(&patch_borders[1..np]) {
                    *d = s as u16;
                }
            }
            // AV_QSORT of the uint16 entries with an int16 comparison
            let count = (np + n0).min(30);
            self.f_tablelim[..count].sort_unstable_by_key(|&v| v as i16);
            let in_table = |needle: i16| patch_borders[..=np].contains(&needle);
            self.n_lim = self.n[0] + self.num_patches - 1;
            let (mut out, mut inp) = (0usize, 1usize);
            while (out as i32) < self.n_lim && inp < 30 && out < 29 {
                let (iv, ov) = (self.f_tablelim[inp], self.f_tablelim[out]);
                if iv as f32 >= ov as f32 * lim_bands_per_octave_warped {
                    out += 1;
                    self.f_tablelim[out] = iv;
                    inp += 1;
                } else if iv == ov || !in_table(iv as i16) {
                    inp += 1;
                    self.n_lim -= 1;
                } else if !in_table(ov as i16) {
                    self.f_tablelim[out] = iv;
                    inp += 1;
                    self.n_lim -= 1;
                } else {
                    out += 1;
                    self.f_tablelim[out] = iv;
                    inp += 1;
                }
            }
        } else {
            self.f_tablelim[0] = self.f_tablelow[0];
            self.f_tablelim[1] = self.f_tablelow[self.n[0].clamp(0, 24) as usize];
            self.n_lim = 1;
        }
    }

    /// `read_sbr_header`: the bits read.
    fn read_header(&mut self, gb: &mut Bits) -> usize {
        let cnt = gb.count();
        let old_bs_limiter_bands = self.bs_limiter_bands;
        self.start = true;
        self.ready_for_dequant = false;
        // Save last spectrum parameters variables to compare to new ones
        let old_spectrum_params = self.spectrum_params;
        self.bs_amp_res_header = gb.get1();
        self.spectrum_params.bs_start_freq = gb.get(4) as u8;
        self.spectrum_params.bs_stop_freq = gb.get(4) as u8;
        self.spectrum_params.bs_xover_band = gb.get(3) as u8;
        gb.skip(2); // bs_reserved
        let bs_header_extra_1 = gb.get1() != 0;
        let bs_header_extra_2 = gb.get1() != 0;
        if bs_header_extra_1 {
            self.spectrum_params.bs_freq_scale = gb.get(2) as u8;
            self.spectrum_params.bs_alter_scale = gb.get1() as u8;
            self.spectrum_params.bs_noise_bands = gb.get(2) as u8;
        } else {
            self.spectrum_params.bs_freq_scale = 2;
            self.spectrum_params.bs_alter_scale = 1;
            self.spectrum_params.bs_noise_bands = 2;
        }
        // Check if spectrum parameters changed
        if old_spectrum_params != self.spectrum_params {
            self.reset = true;
        }
        if bs_header_extra_2 {
            self.bs_limiter_bands = gb.get(2);
            self.bs_limiter_gains = gb.get(2);
            self.bs_interpol_freq = gb.get1();
            self.bs_smoothing_mode = gb.get1();
        } else {
            self.bs_limiter_bands = 2;
            self.bs_limiter_gains = 2;
            self.bs_interpol_freq = 1;
            self.bs_smoothing_mode = 1;
        }
        if self.bs_limiter_bands != old_bs_limiter_bands && !self.reset {
            self.make_f_tablelim();
        }
        gb.count() - cnt
    }

    /// `sbr_make_f_master`: the master frequency band table (14496-3 sp04 p194).
    fn make_f_master(&mut self) -> Result<(), ()> {
        let spectrum = self.spectrum_params;
        let sbr_offset = match self.sample_rate {
            16000 => &SBR_OFFSET[0],
            22050 => &SBR_OFFSET[1],
            24000 => &SBR_OFFSET[2],
            32000 => &SBR_OFFSET[3],
            44100 | 48000 | 64000 => &SBR_OFFSET[4],
            88200 | 96000 | 128000 | 176400 | 192000 => &SBR_OFFSET[5],
            // "Unsupported sample rate for SBR"
            _ => return Err(()),
        };
        let sr = self.sample_rate as u32;
        let temp: u32 = if sr < 32000 {
            3000
        } else if sr < 64000 {
            4000
        } else {
            5000
        };
        let start_min = ((temp << 7) + (sr >> 1)) / sr;
        let stop_min = ((temp << 8) + (sr >> 1)) / sr;
        self.k[0] = start_min as i32 + sbr_offset[spectrum.bs_start_freq as usize & 15] as i32;
        if spectrum.bs_stop_freq < 14 {
            self.k[2] = stop_min as i32;
            let mut stop_dk = [0i16; 13];
            make_bands(&mut stop_dk, stop_min as i32, 64, 13);
            stop_dk.sort_unstable();
            for &d in &stop_dk[..spectrum.bs_stop_freq as usize] {
                self.k[2] += d as i32;
            }
        } else if spectrum.bs_stop_freq == 14 {
            self.k[2] = 2 * self.k[0];
        } else if spectrum.bs_stop_freq == 15 {
            self.k[2] = 3 * self.k[0];
        } else {
            // "Invalid bs_stop_freq"
            return Err(());
        }
        self.k[2] = self.k[2].min(64);
        // Requirements (14496-3 sp04 p205)
        let max_qmf_subbands: u32 = if sr <= 32000 {
            48
        } else if sr == 44100 {
            35
        } else {
            32
        };
        // compared as unsigned: k2 < k0 fails too
        if (self.k[2] - self.k[0]) as u32 > max_qmf_subbands {
            // "Invalid bitstream, too many QMF subbands"
            return Err(());
        }
        let xover = self.spectrum_params.bs_xover_band as i32;
        // check_n_master: "Invalid n_master" / "crossover band index beyond array bounds"
        let check_n_master = |n_master: i32| if n_master <= 0 || xover >= n_master { Err(()) } else { Ok(()) };
        if spectrum.bs_freq_scale == 0 {
            let dk = spectrum.bs_alter_scale as i32 + 1;
            self.n_master = ((self.k[2] - self.k[0] + (dk & 2)) >> dk) << 1;
            check_n_master(self.n_master)?;
            // n_master <= 48: k2 - k0 <= 48
            let nm = self.n_master.min(48) as usize;
            for k in 1..=nm {
                self.f_master[k] = dk as u16;
            }
            let k2diff = self.k[2] - self.k[0] - self.n_master * dk;
            if k2diff < 0 {
                self.f_master[1] = self.f_master[1].wrapping_sub(1);
                self.f_master[2] = self.f_master[2].wrapping_sub((k2diff < -1) as u16);
            } else if k2diff != 0 {
                self.f_master[nm] = self.f_master[nm].wrapping_add(1);
            }
            self.f_master[0] = self.k[0] as u16;
            for k in 1..=nm {
                self.f_master[k] = self.f_master[k].wrapping_add(self.f_master[k - 1]);
            }
        } else {
            let half_bands = 7 - spectrum.bs_freq_scale as i32; // bs_freq_scale = {1,2,3}
            let two_regions = 49 * self.k[2] > 110 * self.k[0];
            self.k[1] = if two_regions { 2 * self.k[0] } else { self.k[2] };
            let num_bands_0 = lrintf(half_bands as f32 * (self.k[1] as f32 / self.k[0] as f32).log2()) * 2;
            // Requirements (14496-3 sp04 p205); above 48 the tables would overflow, which
            // valid k0 and k1 cannot give
            if num_bands_0 <= 0 || num_bands_0 > 48 {
                // "Invalid num_bands_0"
                return Err(());
            }
            let nb0 = num_bands_0 as usize;
            let mut vk0 = [0i16; 49];
            make_bands(&mut vk0[1..], self.k[0], self.k[1], num_bands_0);
            vk0[1..=nb0].sort_unstable();
            let vdk0_max = vk0[nb0] as i32;
            vk0[0] = self.k[0] as i16;
            for k in 1..=nb0 {
                if vk0[k] <= 0 {
                    // "Invalid vDk0"
                    return Err(());
                }
                vk0[k] = vk0[k].wrapping_add(vk0[k - 1]);
            }
            if two_regions {
                // bs_alter_scale = {0,1}
                let invwarp: f32 = if spectrum.bs_alter_scale != 0 { 0.76923076923076923077 } else { 1.0 };
                let num_bands_1 = lrintf(half_bands as f32 * invwarp * (self.k[2] as f32 / self.k[1] as f32).log2()) * 2;
                // FFmpeg has no check here; 0 or more than the tables hold is out of its
                // arrays, so such streams are refused
                if num_bands_1 <= 0 || nb0 as i32 + num_bands_1 > 48 {
                    return Err(());
                }
                let nb1 = num_bands_1 as usize;
                let mut vk1 = [0i16; 49];
                make_bands(&mut vk1[1..], self.k[1], self.k[2], num_bands_1);
                let vdk1_min = vk1[1..=nb1].iter().copied().min().unwrap_or(0) as i32;
                if vdk1_min < vdk0_max {
                    vk1[1..=nb1].sort_unstable();
                    let change = (vdk0_max - vk1[1] as i32).min((vk1[nb1] as i32 - vk1[1] as i32) >> 1);
                    vk1[1] = (vk1[1] as i32 + change) as i16;
                    vk1[nb1] = (vk1[nb1] as i32 - change) as i16;
                }
                vk1[1..=nb1].sort_unstable();
                vk1[0] = self.k[1] as i16;
                for k in 1..=nb1 {
                    if vk1[k] <= 0 {
                        // "Invalid vDk1"
                        return Err(());
                    }
                    vk1[k] = vk1[k].wrapping_add(vk1[k - 1]);
                }
                self.n_master = num_bands_0 + num_bands_1;
                check_n_master(self.n_master)?;
                for (d, &s) in self.f_master[..=nb0].iter_mut().zip(&vk0[..=nb0]) {
                    *d = s as u16;
                }
                for (d, &s) in self.f_master[nb0 + 1..nb0 + 1 + nb1].iter_mut().zip(&vk1[1..=nb1]) {
                    *d = s as u16;
                }
            } else {
                self.n_master = num_bands_0;
                check_n_master(self.n_master)?;
                for (d, &s) in self.f_master[..=nb0].iter_mut().zip(&vk0[..=nb0]) {
                    *d = s as u16;
                }
            }
        }
        Ok(())
    }

    /// `sbr_hf_calc_npatches`: patch construction (14496-3 sp04 p216 fig. 4.46).
    fn hf_calc_npatches(&mut self) -> Result<(), ()> {
        let (mut last_k, mut last_msb) = (-1i32, -1i32);
        let mut sb = 0i32;
        let mut msb = self.k[0];
        let mut usb = self.kx[1];
        let goal_sb = ((1000 << 11) + (self.sample_rate >> 1)) / self.sample_rate;
        let fm = |s: &Self, i: i32| s.f_master[i.clamp(0, 48) as usize] as i32;
        self.num_patches = 0;
        let mut k: i32;
        if goal_sb < self.kx[1] + self.m[1] {
            k = 0;
            while k < 48 && fm(self, k) < goal_sb {
                k += 1;
            }
        } else {
            k = self.n_master;
        }
        loop {
            let mut odd = 0;
            if k == last_k && msb == last_msb {
                // "patch construction failed"
                return Err(());
            }
            last_k = k;
            last_msb = msb;
            let mut i = k;
            while i == k || sb > self.k[0] - 1 + msb - odd {
                if i < 0 {
                    // past f_master[0]: no table gives this
                    return Err(());
                }
                sb = fm(self, i);
                odd = (sb + self.k[0]) & 1;
                i -= 1;
            }
            // Requirements (14496-3 sp04 p205) sets the maximum number of patches to 5. After
            // this check the final number of patches can still be six which is illegal however
            // the Coding Technologies decoder check stream has a final count of 6 patches
            if self.num_patches > 5 {
                // "Too many patches"
                return Err(());
            }
            let np = self.num_patches as usize;
            self.patch_num_subbands[np] = (sb - usb).max(0) as u8;
            self.patch_start_subband[np] = (self.k[0] - odd - self.patch_num_subbands[np] as i32) as u8;
            if self.patch_num_subbands[np] > 0 {
                usb = sb;
                msb = sb;
                self.num_patches += 1;
            } else {
                msb = self.kx[1];
            }
            if fm(self, k) - sb < 3 {
                k = self.n_master;
            }
            if sb == self.kx[1] + self.m[1] {
                break;
            }
        }
        if self.num_patches > 1 && self.patch_num_subbands[self.num_patches as usize - 1] < 3 {
            self.num_patches -= 1;
        }
        Ok(())
    }

    /// `sbr_make_f_derived`: the derived frequency band tables (14496-3 sp04 p197).
    fn make_f_derived(&mut self) -> Result<(), ()> {
        let xover = self.spectrum_params.bs_xover_band as usize;
        self.n[1] = self.n_master - xover as i32;
        self.n[0] = (self.n[1] + 1) >> 1;
        // n_master <= 48 and xover < n_master
        let n1 = self.n[1].clamp(0, 48) as usize;
        self.f_tablehigh[..=n1].copy_from_slice(&self.f_master[xover..=xover + n1]);
        self.m[1] = self.f_tablehigh[n1] as i32 - self.f_tablehigh[0] as i32;
        self.kx[1] = self.f_tablehigh[0] as i32;
        // Requirements (14496-3 sp04 p205)
        if self.kx[1] + self.m[1] > 64 {
            // "Stop frequency border too high"
            return Err(());
        }
        if self.kx[1] > 32 {
            // "Start frequency border too high"
            return Err(());
        }
        self.f_tablelow[0] = self.f_tablehigh[0];
        let temp = (self.n[1] & 1) as usize;
        for k in 1..=self.n[0].clamp(0, 24) as usize {
            self.f_tablelow[k] = self.f_tablehigh[2 * k - temp];
        }
        // 0 <= bs_noise_bands <= 3
        self.n_q = lrintf(self.spectrum_params.bs_noise_bands as f32 * (self.k[2] as f32 / self.kx[1] as f32).log2()).max(1);
        if self.n_q > 5 {
            // "Too many noise floor scale factors"
            self.n_q = 1;
            return Err(());
        }
        self.f_tablenoise[0] = self.f_tablelow[0];
        let mut temp = 0i32;
        for k in 1..=self.n_q {
            temp += (self.n[0] - temp) / (self.n_q + 1 - k);
            self.f_tablenoise[k as usize] = self.f_tablelow[temp.clamp(0, 24) as usize];
        }
        self.hf_calc_npatches()?;
        self.make_f_tablelim();
        self.data[0].f_indexnoise = 0;
        self.data[1].f_indexnoise = 0;
        Ok(())
    }

    /// `sbr_reset`: rebuilds the frequency tables; pure upsampling if they are invalid.
    fn sbr_reset(&mut self) {
        if self.make_f_master().is_err() || self.make_f_derived().is_err() {
            // "SBR reset failed. Switching SBR to pure upsampling mode."
            self.turnoff();
        }
    }

    /// `read_sbr_grid`.
    fn read_grid(&mut self, gb: &mut Bits, ch: usize, num_time_slots: u8) -> Result<(), ()> {
        let d = &mut self.data[ch];
        let mut bs_pointer = 0i32;
        let mut abs_bord_trail = num_time_slots;
        let bs_num_env_old = d.bs_num_env;
        d.bs_freq_res[0] = d.bs_freq_res[d.bs_num_env];
        d.bs_amp_res = self.bs_amp_res_header;
        d.t_env_num_env_old = d.t_env[bs_num_env_old];
        let bs_frame_class = gb.get(2);
        match bs_frame_class {
            FIXFIX => {
                let bs_num_env = 1usize << gb.get(2);
                if bs_num_env > 5 {
                    // "Invalid bitstream, too many SBR envelopes in FIXFIX type SBR frame"
                    return Err(());
                }
                d.bs_num_env = bs_num_env;
                let num_rel_lead = bs_num_env - 1;
                if bs_num_env == 1 {
                    d.bs_amp_res = 0;
                }
                d.t_env[0] = 0;
                d.t_env[bs_num_env] = abs_bord_trail;
                abs_bord_trail = ((abs_bord_trail as usize + (bs_num_env >> 1)) / bs_num_env) as u8;
                for i in 0..num_rel_lead {
                    d.t_env[i + 1] = d.t_env[i].wrapping_add(abs_bord_trail);
                }
                d.bs_freq_res[1] = gb.get1() as u8;
                for i in 1..bs_num_env {
                    d.bs_freq_res[i + 1] = d.bs_freq_res[1];
                }
            }
            FIXVAR => {
                abs_bord_trail += gb.get(2) as u8;
                let num_rel_trail = gb.get(2) as usize;
                let n = num_rel_trail + 1;
                d.bs_num_env = n;
                d.t_env[0] = 0;
                d.t_env[n] = abs_bord_trail;
                for i in 0..num_rel_trail {
                    d.t_env[n - 1 - i] = d.t_env[n - i].wrapping_sub(2 * gb.get(2) as u8).wrapping_sub(2);
                }
                bs_pointer = gb.get(CEIL_LOG2[n]) as i32;
                for i in 0..n {
                    d.bs_freq_res[n - i] = gb.get1() as u8;
                }
            }
            VARFIX => {
                d.t_env[0] = gb.get(2) as u8;
                let num_rel_lead = gb.get(2) as usize;
                let n = num_rel_lead + 1;
                d.bs_num_env = n;
                d.t_env[n] = abs_bord_trail;
                for i in 0..num_rel_lead {
                    d.t_env[i + 1] = d.t_env[i].wrapping_add(2 * gb.get(2) as u8).wrapping_add(2);
                }
                bs_pointer = gb.get(CEIL_LOG2[n]) as i32;
                for i in 0..n {
                    d.bs_freq_res[1 + i] = gb.get1() as u8;
                }
            }
            _ => {
                // VARVAR
                d.t_env[0] = gb.get(2) as u8;
                abs_bord_trail += gb.get(2) as u8;
                let num_rel_lead = gb.get(2) as usize;
                let num_rel_trail = gb.get(2) as usize;
                let n = num_rel_lead + num_rel_trail + 1;
                if n > 5 {
                    // "Invalid bitstream, too many SBR envelopes in VARVAR type SBR frame"
                    return Err(());
                }
                d.bs_num_env = n;
                d.t_env[n] = abs_bord_trail;
                for i in 0..num_rel_lead {
                    d.t_env[i + 1] = d.t_env[i].wrapping_add(2 * gb.get(2) as u8).wrapping_add(2);
                }
                for i in 0..num_rel_trail {
                    d.t_env[n - 1 - i] = d.t_env[n - i].wrapping_sub(2 * gb.get(2) as u8).wrapping_sub(2);
                }
                bs_pointer = gb.get(CEIL_LOG2[n]) as i32;
                for i in 0..n {
                    d.bs_freq_res[1 + i] = gb.get1() as u8;
                }
            }
        }
        d.bs_frame_class = bs_frame_class;
        let n = d.bs_num_env;
        if bs_pointer > n as i32 + 1 {
            // "Invalid bitstream, bs_pointer points to a middle noise border outside the time
            // borders table"
            return Err(());
        }
        for i in 1..=n {
            if d.t_env[i - 1] >= d.t_env[i] {
                // "Not strictly monotone time borders"
                return Err(());
            }
        }
        d.bs_num_noise = (n > 1) as usize + 1;
        d.t_q[0] = d.t_env[0];
        d.t_q[d.bs_num_noise] = d.t_env[n];
        if d.bs_num_noise > 1 {
            let idx = if d.bs_frame_class == FIXFIX {
                n >> 1
            } else if d.bs_frame_class & 1 != 0 {
                // FIXVAR or VARVAR
                n - (bs_pointer - 1).max(1) as usize
            } else if bs_pointer == 0 {
                // VARFIX
                1
            } else if bs_pointer == 1 {
                n - 1
            } else {
                bs_pointer as usize - 1
            };
            d.t_q[1] = d.t_env[idx];
        }
        // l_APrev; e_a[1] is compared with the unsigned bs_num_env_old
        d.e_a[0] = -((d.e_a[1] as i64 != bs_num_env_old as i64) as i32);
        d.e_a[1] = -1;
        if d.bs_frame_class & 1 != 0 && bs_pointer != 0 {
            // FIXVAR or VARVAR and bs_pointer != 0
            d.e_a[1] = n as i32 + 1 - bs_pointer;
        } else if d.bs_frame_class == VARFIX && bs_pointer > 1 {
            d.e_a[1] = bs_pointer - 1;
        }
        Ok(())
    }

    /// `copy_sbr_grid` from channel 0 to channel 1.
    fn copy_grid(&mut self) {
        let [src, dst] = &mut self.data;
        // These variables are saved from the previous frame rather than copied
        dst.bs_freq_res[0] = dst.bs_freq_res[dst.bs_num_env];
        dst.t_env_num_env_old = dst.t_env[dst.bs_num_env];
        dst.e_a[0] = -((dst.e_a[1] as i64 != dst.bs_num_env as i64) as i32);
        // These variables are read from the bitstream and therefore copied
        dst.bs_freq_res[1..].copy_from_slice(&src.bs_freq_res[1..]);
        dst.t_env = src.t_env;
        dst.t_q = src.t_q;
        dst.bs_num_env = src.bs_num_env;
        dst.bs_amp_res = src.bs_amp_res;
        dst.bs_num_noise = src.bs_num_noise;
        dst.bs_frame_class = src.bs_frame_class;
        dst.e_a[1] = src.e_a[1];
    }

    /// `read_sbr_dtdf`: how envelope and noise floor data are delta coded.
    fn read_dtdf(&mut self, gb: &mut Bits, ch: usize) {
        let d = &mut self.data[ch];
        for i in 0..d.bs_num_env {
            d.bs_df_env[i] = gb.get1() as u8;
        }
        for i in 0..d.bs_num_noise {
            d.bs_df_noise[i] = gb.get1() as u8;
        }
    }

    /// `read_sbr_invf`: inverse filtering data.
    fn read_invf(&mut self, gb: &mut Bits, ch: usize) {
        let n_q = self.n_q.clamp(0, 5) as usize;
        let d = &mut self.data[ch];
        d.bs_invf_mode[1] = d.bs_invf_mode[0];
        for i in 0..n_q {
            d.bs_invf_mode[0][i] = gb.get(2) as u8;
        }
    }

    /// `read_sbr_envelope`.
    fn read_envelope(&mut self, gb: &mut Bits, ch: usize) -> Result<(), ()> {
        let vlc = sbr_vlc();
        let coupled = self.bs_coupling != 0 && ch != 0;
        let delta = (ch == 1 && self.bs_coupling == 1) as i32 + 1;
        let odd = (self.n[1] & 1) as usize;
        let n = [self.n[0].clamp(0, 48) as usize, self.n[1].clamp(0, 48) as usize];
        let d = &mut self.data[ch];
        let (bits, t_huff, f_huff) = match (coupled, d.bs_amp_res != 0) {
            (true, true) => (5, &vlc[T_HUFFMAN_ENV_BAL_3_0DB], &vlc[F_HUFFMAN_ENV_BAL_3_0DB]),
            (true, false) => (6, &vlc[T_HUFFMAN_ENV_BAL_1_5DB], &vlc[F_HUFFMAN_ENV_BAL_1_5DB]),
            (false, true) => (6, &vlc[T_HUFFMAN_ENV_3_0DB], &vlc[F_HUFFMAN_ENV_3_0DB]),
            (false, false) => (7, &vlc[T_HUFFMAN_ENV_1_5DB], &vlc[F_HUFFMAN_ENV_1_5DB]),
        };
        // stored as uint8_t, then checked against 127
        let step = |prev: u8, code: i32| (prev as i32 + delta * code) as u8;
        for i in 0..d.bs_num_env {
            let res = d.bs_freq_res[i + 1];
            let nb = n[res as usize & 1];
            if d.bs_df_env[i] != 0 {
                // bs_freq_res[0] == bs_freq_res[bs_num_env] from prev frame
                for j in 0..nb {
                    let k = if res == d.bs_freq_res[i] {
                        j
                    } else if res != 0 {
                        // find k such that f_tablelow[k] <= f_tablehigh[j] < f_tablelow[k + 1]
                        (j + odd) >> 1
                    } else if j != 0 {
                        // find k such that f_tablehigh[k] == f_tablelow[j]
                        2 * j - odd
                    } else {
                        0
                    };
                    let v = step(d.env_facs_q[i][k.min(47)], t_huff.read_signed(gb));
                    d.env_facs_q[i + 1][j] = v;
                    if v > 127 {
                        // "env_facs_q is invalid"
                        return Err(());
                    }
                }
            } else {
                // bs_env_start_value_balance
                d.env_facs_q[i + 1][0] = (delta * gb.get(bits) as i32) as u8;
                for j in 1..nb {
                    let v = step(d.env_facs_q[i + 1][j - 1], f_huff.read_signed(gb));
                    d.env_facs_q[i + 1][j] = v;
                    if v > 127 {
                        return Err(());
                    }
                }
            }
        }
        // assign 0th elements of env_facs_q from last elements
        d.env_facs_q[0] = d.env_facs_q[d.bs_num_env];
        Ok(())
    }

    /// `read_sbr_noise`.
    fn read_noise(&mut self, gb: &mut Bits, ch: usize) -> Result<(), ()> {
        let vlc = sbr_vlc();
        let delta = (ch == 1 && self.bs_coupling == 1) as i32 + 1;
        let (t_huff, f_huff) =
            if self.bs_coupling != 0 && ch != 0 { (&vlc[T_HUFFMAN_NOISE_BAL_3_0DB], &vlc[F_HUFFMAN_ENV_BAL_3_0DB]) } else { (&vlc[T_HUFFMAN_NOISE_3_0DB], &vlc[F_HUFFMAN_ENV_3_0DB]) };
        let n_q = self.n_q.clamp(0, 5) as usize;
        let d = &mut self.data[ch];
        let step = |prev: u8, code: i32| (prev as i32 + delta * code) as u8;
        for i in 0..d.bs_num_noise {
            if d.bs_df_noise[i] != 0 {
                for j in 0..n_q {
                    let v = step(d.noise_facs_q[i][j], t_huff.read_signed(gb));
                    d.noise_facs_q[i + 1][j] = v;
                    if v > 30 {
                        // "noise_facs_q is invalid"
                        return Err(());
                    }
                }
            } else {
                // bs_noise_start_value_balance or bs_noise_start_value_level
                d.noise_facs_q[i + 1][0] = (delta * gb.get(5) as i32) as u8;
                for j in 1..n_q {
                    let v = step(d.noise_facs_q[i + 1][j - 1], f_huff.read_signed(gb));
                    d.noise_facs_q[i + 1][j] = v;
                    if v > 30 {
                        return Err(());
                    }
                }
            }
        }
        // assign 0th elements of noise_facs_q from last elements
        d.noise_facs_q[0] = d.noise_facs_q[d.bs_num_noise];
        Ok(())
    }

    /// `read_sbr_extension`.
    fn read_extension(&mut self, gb: &mut Bits, bs_extension_id: u32, num_bits_left: &mut i32, m4ac_ps: i32) {
        if bs_extension_id == EXTENSION_ID_PS && m4ac_ps != 0 {
            *num_bits_left -= self.ps.read_data(gb, *num_bits_left);
        } else {
            // PS signalled as not present ("Parametric Stereo signaled to be not-present but
            // was found in the bitstream"), or a reserved extension: some files contain
            // 0-padding
            gb.skip_long(*num_bits_left as i64); // bs_fill_bits
            *num_bits_left = 0;
        }
    }

    /// The bs_add_harmonic_flag and bs_add_harmonic of one channel.
    fn read_harmonics(&mut self, gb: &mut Bits, ch: usize) {
        let n1 = self.n[1].clamp(0, 48) as usize;
        let d = &mut self.data[ch];
        d.bs_add_harmonic_flag = gb.get1() != 0;
        if d.bs_add_harmonic_flag {
            for v in &mut d.bs_add_harmonic[..n1] {
                *v = gb.get1() as u8;
            }
        }
    }

    /// `read_sbr_single_channel_element`.
    fn read_sce(&mut self, gb: &mut Bits, num_time_slots: u8) -> Result<(), ()> {
        if gb.get1() != 0 {
            // bs_data_extra
            gb.skip(4); // bs_reserved
        }
        self.read_grid(gb, 0, num_time_slots)?;
        self.read_dtdf(gb, 0);
        self.read_invf(gb, 0);
        self.read_envelope(gb, 0)?;
        self.read_noise(gb, 0)?;
        self.read_harmonics(gb, 0);
        Ok(())
    }

    /// `read_sbr_channel_pair_element`.
    fn read_cpe(&mut self, gb: &mut Bits, num_time_slots: u8) -> Result<(), ()> {
        if gb.get1() != 0 {
            // bs_data_extra
            gb.skip(8); // bs_reserved
        }
        self.bs_coupling = gb.get1();
        if self.bs_coupling != 0 {
            self.read_grid(gb, 0, num_time_slots)?;
            self.copy_grid();
            self.read_dtdf(gb, 0);
            self.read_dtdf(gb, 1);
            self.read_invf(gb, 0);
            self.data[1].bs_invf_mode[1] = self.data[1].bs_invf_mode[0];
            self.data[1].bs_invf_mode[0] = self.data[0].bs_invf_mode[0];
            self.read_envelope(gb, 0)?;
            self.read_noise(gb, 0)?;
            self.read_envelope(gb, 1)?;
            self.read_noise(gb, 1)?;
        } else {
            self.read_grid(gb, 0, num_time_slots)?;
            self.read_grid(gb, 1, num_time_slots)?;
            self.read_dtdf(gb, 0);
            self.read_dtdf(gb, 1);
            self.read_invf(gb, 0);
            self.read_invf(gb, 1);
            self.read_envelope(gb, 0)?;
            self.read_envelope(gb, 1)?;
            self.read_noise(gb, 0)?;
            self.read_noise(gb, 1)?;
        }
        self.read_harmonics(gb, 0);
        self.read_harmonics(gb, 1);
        Ok(())
    }

    /// `read_sbr_data`: the bits read.
    fn read_data(&mut self, gb: &mut Bits, id_aac: u8, num_time_slots: u8, m4ac_ps: i32) -> usize {
        let cnt = gb.count();
        self.id_aac = id_aac;
        self.ready_for_dequant = true;
        let r = if id_aac == TYPE_SCE || id_aac == TYPE_CCE {
            self.read_sce(gb, num_time_slots)
        } else if id_aac == TYPE_CPE {
            self.read_cpe(gb, num_time_slots)
        } else {
            // "Invalid bitstream - cannot apply SBR to element type"
            Err(())
        };
        if r.is_err() {
            self.turnoff();
            return gb.count() - cnt;
        }
        if gb.get1() != 0 {
            // bs_extended_data
            let mut num_bits_left = gb.get(4) as i32; // bs_extension_size
            if num_bits_left == 15 {
                num_bits_left += gb.get(8) as i32; // bs_esc_count
            }
            num_bits_left <<= 3;
            while num_bits_left > 7 {
                num_bits_left -= 2;
                let id = gb.get(2); // bs_extension_id
                self.read_extension(gb, id, &mut num_bits_left, m4ac_ps);
            }
            // num_bits_left < 0: "SBR Extension over read."
            if num_bits_left > 0 {
                gb.skip(num_bits_left as u32);
            }
        }
        gb.count() - cnt
    }

    /// `sbr_dequant`: dequantisation and stereo decoding (14496-3 sp04 p203).
    fn dequant(&mut self, id_aac: u8) {
        const EXP2_TAB: [f64; 2] = [1.0, std::f64::consts::SQRT_2];
        let n = [self.n[0].clamp(0, 48) as usize, self.n[1].clamp(0, 48) as usize];
        let n_q = self.n_q.clamp(0, 5) as usize;
        if id_aac == TYPE_CPE && self.bs_coupling != 0 {
            let [d0, d1] = &mut self.data;
            let pan_offset = if d0.bs_amp_res != 0 { 12 } else { 24 };
            for e in 1..=d0.bs_num_env {
                for k in 0..n[d0.bs_freq_res[e] as usize & 1] {
                    let (q0, q1) = (d0.env_facs_q[e][k] as i32, d1.env_facs_q[e][k] as i32);
                    let (mut temp1, temp2): (f32, f32) = if d0.bs_amp_res != 0 {
                        (exp2fi(q0 + 7), exp2fi(pan_offset - q1))
                    } else {
                        ((exp2fi((q0 >> 1) + 7) as f64 * EXP2_TAB[(q0 & 1) as usize]) as f32, (exp2fi((pan_offset - q1) >> 1) as f64 * EXP2_TAB[((pan_offset - q1) & 1) as usize]) as f32)
                    };
                    if temp1 as f64 > 1e20 {
                        // "envelope scalefactor overflow in dequant"
                        temp1 = 1.0;
                    }
                    let fac = temp1 / (1.0 + temp2);
                    d0.env_facs[e][k] = fac;
                    d1.env_facs[e][k] = fac * temp2;
                }
            }
            for e in 1..=d0.bs_num_noise {
                for k in 0..n_q {
                    let temp1 = exp2fi(NOISE_FLOOR_OFFSET - d0.noise_facs_q[e][k] as i32 + 1);
                    let temp2 = exp2fi(12 - d1.noise_facs_q[e][k] as i32);
                    let fac = temp1 / (1.0 + temp2);
                    d0.noise_facs[e][k] = fac;
                    d1.noise_facs[e][k] = fac * temp2;
                }
            }
        } else {
            // SCE or one non-coupled CPE
            for ch in 0..(id_aac == TYPE_CPE) as usize + 1 {
                let d = &mut self.data[ch];
                for e in 1..=d.bs_num_env {
                    for k in 0..n[d.bs_freq_res[e] as usize & 1] {
                        let q = d.env_facs_q[e][k] as i32;
                        d.env_facs[e][k] = if d.bs_amp_res != 0 { exp2fi(q + 6) } else { (exp2fi((q >> 1) + 6) as f64 * EXP2_TAB[(q & 1) as usize]) as f32 };
                        if d.env_facs[e][k] as f64 > 1e20 {
                            // "envelope scalefactor overflow in dequant"
                            d.env_facs[e][k] = 1.0;
                        }
                    }
                }
                for e in 1..=d.bs_num_noise {
                    for k in 0..n_q {
                        d.noise_facs[e][k] = exp2fi(NOISE_FLOOR_OFFSET - d.noise_facs_q[e][k] as i32);
                    }
                }
            }
        }
    }

    /// `sbr_hf_inverse_filter`: HF generation inverse filtering (14496-3 sp04 p214).
    fn hf_inverse_filter(&mut self) {
        for k in 0..self.k[0].clamp(0, 32) as usize {
            let phi = autocorrelate(&self.x_low[k]);
            let dk = phi[2][1][0] * phi[1][0][0] - (phi[1][1][0] * phi[1][1][0] + phi[1][1][1] * phi[1][1][1]) / 1.000001f32;
            let (a1, a0) = (&mut self.alpha1[k], &mut self.alpha0[k]);
            if dk == 0.0 {
                *a1 = [0.0; 2];
            } else {
                let temp_real = phi[0][0][0] * phi[1][1][0] - phi[0][0][1] * phi[1][1][1] - phi[0][1][0] * phi[1][0][0];
                let temp_im = phi[0][0][0] * phi[1][1][1] + phi[0][0][1] * phi[1][1][0] - phi[0][1][1] * phi[1][0][0];
                *a1 = [temp_real / dk, temp_im / dk];
            }
            if phi[1][0][0] == 0.0 {
                *a0 = [0.0; 2];
            } else {
                let temp_real = phi[0][0][0] + a1[0] * phi[1][1][0] + a1[1] * phi[1][1][1];
                let temp_im = phi[0][0][1] + a1[1] * phi[1][1][0] - a1[0] * phi[1][1][1];
                *a0 = [-temp_real / phi[1][0][0], -temp_im / phi[1][0][0]];
            }
            if a1[0] * a1[0] + a1[1] * a1[1] >= 16.0 || a0[0] * a0[0] + a0[1] * a0[1] >= 16.0 {
                *a1 = [0.0; 2];
                *a0 = [0.0; 2];
            }
        }
    }

    /// `sbr_chirp`: chirp factors (14496-3 sp04 p214).
    fn chirp(&mut self, ch: usize) {
        const BW_TAB: [f32; 4] = [0.0, 0.75, 0.9, 0.98];
        let n_q = self.n_q.clamp(0, 5) as usize;
        let d = &mut self.data[ch];
        for i in 0..n_q {
            let mut new_bw = if d.bs_invf_mode[0][i] + d.bs_invf_mode[1][i] == 1 { 0.6 } else { BW_TAB[d.bs_invf_mode[0][i] as usize & 3] };
            if new_bw < d.bw_array[i] {
                new_bw = 0.75 * new_bw + 0.25 * d.bw_array[i];
            } else {
                new_bw = 0.90625 * new_bw + 0.09375 * d.bw_array[i];
            }
            d.bw_array[i] = if new_bw < 0.015625 { 0.0 } else { new_bw };
        }
    }

    /// `sbr_lf_gen`: the subband filtered lowband.
    fn lf_gen(&mut self, ch: usize, buf_idx: usize, num_time_slots: usize) {
        const T_HFGEN: usize = 8;
        let i_f = num_time_slots * 2;
        let w = &self.data[ch].w;
        for r in self.x_low.iter_mut() {
            *r = [[0.0; 2]; 40];
        }
        for k in 0..self.kx[1].clamp(0, 32) as usize {
            for i in T_HFGEN..i_f + T_HFGEN {
                self.x_low[k][i] = w[buf_idx][i - T_HFGEN][k];
            }
        }
        let buf_idx = 1 - buf_idx;
        for k in 0..self.kx[0].clamp(0, 32) as usize {
            for i in 0..T_HFGEN {
                self.x_low[k][i] = w[buf_idx][i + i_f - T_HFGEN][k];
            }
        }
    }

    /// `sbr_hf_gen`: the high frequency generator (14496-3 sp04 p215).
    fn hf_gen(&mut self, ch: usize) -> Result<(), ()> {
        let d = &self.data[ch];
        let (start, end) = (2 * d.t_env[0] as usize, 2 * d.t_env[d.bs_num_env] as usize);
        let mut g = 0i32;
        let mut k = self.kx[1];
        for j in 0..self.num_patches.clamp(0, 6) as usize {
            for x in 0..self.patch_num_subbands[j] as usize {
                let p = self.patch_start_subband[j] as usize + x;
                while g <= self.n_q && k >= self.f_tablenoise[g.clamp(0, 5) as usize] as i32 {
                    g += 1;
                }
                g -= 1;
                if g < 0 || !(0..64).contains(&k) || p >= 32 {
                    // "ERROR : no subband found for frequency" (a k or p past the tables
                    // cannot come from valid tables)
                    return Err(());
                }
                hf_gen_c(&mut self.x_high[k as usize][ENVELOPE_ADJUSTMENT_OFFSET..], &self.x_low[p], self.alpha0[p], self.alpha1[p], d.bw_array[g as usize], start, end);
                k += 1;
            }
        }
        let top = (self.m[1] + self.kx[1]).min(64);
        if k < top {
            for r in &mut self.x_high[k.max(0) as usize..top as usize] {
                *r = [[0.0; 2]; 40];
            }
        }
        Ok(())
    }

    /// `sbr_x_gen`: the QMF values of the reconstructed signal in `x[ch]`.
    fn x_gen(&mut self, ch: usize, num_time_slots: usize) {
        let i_f = num_time_slots * 2;
        let d = &self.data[ch];
        let i_temp = (2 * d.t_env_num_env_old as usize).saturating_sub(i_f).min(38 - i_f);
        let y0 = &d.y[1 - d.ypos];
        let y1 = &d.y[d.ypos];
        let x = &mut self.x[ch];
        zero(&mut x[0]);
        zero(&mut x[1]);
        // kx <= 32 always (sbr_make_f_derived, sbr_turnoff)
        let (kx0, m0) = (self.kx[0].clamp(0, 32) as usize, self.m[0].max(0) as usize);
        let (kx1, m1) = (self.kx[1].clamp(0, 32) as usize, self.m[1].max(0) as usize);
        for k in 0..kx0 {
            for i in 0..i_temp {
                x[0][i][k] = self.x_low[k][i + ENVELOPE_ADJUSTMENT_OFFSET][0];
                x[1][i][k] = self.x_low[k][i + ENVELOPE_ADJUSTMENT_OFFSET][1];
            }
        }
        for k in kx0..(kx0 + m0).min(64) {
            for i in 0..i_temp {
                x[0][i][k] = y0[i + i_f][k][0];
                x[1][i][k] = y0[i + i_f][k][1];
            }
        }
        for k in 0..kx1 {
            for i in i_temp..38 {
                x[0][i][k] = self.x_low[k][i + ENVELOPE_ADJUSTMENT_OFFSET][0];
                x[1][i][k] = self.x_low[k][i + ENVELOPE_ADJUSTMENT_OFFSET][1];
            }
        }
        for k in kx1..(kx1 + m1).min(64) {
            for i in i_temp..i_f {
                x[0][i][k] = y1[i][k][0];
                x[1][i][k] = y1[i][k][1];
            }
        }
    }

    /// `sbr_mapping`: HF adjustment mapping (14496-3 sp04 p217); Err when the tables are
    /// stale (SBR is then turned off).
    fn mapping(&mut self, ch: usize) -> Result<(), ()> {
        let kx1 = self.kx[1];
        let idx = |m: i32| (m - kx1).clamp(0, 47) as usize;
        for r in &mut self.data[ch].s_indexmapped[1..8] {
            *r = [0; 48];
        }
        for e in 0..self.data[ch].bs_num_env {
            let res = self.data[ch].bs_freq_res[e + 1] as usize & 1;
            let table0 = if res != 0 { self.f_tablehigh[0] } else { self.f_tablelow[0] };
            if kx1 != table0 as i32 {
                // "kx != f_table{high,low}[0]. Derived frequency tables were not regenerated."
                self.turnoff();
                return Err(());
            }
            let d = &mut self.data[ch];
            let table: &[u16] = if res != 0 { &self.f_tablehigh } else { &self.f_tablelow };
            let ilim = (self.n[res].max(0) as usize).min(table.len() - 1);
            for i in 0..ilim {
                for m in table[i] as i32..table[i + 1] as i32 {
                    self.e_origmapped[e][idx(m)] = d.env_facs[e + 1][i];
                }
            }
            // bs_num_noise > 1 => 2 noise floors
            let k = (d.bs_num_noise > 1 && d.t_env[e] >= d.t_q[1]) as usize;
            for i in 0..self.n_q.clamp(0, 5) as usize {
                for m in self.f_tablenoise[i] as i32..self.f_tablenoise[i + 1] as i32 {
                    self.q_mapped[e][idx(m)] = d.noise_facs[k + 1][i];
                }
            }
            for i in 0..self.n[1].clamp(0, 48) as usize {
                if d.bs_add_harmonic_flag {
                    let m_midpoint = (self.f_tablehigh[i] as i32 + self.f_tablehigh[i + 1] as i32) >> 1;
                    let mi = idx(m_midpoint);
                    d.s_indexmapped[e + 1][mi] = d.bs_add_harmonic[i] * (e as i32 >= d.e_a[1] || d.s_indexmapped[0][mi] == 1) as u8;
                }
            }
            for i in 0..ilim {
                let (lo, hi) = (table[i] as i32, table[i + 1] as i32);
                let present = (lo..hi).any(|m| d.s_indexmapped[e + 1][idx(m)] != 0) as u8;
                for m in lo..hi {
                    self.s_mapped[e][idx(m)] = present;
                }
            }
        }
        let d = &mut self.data[ch];
        d.s_indexmapped[0] = d.s_indexmapped[d.bs_num_env];
        Ok(())
    }

    /// `sbr_env_estimate`: estimation of the current envelope (14496-3 sp04 p218).
    fn env_estimate(&mut self, ch: usize) {
        let d = &self.data[ch];
        let kx1 = self.kx[1];
        for e in 0..d.bs_num_env {
            let ilb = d.t_env[e] as usize * 2 + ENVELOPE_ADJUSTMENT_OFFSET;
            let iub = d.t_env[e + 1] as usize * 2 + ENVELOPE_ADJUSTMENT_OFFSET;
            if ilb >= 40 {
                return;
            }
            let iub = iub.clamp(ilb, 40);
            if self.bs_interpol_freq != 0 {
                let recip_env_size = 0.5f32 / (d.t_env[e + 1] as i32 - d.t_env[e] as i32) as f32;
                for m in 0..self.m[1].clamp(0, 48) as usize {
                    let sum = sum_square(&self.x_high[(m as i32 + kx1).clamp(0, 63) as usize][ilb..iub]);
                    self.e_curr[e][m] = sum * recip_env_size;
                }
            } else {
                let env_size = 2 * (d.t_env[e + 1] as i32 - d.t_env[e] as i32);
                let res = d.bs_freq_res[e + 1] as usize & 1;
                let table: &[u16] = if res != 0 { &self.f_tablehigh } else { &self.f_tablelow };
                for p in 0..(self.n[res].max(0) as usize).min(table.len() - 1) {
                    let (lo, hi) = (table[p] as usize, (table[p + 1] as usize).min(64));
                    let mut sum = 0.0f32;
                    let den = env_size * (table[p + 1] as i32 - table[p] as i32);
                    for k in lo..hi {
                        sum += sum_square(&self.x_high[k][ilb..iub]);
                    }
                    sum /= den as f32;
                    for k in lo..hi {
                        self.e_curr[e][(k as i32 - kx1).clamp(0, 47) as usize] = sum;
                    }
                }
            }
        }
    }

    /// The subbands of limiter band `k`, relative to kx.
    fn lim_band(&self, k: usize) -> std::ops::Range<usize> {
        let kx1 = self.kx[1];
        let lo = (self.f_tablelim[k] as i32 - kx1).clamp(0, 48) as usize;
        let hi = (self.f_tablelim[k + 1] as i32 - kx1).clamp(0, 48) as usize;
        lo..hi.max(lo)
    }

    /// `sbr_gain_calc`: levels of additional HF signal components and gains (14496-3 sp04
    /// p219).
    fn gain_calc(&mut self, ch: usize) {
        // max gain limits: -3dB, 0dB, 3dB, inf dB (limiter off); double literals
        let limgain: [f32; 4] = [0.70795f64 as f32, 1.0, 1.41254f64 as f32, 10000000000.0f64 as f32];
        let d = &self.data[ch];
        let e_a = d.e_a;
        for e in 0..d.bs_num_env {
            let delta = !(e as i32 == e_a[1] || e as i32 == e_a[0]);
            for k in 0..self.n_lim.clamp(0, 29) as usize {
                let band = self.lim_band(k);
                for m in band.clone() {
                    let temp = self.e_origmapped[e][m] / (1.0 + self.q_mapped[e][m]);
                    self.q_m[e][m] = (temp * self.q_mapped[e][m]).sqrt();
                    self.s_m[e][m] = (temp * d.s_indexmapped[e + 1][m] as f32).sqrt();
                    if self.s_mapped[e][m] == 0 {
                        self.gain[e][m] = (self.e_origmapped[e][m] / ((1.0 + self.e_curr[e][m]) * (1.0 + self.q_mapped[e][m] * delta as i32 as f32))).sqrt();
                    } else {
                        self.gain[e][m] = (self.e_origmapped[e][m] * self.q_mapped[e][m] / ((1.0 + self.e_curr[e][m]) * (1.0 + self.q_mapped[e][m]))).sqrt();
                    }
                    self.gain[e][m] += f32::MIN_POSITIVE;
                }
                let mut sum = [0.0f32; 2];
                for m in band.clone() {
                    sum[0] += self.e_origmapped[e][m];
                    sum[1] += self.e_curr[e][m];
                }
                let mut gain_max = limgain[self.bs_limiter_gains as usize & 3] * ((f32::EPSILON + sum[0]) / (f32::EPSILON + sum[1])).sqrt();
                gain_max = ffmin(100000.0, gain_max);
                for m in band.clone() {
                    let q_m_max = self.q_m[e][m] * gain_max / self.gain[e][m];
                    self.q_m[e][m] = ffmin(self.q_m[e][m], q_m_max);
                    self.gain[e][m] = ffmin(self.gain[e][m], gain_max);
                }
                sum = [0.0; 2];
                for m in band.clone() {
                    sum[0] += self.e_origmapped[e][m];
                    sum[1] +=
                        self.e_curr[e][m] * self.gain[e][m] * self.gain[e][m] + self.s_m[e][m] * self.s_m[e][m] + (delta && self.s_m[e][m] == 0.0) as i32 as f32 * self.q_m[e][m] * self.q_m[e][m];
                }
                let mut gain_boost = ((f32::EPSILON + sum[0]) / (f32::EPSILON + sum[1])).sqrt();
                gain_boost = ffmin(1.584893192, gain_boost);
                for m in band {
                    self.gain[e][m] *= gain_boost;
                    self.q_m[e][m] *= gain_boost;
                    self.s_m[e][m] *= gain_boost;
                }
            }
        }
    }

    /// `sbr_hf_assemble`: assembling the HF signals (14496-3 sp04 p220) into
    /// `data[ch].y[ypos]`.
    fn hf_assemble(&mut self, ch: usize) {
        // double literals
        let h_smooth: [f32; 5] = [0.33333333333333f64 as f32, 0.30150283239582f64 as f32, 0.21816949906249f64 as f32, 0.11516383427084f64 as f32, 0.03183050093751f64 as f32];
        let h_sl = 4 * (self.bs_smoothing_mode == 0) as usize;
        let kx = self.kx[1].clamp(0, 64) as usize;
        let m_max = (self.m[1].clamp(0, 48) as usize).min(64 - kx);
        let reset = self.reset;
        let d = &mut self.data[ch];
        let e_a = d.e_a;
        let mut indexnoise = d.f_indexnoise;
        let mut indexsine = d.f_indexsine;
        let t0 = 2 * d.t_env[0] as usize;
        if reset {
            for i in 0..h_sl {
                d.g_temp[i + t0][..m_max].copy_from_slice(&self.gain[0][..m_max]);
                d.q_temp[i + t0][..m_max].copy_from_slice(&self.q_m[0][..m_max]);
            }
        } else if h_sl != 0 {
            let old = 2 * d.t_env_num_env_old as usize;
            for i in 0..4 {
                d.g_temp[i + t0] = d.g_temp[(i + old).min(41)];
                d.q_temp[i + t0] = d.q_temp[(i + old).min(41)];
            }
        }
        for e in 0..d.bs_num_env {
            for i in 2 * d.t_env[e] as usize..2 * d.t_env[e + 1] as usize {
                d.g_temp[h_sl + i][..m_max].copy_from_slice(&self.gain[e][..m_max]);
                d.q_temp[h_sl + i][..m_max].copy_from_slice(&self.q_m[e][..m_max]);
            }
        }
        let y1 = &mut d.y[d.ypos];
        for e in 0..d.bs_num_env {
            let not_a = e as i32 != e_a[0] && e as i32 != e_a[1];
            for i in 2 * d.t_env[e] as usize..2 * d.t_env[e + 1] as usize {
                let mut g_filt_tab = [0.0f32; 48];
                let mut q_filt_tab = [0.0f32; 48];
                let (g_filt, q_filt): (&[f32; 48], &[f32; 48]) = if h_sl != 0 && not_a {
                    let idx1 = i + h_sl;
                    for m in 0..m_max {
                        for (j, &h) in h_smooth.iter().enumerate() {
                            g_filt_tab[m] += d.g_temp[idx1 - j][m] * h;
                            q_filt_tab[m] += d.q_temp[idx1 - j][m] * h;
                        }
                    }
                    (&g_filt_tab, &q_filt_tab)
                } else {
                    // FFmpeg takes q_temp[i] here, not q_temp[i + h_SL]
                    (&d.g_temp[i + h_sl], &d.q_temp[i])
                };
                // hf_g_filt
                let ixh = i + ENVELOPE_ADJUSTMENT_OFFSET;
                for m in 0..m_max {
                    y1[i][kx + m][0] = self.x_high[kx + m][ixh][0] * g_filt[m];
                    y1[i][kx + m][1] = self.x_high[kx + m][ixh][1] * g_filt[m];
                }
                if not_a {
                    hf_apply_noise(&mut y1[i][kx..kx + m_max], &self.s_m[e][..m_max], &q_filt[..m_max], indexnoise as usize, indexsine, kx);
                } else {
                    let idx = (indexsine & 1) as usize;
                    let a = 1 - ((indexsine as i32 + (kx as i32 & 1)) & 2);
                    let b = (a ^ -(idx as i32)) + idx as i32;
                    let s_m = &self.s_m[e];
                    let mut m = 0;
                    while m + 1 < m_max {
                        y1[i][kx + m][idx] += s_m[m] * a as f32;
                        y1[i][kx + m + 1][idx] += s_m[m + 1] * b as f32;
                        m += 2;
                    }
                    if m_max & 1 != 0 {
                        y1[i][kx + m][idx] += s_m[m] * a as f32;
                    }
                }
                indexnoise = (indexnoise + m_max as u32) & 0x1ff;
                indexsine = (indexsine + 1) & 3;
            }
        }
        d.f_indexnoise = indexnoise;
        d.f_indexsine = indexsine;
    }
}

/// `make_bands`.
fn make_bands(bands: &mut [i16], start: i32, stop: i32, num_bands: i32) {
    let base = (stop as f32 / start as f32).powf(1.0f32 / num_bands as f32);
    let mut prod = start as f32;
    let mut previous = start;
    let n = num_bands as usize;
    for band in bands.iter_mut().take(n - 1) {
        prod *= base;
        let present = lrintf(prod);
        *band = (present - previous) as i16;
        previous = present;
    }
    bands[n - 1] = (stop - previous) as i16;
}

/// `sbr_autocorrelate_c`.
fn autocorrelate(x: &[[f32; 2]; 40]) -> [[[f32; 2]; 2]; 3] {
    let mut phi = [[[0.0f32; 2]; 2]; 3];
    let mut real_sum2 = x[0][0] * x[2][0] + x[0][1] * x[2][1];
    let mut imag_sum2 = x[0][0] * x[2][1] - x[0][1] * x[2][0];
    let (mut real_sum1, mut imag_sum1, mut real_sum0) = (0.0f32, 0.0f32, 0.0f32);
    for i in 1..38 {
        real_sum0 += x[i][0] * x[i][0] + x[i][1] * x[i][1];
        real_sum1 += x[i][0] * x[i + 1][0] + x[i][1] * x[i + 1][1];
        imag_sum1 += x[i][0] * x[i + 1][1] - x[i][1] * x[i + 1][0];
        real_sum2 += x[i][0] * x[i + 2][0] + x[i][1] * x[i + 2][1];
        imag_sum2 += x[i][0] * x[i + 2][1] - x[i][1] * x[i + 2][0];
    }
    phi[0][1][0] = real_sum2;
    phi[0][1][1] = imag_sum2;
    phi[2][1][0] = real_sum0 + x[0][0] * x[0][0] + x[0][1] * x[0][1];
    phi[1][0][0] = real_sum0 + x[38][0] * x[38][0] + x[38][1] * x[38][1];
    phi[1][1][0] = real_sum1 + x[0][0] * x[1][0] + x[0][1] * x[1][1];
    phi[1][1][1] = imag_sum1 + x[0][0] * x[1][1] - x[0][1] * x[1][0];
    phi[0][0][0] = real_sum1 + x[38][0] * x[39][0] + x[38][1] * x[39][1];
    phi[0][0][1] = imag_sum1 + x[38][0] * x[39][1] - x[38][1] * x[39][0];
    phi
}

/// `sbr_hf_gen_c` with X_high and X_low both starting ENVELOPE_ADJUSTMENT_OFFSET into their
/// rows: `x_high` here starts there, `x_low` is the whole row (index i + 2 is X_low[i]).
fn hf_gen_c(x_high: &mut [[f32; 2]], x_low: &[[f32; 2]; 40], alpha0: [f32; 2], alpha1: [f32; 2], bw: f32, start: usize, end: usize) {
    let alpha = [alpha1[0] * bw * bw, alpha1[1] * bw * bw, alpha0[0] * bw, alpha0[1] * bw];
    for i in start..end.min(x_high.len()) {
        let (l2, l1, l0) = (x_low[i], x_low[i + 1], x_low[i + 2]);
        x_high[i][0] = l2[0] * alpha[0] - l2[1] * alpha[1] + l1[0] * alpha[2] - l1[1] * alpha[3] + l0[0];
        x_high[i][1] = l2[1] * alpha[0] + l2[0] * alpha[1] + l1[1] * alpha[2] + l1[0] * alpha[3] + l0[1];
    }
}

/// `sbr_sum_square_c` (n is even).
fn sum_square(x: &[[f32; 2]]) -> f32 {
    let (mut sum0, mut sum1) = (0.0f32, 0.0f32);
    for p in x.as_chunks::<2>().0 {
        sum0 += p[0][0] * p[0][0];
        sum1 += p[0][1] * p[0][1];
        sum0 += p[1][0] * p[1][0];
        sum1 += p[1][1] * p[1][1];
    }
    sum0 + sum1
}

/// `sbr_hf_apply_noise_0..3`, picked by `indexsine`.
fn hf_apply_noise(y: &mut [[f32; 2]], s_m: &[f32], q_filt: &[f32], mut noise: usize, indexsine: u32, kx: usize) {
    let phi_sign = (1 - 2 * (kx as i32 & 1)) as f32;
    let (phi_sign0, mut phi_sign1) = match indexsine {
        0 => (1.0f32, 0.0f32),
        1 => (0.0, phi_sign),
        2 => (-1.0, 0.0),
        _ => (0.0, -phi_sign),
    };
    for m in 0..y.len() {
        let mut y0 = y[m][0];
        let mut y1 = y[m][1];
        noise = (noise + 1) & 0x1ff;
        if s_m[m] != 0.0 {
            y0 += s_m[m] * phi_sign0;
            y1 += s_m[m] * phi_sign1;
        } else {
            y0 += q_filt[m] * NOISE_TABLE[noise][0];
            y1 += q_filt[m] * NOISE_TABLE[noise][1];
        }
        y[m] = [y0, y1];
        phi_sign1 = -phi_sign1;
    }
}

/// `sbr_qmf_analysis`: the analysis QMF bank (14496-3 sp04 p206) of `input` into `w`.
fn qmf_analysis(mdct: &mut Mdct, input: &[f32], x: &mut [f32; 1312], z: &mut [f32; 320], w: &mut [[[f32; 2]; 32]; 32], num_time_slots: usize) {
    let nb = num_time_slots * 64;
    x.copy_within(nb..nb + 320 - 32, 0);
    x[288..288 + nb].copy_from_slice(&input[..nb]);
    // RATE * numTimeSlots = 2 * 16 or 15
    for (i, wi) in w.iter_mut().enumerate().take(num_time_slots * 2) {
        let xs = &x[i * 32..i * 32 + 320];
        // vector_fmul_reverse(z, sbr_qmf_window_ds, x, 320)
        for j in 0..320 {
            z[j] = QMF_WINDOW_DS[j] * xs[319 - j];
        }
        // sum64x5
        for k in 0..64 {
            z[k] = z[k] + z[k + 64] + z[k + 128] + z[k + 192] + z[k + 256];
        }
        // qmf_pre_shuffle (sign flips as XORs, which a negation is)
        z[64] = z[0];
        z[65] = z[1];
        let mut k = 1;
        while k < 31 {
            z[64 + 2 * k] = -z[64 - k];
            z[64 + 2 * k + 1] = z[k + 1];
            z[64 + 2 * k + 2] = -z[63 - k];
            z[64 + 2 * k + 3] = z[k + 2];
            k += 2;
        }
        z[64 + 2 * 31] = -z[64 - 31];
        z[64 + 2 * 31 + 1] = z[31 + 1];
        let (lo, hi) = z.split_at_mut(64);
        mdct.inverse(lo, &hi[..64]);
        // qmf_post_shuffle
        let mut k = 0;
        while k < 32 {
            wi[k] = [-z[63 - k], z[k]];
            wi[k + 1] = [-z[62 - k], z[k + 1]];
            k += 2;
        }
    }
}

/// `sbr_qmf_synthesis`: the synthesis QMF bank, or the downsampled one when `div` (14496-3
/// sp04 p206), of `x` into `out`.
fn qmf_synthesis(
    mdct: &mut Mdct,
    out: &mut [f32],
    x: &mut [[[f32; 64]; 38]; 2],
    mdct_buf: &mut [f32; 320],
    v0: &mut [f32; SBR_SYNTHESIS_BUF_SIZE],
    v_off: &mut usize,
    num_time_slots: usize,
    div: bool,
) {
    let d = div as usize;
    let window: &[f32] = if div { &QMF_WINDOW_DS } else { &QMF_WINDOW_US };
    let step = 128 >> d;
    let n = 64 >> d;
    for i in 0..num_time_slots * 2 {
        if *v_off < step {
            let saved_samples = (1280 - 128) >> d;
            v0.copy_within(0..saved_samples, SBR_SYNTHESIS_BUF_SIZE - saved_samples);
            *v_off = SBR_SYNTHESIS_BUF_SIZE - saved_samples - step;
        } else {
            *v_off -= step;
        }
        let v = &mut v0[*v_off..];
        let (buf0, buf1) = mdct_buf.split_at_mut(64);
        let [x0, x1] = x;
        if div {
            for k in 0..32 {
                x0[i][k] = -x0[i][k];
                x0[i][32 + k] = x1[i][31 - k];
            }
            mdct.inverse(buf0, &x0[i]);
            // qmf_deint_neg
            for k in 0..32 {
                v[k] = buf0[63 - 2 * k];
                v[63 - k] = -buf0[63 - 2 * k - 1];
            }
        } else {
            // neg_odd_64
            let mut k = 1;
            while k < 64 {
                x1[i][k] = -x1[i][k];
                x1[i][k + 2] = -x1[i][k + 2];
                k += 4;
            }
            mdct.inverse(buf0, &x0[i]);
            mdct.inverse(&mut buf1[..64], &x1[i]);
            // qmf_deint_bfly(v, mdct_buf[1], mdct_buf[0])
            for k in 0..64 {
                v[k] = buf1[k] - buf0[63 - k];
                v[127 - k] = buf1[k] + buf0[63 - k];
            }
        }
        let out = &mut out[i * n..i * n + n];
        // vector_fmul, then vector_fmul_add (out = v * window + out)
        for k in 0..n {
            out[k] = v[k] * window[k];
        }
        for (voff, woff) in [(192, 64), (256, 128), (448, 192), (512, 256), (704, 320), (768, 384), (960, 448), (1024, 512), (1216, 576)] {
            let (voff, woff) = (voff >> d, woff >> d);
            for k in 0..n {
                out[k] = v[voff + k] * window[woff + k] + out[k];
            }
        }
    }
}

/// `ff_aac_sbr_decode_extension`: parses one SBR extension payload of `cnt` bytes (its 4-bit
/// extension type already read) for the element of type `id_aac`. The payload is read from a
/// copy of the reader; `gb` skips it whole.
pub(super) fn decode_extension(sbr: &mut SbrContext, gb: &mut Bits, crc: bool, cnt: i64, id_aac: u8, fl960: bool, m4ac: &mut M4ac) {
    let num_time_slots = if fl960 { 15 } else { 16 };
    let start = gb.count();
    gb.skip_long(cnt * 8 - 4);
    let end = gb.count();
    gb.set_pos(start);
    let mut num_sbr_bits = 0usize;
    sbr.reset = false;
    if sbr.sample_rate == 0 {
        // TODO in FFmpeg: use the nominal sample rate for arbitrary sample rate support
        sbr.sample_rate = 2 * m4ac.sample_rate as i32;
    }
    if m4ac.ext_sample_rate == 0 {
        m4ac.ext_sample_rate = 2 * m4ac.sample_rate;
    }
    if crc {
        gb.skip(10); // bs_sbr_crc_bits; FFmpeg does not check the CRC
        num_sbr_bits += 10;
    }
    // Save some state from the previous frame.
    sbr.kx[0] = sbr.kx[1];
    sbr.m[0] = sbr.m[1];
    sbr.kx_and_m_pushed = true;
    num_sbr_bits += 1;
    if gb.get1() != 0 {
        // bs_header_flag
        num_sbr_bits += sbr.read_header(gb);
    }
    if sbr.reset {
        sbr.sbr_reset();
    }
    if sbr.start {
        num_sbr_bits += sbr.read_data(gb, id_aac, num_time_slots, m4ac.ps);
    }
    let num_align_bits = ((cnt << 3) - 4 - num_sbr_bits as i64) & 7;
    let bytes_read = (num_sbr_bits as i64 + num_align_bits + 4) >> 3;
    if bytes_read > cnt {
        // "Expected to read %d SBR bytes actually read %d."
        sbr.turnoff();
    }
    gb.set_pos(end);
}

/// `ff_aac_sbr_apply`: turns the element's core output in `l` (and `r` for a CPE) into the
/// SBR output in place: `64 * num_time_slots` samples per channel (`32 * num_time_slots`
/// when downsampled). With parametric stereo (`m4ac.ps == 1`) an SCE's `r` gets the right
/// channel.
pub(super) fn apply(sbr: &mut SbrContext, id_aac: u8, fl960: bool, m4ac: &M4ac, l: &mut [f32], r: &mut [f32]) {
    let downsampled = (m4ac.ext_sample_rate as i64) < sbr.sample_rate as i64;
    let mut nch = if id_aac == TYPE_CPE { 2 } else { 1 };
    let num_time_slots = if fl960 { 15 } else { 16 };
    if id_aac != sbr.id_aac {
        // "element type mismatch"
        sbr.turnoff();
    }
    if sbr.start && !sbr.ready_for_dequant {
        // "No quantized data read for sbr_dequant."
        sbr.turnoff();
    }
    if !sbr.kx_and_m_pushed {
        sbr.kx[0] = sbr.kx[1];
        sbr.m[0] = sbr.m[1];
    } else {
        sbr.kx_and_m_pushed = false;
    }
    if sbr.start {
        sbr.dequant(id_aac);
        sbr.ready_for_dequant = false;
    }
    for ch in 0..nch {
        // decode channel
        let ypos = sbr.data[ch].ypos;
        {
            let d = &mut sbr.data[ch];
            let input: &[f32] = if ch != 0 { r } else { l };
            qmf_analysis(&mut sbr.mdct_ana, input, &mut d.analysis_filterbank_samples, &mut sbr.qmf_filter_scratch, &mut d.w[ypos], num_time_slots);
        }
        sbr.lf_gen(ch, ypos, num_time_slots);
        sbr.data[ch].ypos ^= 1;
        // FFmpeg asserts bs_num_env > 0 here: a started context has read data
        if sbr.start && sbr.data[ch].bs_num_env > 0 {
            sbr.hf_inverse_filter();
            sbr.chirp(ch);
            // its failure leaves X_high as it is, as in FFmpeg
            let _ = sbr.hf_gen(ch);
            // hf_adj
            if sbr.mapping(ch).is_ok() {
                sbr.env_estimate(ch);
                sbr.gain_calc(ch);
                sbr.hf_assemble(ch);
            }
        }
        // synthesis
        sbr.x_gen(ch, num_time_slots);
    }
    if m4ac.ps == 1 {
        let top = sbr.kx[1] + sbr.m[1];
        let [x0, x1] = &mut *sbr.x;
        if sbr.ps.started() {
            sbr.ps.apply(x0, x1, top);
        } else {
            *x1 = *x0;
        }
        nch = 2;
    }
    let [x0, x1] = &mut *sbr.x;
    let [d0, d1] = &mut sbr.data;
    qmf_synthesis(&mut sbr.mdct, l, x0, &mut sbr.qmf_filter_scratch, &mut d0.synthesis_filterbank_samples, &mut d0.synthesis_filterbank_samples_offset, num_time_slots, downsampled);
    if nch == 2 {
        qmf_synthesis(&mut sbr.mdct, r, x1, &mut sbr.qmf_filter_scratch, &mut d1.synthesis_filterbank_samples, &mut d1.synthesis_filterbank_samples_offset, num_time_slots, downsampled);
    }
}

#[cfg(test)]
pub(super) fn vlc_lengths_complete() -> bool {
    let mut start = 0;
    SBR_HUFFMAN_NB_CODES.iter().all(|&n| {
        let lens: Vec<u8> = SBR_HUFFMAN[start..start + n].iter().map(|e| e.1).collect();
        start += n;
        Vlc::complete(&lens)
    })
}
