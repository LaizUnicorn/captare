//! Parametric stereo (HE-AAC v2), FFmpeg's float PS decoder: the PS data of the SBR extension
//! (IID, ICC, IPD/OPD in 10, 20 or 34 bands, envelopes and their fix-up), the hybrid analysis
//! and synthesis filter banks, decorrelation with transient reduction, and the stereo mixing
//! with parameter remapping, interpolation and IPD/OPD smoothing (20 and 34 stereo bands).
//!
//! Follows FFmpeg n9.1 libavcodec/aacps_common.c (read_iid_data, read_icc_data,
//! read_ipdopd_data, ps_read_extension_data, ff_ps_read_data, the PS VLCs),
//! libavcodec/aacps.c (hybrid2_re, hybrid6_cx, hybrid4_8_12_cx, hybrid_analysis,
//! hybrid_synthesis, the map_idx / map_val remappings, decorrelation, remap34, remap20,
//! stereo_processing, ff_ps_apply), libavcodec/aacpsdsp_template.c (the C versions of
//! add_squares, mul_pair_single, hybrid_analysis, hybrid_analysis_ileave,
//! hybrid_synthesis_deint, decorrelate, stereo_interpolate and stereo_interpolate_ipdopd),
//! libavcodec/aacps_tablegen.h (ps_tableinit) and libavcodec/aacpsdata.c, with
//! libavcodec/aacps_float.c's float definitions.
//! Rust port of FFmpeg (LGPL-2.1-or-later), see NOTICE.

use std::f64::consts::{FRAC_1_SQRT_2, PI, SQRT_2};
use std::sync::OnceLock;

use super::bits::{Bits, Vlc};
use super::sbr::ffmax;
use super::sbr_tables::{K_TO_I_20, K_TO_I_34, PS_HUFF_OFFSET, PS_HUFF_SIZES, PS_HUFFMAN};

const PS_MAX_NUM_ENV: usize = 5;
const PS_MAX_NR_IIDICC: usize = 34;
const PS_MAX_NR_IPDOPD: usize = 17;
const PS_MAX_SSB: usize = 91;
const PS_MAX_AP_BANDS: usize = 50;
const PS_QMF_TIME_SLOTS: usize = 32;
const PS_MAX_DELAY: usize = 14;
const PS_AP_LINKS: usize = 3;
const PS_MAX_AP_DELAY: usize = 5;
/// numTimeSlots * RATE.
const NUM_QMF_SLOTS: i32 = 32;

const NUM_ENV_TAB: [[u8; 4]; 2] = [[0, 1, 2, 4], [1, 2, 3, 4]];
const NR_IIDICC_PAR_TAB: [usize; 6] = [10, 20, 34, 10, 20, 34];
const NR_IIDOPD_PAR_TAB: [usize; 6] = [5, 11, 17, 5, 11, 17];

/// The PS VLC tables, in `aacps_huff_tabs` order.
const HUFF_IID_DF1: usize = 0;
const HUFF_IID_DT1: usize = 1;
const HUFF_IID_DF0: usize = 2;
const HUFF_IID_DT0: usize = 3;
const HUFF_ICC_DF: usize = 4;
const HUFF_ICC_DT: usize = 5;
const HUFF_IPD_DF: usize = 6;
const HUFF_IPD_DT: usize = 7;
const HUFF_OPD_DF: usize = 8;
const HUFF_OPD_DT: usize = 9;
const HUFF_IID: [usize; 4] = [HUFF_IID_DF0, HUFF_IID_DF1, HUFF_IID_DT0, HUFF_IID_DT1];

/// Number of frequency bands that can be addressed by the parameter index, b(k).
const NR_PAR_BANDS: [usize; 2] = [20, 34];
const NR_IPDOPD_BANDS: [usize; 2] = [11, 17];
/// Number of frequency bands that can be addressed by the sub subband index, k.
const NR_BANDS: [usize; 2] = [71, 91];
/// Start frequency band for the all-pass filter decay slope.
const DECAY_CUTOFF: [i32; 2] = [10, 32];
/// Number of all-pass filter bands.
const NR_ALLPASS_BANDS: [usize; 2] = [30, 50];
/// First stereo band using the short one sample delay.
const SHORT_DELAY_BAND: [usize; 2] = [42, 62];
/// All-pass filter decay slope.
const DECAY_SLOPE: f32 = 0.05;

const G1_Q2: [f32; 7] = [0.0, 0.01899487526049, 0.0, -0.07293139167538, 0.0, 0.30596630545168, 0.5];

/// `ff_ps_init_common`: `vlc_ps`.
fn vlc_ps() -> &'static [Vlc; 10] {
    static V: OnceLock<[Vlc; 10]> = OnceLock::new();
    V.get_or_init(|| {
        let mut start = 0;
        std::array::from_fn(|i| {
            let n = PS_HUFF_SIZES[i];
            let v = Vlc::from_lengths(&PS_HUFFMAN[start..start + n], PS_HUFF_OFFSET[i]);
            start += n;
            v
        })
    })
}

/// The tables `ps_tableinit` computes.
struct Tables {
    pd_re_smooth: [f32; 512],
    pd_im_smooth: [f32; 512],
    ha: [[[f32; 4]; 8]; 46],
    hb: [[[f32; 4]; 8]; 46],
    f20_0_8: [[[f32; 2]; 8]; 8],
    f34_0_12: [[[f32; 2]; 8]; 12],
    f34_1_8: [[[f32; 2]; 8]; 8],
    f34_2_4: [[[f32; 2]; 8]; 4],
    q_fract_allpass: [[[[f32; 2]; 3]; 50]; 2],
    phi_fract: [[[f32; 2]; 50]; 2],
}

/// `make_filters_from_proto`.
fn make_filters_from_proto(filter: &mut [[[f32; 2]; 8]], proto: &[f32; 7]) {
    let bands = filter.len();
    for (q, f) in filter.iter_mut().enumerate() {
        for n in 0..7 {
            let theta = 2.0 * PI * (q as f64 + 0.5) * (n as f64 - 6.0) / bands as f64;
            f[n][0] = (proto[n] as f64 * theta.cos()) as f32;
            f[n][1] = (proto[n] as f64 * -theta.sin()) as f32;
        }
    }
}

/// `ps_tableinit` (the float tables use the C library's maths, as FFmpeg's do).
fn tables() -> &'static Tables {
    static T: OnceLock<Box<Tables>> = OnceLock::new();
    T.get_or_init(|| {
        let s = FRAC_1_SQRT_2 as f32;
        let ipdopd_sin: [f32; 8] = [0.0, s, 1.0, s, 0.0, -s, -1.0, -s];
        let ipdopd_cos: [f32; 8] = [1.0, s, 0.0, -s, -1.0, -s, 0.0, s];
        // double literals in a float array
        let iid_par_dequant: [f32; 46] = [
            // iid_par_dequant_default
            0.05623413251903f64 as f32,
            0.12589254117942f64 as f32,
            0.19952623149689f64 as f32,
            0.31622776601684f64 as f32,
            0.44668359215096f64 as f32,
            0.63095734448019f64 as f32,
            0.79432823472428f64 as f32,
            1.0,
            1.25892541179417f64 as f32,
            1.58489319246111f64 as f32,
            2.23872113856834f64 as f32,
            3.16227766016838f64 as f32,
            5.01187233627272f64 as f32,
            7.94328234724282f64 as f32,
            17.7827941003892f64 as f32,
            // iid_par_dequant_fine
            0.00316227766017f64 as f32,
            0.00562341325190f64 as f32,
            0.01f64 as f32,
            0.01778279410039f64 as f32,
            0.03162277660168f64 as f32,
            0.05623413251903f64 as f32,
            0.07943282347243f64 as f32,
            0.11220184543020f64 as f32,
            0.15848931924611f64 as f32,
            0.22387211385683f64 as f32,
            0.31622776601684f64 as f32,
            0.39810717055350f64 as f32,
            0.50118723362727f64 as f32,
            0.63095734448019f64 as f32,
            0.79432823472428f64 as f32,
            1.0,
            1.25892541179417f64 as f32,
            1.58489319246111f64 as f32,
            1.99526231496888f64 as f32,
            2.51188643150958f64 as f32,
            3.16227766016838f64 as f32,
            4.46683592150963f64 as f32,
            6.30957344480193f64 as f32,
            8.91250938133745f64 as f32,
            12.5892541179417f64 as f32,
            17.7827941003892f64 as f32,
            31.6227766016838f64 as f32,
            56.2341325190349f64 as f32,
            100.0,
            177.827941003892f64 as f32,
            316.227766016837f64 as f32,
        ];
        let icc_invq: [f32; 8] = [1.0, 0.937f64 as f32, 0.84118f64 as f32, 0.60092f64 as f32, 0.36764f64 as f32, 0.0, -0.589f64 as f32, -1.0];
        let acos_icc_invq: [f32; 8] = [0.0, 0.35685527f64 as f32, 0.57133466f64 as f32, 0.92614472f64 as f32, 1.1943263f64 as f32, (PI / 2.0) as f32, 2.2006171f64 as f32, PI as f32];
        const F_CENTER_20: [i8; 10] = [-3, -1, 1, 3, 5, 7, 10, 14, 18, 22];
        const F_CENTER_34: [i8; 32] = [2, 6, 10, 14, 18, 22, 26, 30, 34, -10, -6, -2, 51, 57, 15, 21, 27, 33, 39, 45, 54, 66, 78, 42, 102, 66, 78, 90, 102, 114, 126, 90];
        const FRACTIONAL_DELAY_LINKS: [f32; 3] = [0.43, 0.75, 0.347];
        const FRACTIONAL_DELAY_GAIN: f32 = 0.39;
        const G0_Q8: [f32; 7] = [0.00746082949812, 0.02270420949825, 0.04546865930473, 0.07266113929591, 0.09885108575264, 0.11793710567217, 0.125];
        const G0_Q12: [f32; 7] = [0.04081179924692, 0.03812810994926, 0.05144908135699, 0.06399831151592, 0.07428313801106, 0.08100347892914, 0.08333333333333];
        const G1_Q8: [f32; 7] = [0.01565675600122, 0.03752716391991, 0.05417891378782, 0.08417044116767, 0.10307344158036, 0.12222452249753, 0.125];
        const G2_Q4: [f32; 7] = [-0.05908211155639, -0.04871498374946, 0.0, 0.07778723915851, 0.16486303567403, 0.23279856662996, 0.25];

        let mut t = Box::new(Tables {
            pd_re_smooth: [0.0; 512],
            pd_im_smooth: [0.0; 512],
            ha: [[[0.0; 4]; 8]; 46],
            hb: [[[0.0; 4]; 8]; 46],
            f20_0_8: [[[0.0; 2]; 8]; 8],
            f34_0_12: [[[0.0; 2]; 8]; 12],
            f34_1_8: [[[0.0; 2]; 8]; 8],
            f34_2_4: [[[0.0; 2]; 8]; 4],
            q_fract_allpass: [[[[0.0; 2]; 3]; 50]; 2],
            phi_fract: [[[0.0; 2]; 50]; 2],
        });
        for pd0 in 0..8 {
            let (pd0_re, pd0_im) = (ipdopd_cos[pd0], ipdopd_sin[pd0]);
            for pd1 in 0..8 {
                let (pd1_re, pd1_im) = (ipdopd_cos[pd1], ipdopd_sin[pd1]);
                for pd2 in 0..8 {
                    let (pd2_re, pd2_im) = (ipdopd_cos[pd2], ipdopd_sin[pd2]);
                    let re_smooth = 0.25f32 * pd0_re + 0.5f32 * pd1_re + pd2_re;
                    let im_smooth = 0.25f32 * pd0_im + 0.5f32 * pd1_im + pd2_im;
                    let pd_mag = (1.0 / (im_smooth as f64).hypot(re_smooth as f64)) as f32;
                    t.pd_re_smooth[pd0 * 64 + pd1 * 8 + pd2] = re_smooth * pd_mag;
                    t.pd_im_smooth[pd0 * 64 + pd1 * 8 + pd2] = im_smooth * pd_mag;
                }
            }
        }
        for iid in 0..46 {
            let c = iid_par_dequant[iid]; // Linear Inter-channel Intensity Difference
            let c1 = SQRT_2 as f32 / (1.0f32 + c * c).sqrt();
            let c2 = c * c1;
            for icc in 0..8 {
                {
                    let alpha = 0.5f32 * acos_icc_invq[icc];
                    let beta = alpha * (c1 - c2) * FRAC_1_SQRT_2 as f32;
                    t.ha[iid][icc] = [c2 * (beta + alpha).cos(), c1 * (beta - alpha).cos(), c2 * (beta + alpha).sin(), c1 * (beta - alpha).sin()];
                }
                {
                    let rho = ffmax(icc_invq[icc], 0.05);
                    let mut alpha = 0.5f32 * (2.0f32 * c * rho).atan2(c * c - 1.0);
                    let mut mu = c + 1.0f32 / c;
                    mu = (1.0f32 + (4.0f32 * rho * rho - 4.0) / (mu * mu)).sqrt();
                    let gamma = ((1.0f32 - mu) / (1.0f32 + mu)).sqrt().atan();
                    if alpha < 0.0 {
                        alpha = (alpha as f64 + PI / 2.0) as f32;
                    }
                    let (alpha_c, alpha_s) = (alpha.cos() as f64, alpha.sin() as f64);
                    let (gamma_c, gamma_s) = (gamma.cos() as f64, gamma.sin() as f64);
                    t.hb[iid][icc] = [(SQRT_2 * alpha_c * gamma_c) as f32, (SQRT_2 * alpha_s * gamma_c) as f32, (-SQRT_2 * alpha_s * gamma_s) as f32, (SQRT_2 * alpha_c * gamma_s) as f32];
                }
            }
        }
        for is34 in 0..2 {
            for k in 0..NR_ALLPASS_BANDS[is34] {
                let f_center: f64 = if is34 == 0 {
                    if k < F_CENTER_20.len() { F_CENTER_20[k] as f64 * 0.125 } else { (k as f32 - 6.5f32) as f64 }
                } else if k < F_CENTER_34.len() {
                    F_CENTER_34[k] as f64 / 24.0
                } else {
                    (k as f32 - 26.5f32) as f64
                };
                for m in 0..PS_AP_LINKS {
                    let theta = -PI * FRACTIONAL_DELAY_LINKS[m] as f64 * f_center;
                    t.q_fract_allpass[is34][k][m] = [theta.cos() as f32, theta.sin() as f32];
                }
                let theta = -PI * FRACTIONAL_DELAY_GAIN as f64 * f_center;
                t.phi_fract[is34][k] = [theta.cos() as f32, theta.sin() as f32];
            }
        }
        make_filters_from_proto(&mut t.f20_0_8, &G0_Q8);
        make_filters_from_proto(&mut t.f34_0_12, &G0_Q12);
        make_filters_from_proto(&mut t.f34_1_8, &G1_Q8);
        make_filters_from_proto(&mut t.f34_2_4, &G2_Q4);
        t
    })
}

/// `PSContext` (with its `PSCommonContext`).
pub(super) struct PsContext {
    start: bool,
    enable_iid: bool,
    iid_quant: usize,
    nr_iid_par: usize,
    nr_ipdopd_par: usize,
    enable_icc: bool,
    icc_mode: u32,
    nr_icc_par: usize,
    enable_ext: bool,
    frame_class: usize,
    num_env_old: usize,
    num_env: usize,
    enable_ipdopd: bool,
    border_position: [i32; PS_MAX_NUM_ENV + 1],
    /// Inter-channel Intensity Difference Parameters.
    iid_par: [[i8; PS_MAX_NR_IIDICC]; PS_MAX_NUM_ENV],
    /// Inter-Channel Coherence Parameters.
    icc_par: [[i8; PS_MAX_NR_IIDICC]; PS_MAX_NUM_ENV],
    /// Inter-channel Phase Difference Parameters (iid/icc sized).
    ipd_par: [[i8; PS_MAX_NR_IIDICC]; PS_MAX_NUM_ENV],
    /// Overall Phase Difference Parameters.
    opd_par: [[i8; PS_MAX_NR_IIDICC]; PS_MAX_NUM_ENV],
    is34bands: bool,
    is34bands_old: bool,

    in_buf: [[[f32; 2]; 44]; 5],
    delay: Box<[[[f32; 2]; PS_QMF_TIME_SLOTS + PS_MAX_DELAY]; PS_MAX_SSB]>,
    ap_delay: Box<[[[[f32; 2]; PS_QMF_TIME_SLOTS + PS_MAX_AP_DELAY]; PS_AP_LINKS]; PS_MAX_AP_BANDS]>,
    peak_decay_nrg: [f32; 34],
    power_smooth: [f32; 34],
    peak_decay_diff_smooth: [f32; 34],
    h11: [[[f32; PS_MAX_NR_IIDICC]; PS_MAX_NUM_ENV + 1]; 2],
    h12: [[[f32; PS_MAX_NR_IIDICC]; PS_MAX_NUM_ENV + 1]; 2],
    h21: [[[f32; PS_MAX_NR_IIDICC]; PS_MAX_NUM_ENV + 1]; 2],
    h22: [[[f32; PS_MAX_NR_IIDICC]; PS_MAX_NUM_ENV + 1]; 2],
    lbuf: Box<[[[f32; 2]; 32]; 91]>,
    rbuf: Box<[[[f32; 2]; 32]; 91]>,
    opd_hist: [i8; PS_MAX_NR_IIDICC],
    ipd_hist: [i8; PS_MAX_NR_IIDICC],
}

/// The per-element reader of `READ_PAR_DATA`.
#[derive(Clone, Copy, PartialEq)]
enum Par {
    Iid,
    Icc,
    IpdOpd,
}

impl PsContext {
    /// The zeroed context of `av_mallocz` + `ff_ps_ctx_init`.
    pub(super) fn new() -> PsContext {
        PsContext {
            start: false,
            enable_iid: false,
            iid_quant: 0,
            nr_iid_par: 0,
            nr_ipdopd_par: 0,
            enable_icc: false,
            icc_mode: 0,
            nr_icc_par: 0,
            enable_ext: false,
            frame_class: 0,
            num_env_old: 0,
            num_env: 0,
            enable_ipdopd: false,
            border_position: [0; PS_MAX_NUM_ENV + 1],
            iid_par: [[0; PS_MAX_NR_IIDICC]; PS_MAX_NUM_ENV],
            icc_par: [[0; PS_MAX_NR_IIDICC]; PS_MAX_NUM_ENV],
            ipd_par: [[0; PS_MAX_NR_IIDICC]; PS_MAX_NUM_ENV],
            opd_par: [[0; PS_MAX_NR_IIDICC]; PS_MAX_NUM_ENV],
            is34bands: false,
            is34bands_old: false,
            in_buf: [[[0.0; 2]; 44]; 5],
            delay: Box::new([[[0.0; 2]; PS_QMF_TIME_SLOTS + PS_MAX_DELAY]; PS_MAX_SSB]),
            ap_delay: Box::new([[[[0.0; 2]; PS_QMF_TIME_SLOTS + PS_MAX_AP_DELAY]; PS_AP_LINKS]; PS_MAX_AP_BANDS]),
            peak_decay_nrg: [0.0; 34],
            power_smooth: [0.0; 34],
            peak_decay_diff_smooth: [0.0; 34],
            h11: [[[0.0; PS_MAX_NR_IIDICC]; PS_MAX_NUM_ENV + 1]; 2],
            h12: [[[0.0; PS_MAX_NR_IIDICC]; PS_MAX_NUM_ENV + 1]; 2],
            h21: [[[0.0; PS_MAX_NR_IIDICC]; PS_MAX_NUM_ENV + 1]; 2],
            h22: [[[0.0; PS_MAX_NR_IIDICC]; PS_MAX_NUM_ENV + 1]; 2],
            lbuf: Box::new([[[0.0; 2]; 32]; 91]),
            rbuf: Box::new([[[0.0; 2]; 32]; 91]),
            opd_hist: [0; PS_MAX_NR_IIDICC],
            ipd_hist: [0; PS_MAX_NR_IIDICC],
        }
    }

    /// `ps->common.start`: PS data with a header was read.
    pub(super) fn started(&self) -> bool {
        self.start
    }

    /// `read_iid_data`, `read_icc_data`, `read_ipdopd_data`: one envelope's parameters; Err
    /// for an illegal value.
    fn read_par_data(&mut self, gb: &mut Bits, which: Par, opd: bool, table_idx: usize, e: usize, dt: bool) -> Result<(), ()> {
        let vlc = &vlc_ps()[table_idx];
        let (num, mask) = match which {
            Par::Iid => (self.nr_iid_par, 0),
            Par::Icc => (self.nr_icc_par, 0),
            Par::IpdOpd => (self.nr_ipdopd_par, 0x07),
        };
        let lim = 7 + 8 * self.iid_quant as i32;
        let num_env_old = self.num_env_old;
        let par = match (which, opd) {
            (Par::Iid, _) => &mut self.iid_par,
            (Par::Icc, _) => &mut self.icc_par,
            (Par::IpdOpd, false) => &mut self.ipd_par,
            (Par::IpdOpd, true) => &mut self.opd_par,
        };
        let num = num.min(PS_MAX_NR_IIDICC);
        let bad = |v: i8| match which {
            Par::Iid => (v as i32).abs() > lim,
            // `> 7U` on the int8: negative values fail too
            Par::Icc => !(0..=7).contains(&v),
            Par::IpdOpd => false,
        };
        if dt {
            let e_prev = if e != 0 { e as i32 - 1 } else { num_env_old as i32 - 1 }.max(0) as usize;
            let e_prev = e_prev.min(PS_MAX_NUM_ENV - 1);
            for b in 0..num {
                let mut val = par[e_prev][b] as i32 + vlc.read_signed(gb);
                if mask != 0 {
                    val &= mask;
                }
                par[e][b] = val as i8;
                if bad(par[e][b]) {
                    // "illegal iid/icc"
                    return Err(());
                }
            }
        } else {
            let mut val = 0i32;
            for b in 0..num {
                val += vlc.read_signed(gb);
                if mask != 0 {
                    val &= mask;
                }
                par[e][b] = val as i8;
                if bad(par[e][b]) {
                    return Err(());
                }
            }
        }
        Ok(())
    }

    /// `ps_read_extension_data`: the bits read.
    fn read_extension_data(&mut self, gb: &mut Bits, ps_extension_id: u32) -> i32 {
        let count = gb.count();
        if ps_extension_id != 0 {
            return 0;
        }
        self.enable_ipdopd = gb.get1() != 0;
        if self.enable_ipdopd {
            for e in 0..self.num_env.min(PS_MAX_NUM_ENV) {
                let dt = gb.get1() != 0;
                let _ = self.read_par_data(gb, Par::IpdOpd, false, if dt { HUFF_IPD_DT } else { HUFF_IPD_DF }, e, dt);
                let dt = gb.get1() != 0;
                let _ = self.read_par_data(gb, Par::IpdOpd, true, if dt { HUFF_OPD_DT } else { HUFF_OPD_DF }, e, dt);
            }
        }
        gb.skip(1); // reserved_ps
        (gb.count() - count) as i32
    }

    /// The body of `ff_ps_read_data` up to the bits check; Err for the `goto err` paths.
    fn read_body(&mut self, gb: &mut Bits, header: bool) -> Result<(), ()> {
        if header {
            // enable_ps_header
            self.enable_iid = gb.get1() != 0;
            if self.enable_iid {
                let iid_mode = gb.get(3) as usize;
                if iid_mode > 5 {
                    // "iid_mode is reserved"
                    return Err(());
                }
                self.nr_iid_par = NR_IIDICC_PAR_TAB[iid_mode];
                self.iid_quant = (iid_mode > 2) as usize;
                self.nr_ipdopd_par = NR_IIDOPD_PAR_TAB[iid_mode];
            }
            self.enable_icc = gb.get1() != 0;
            if self.enable_icc {
                self.icc_mode = gb.get(3);
                if self.icc_mode > 5 {
                    // "icc_mode is reserved"
                    return Err(());
                }
                self.nr_icc_par = NR_IIDICC_PAR_TAB[self.icc_mode as usize];
            }
            self.enable_ext = gb.get1() != 0;
        }
        self.frame_class = gb.get1() as usize;
        self.num_env_old = self.num_env;
        self.num_env = NUM_ENV_TAB[self.frame_class][gb.get(2) as usize] as usize;
        self.border_position[0] = -1;
        if self.frame_class != 0 {
            for e in 1..=self.num_env {
                self.border_position[e] = gb.get(5) as i32;
                if self.border_position[e] < self.border_position[e - 1] {
                    // "border_position non monotone."
                    return Err(());
                }
            }
        } else {
            // ff_log2_tab[num_env] for num_env in {0, 1, 2, 4}
            let log2 = [0, 0, 1, 1, 2][self.num_env];
            for e in 1..=self.num_env {
                self.border_position[e] = ((e as i32 * NUM_QMF_SLOTS) >> log2) - 1;
            }
        }
        if self.enable_iid {
            for e in 0..self.num_env {
                let dt = gb.get1() as usize;
                self.read_par_data(gb, Par::Iid, false, HUFF_IID[2 * dt + self.iid_quant], e, dt != 0)?;
            }
        } else {
            self.iid_par = [[0; PS_MAX_NR_IIDICC]; PS_MAX_NUM_ENV];
        }
        if self.enable_icc {
            for e in 0..self.num_env {
                let dt = gb.get1() != 0;
                self.read_par_data(gb, Par::Icc, false, if dt { HUFF_ICC_DT } else { HUFF_ICC_DF }, e, dt)?;
            }
        } else {
            self.icc_par = [[0; PS_MAX_NR_IIDICC]; PS_MAX_NUM_ENV];
        }
        if self.enable_ext {
            let mut cnt = gb.get(4) as i32;
            if cnt == 15 {
                cnt += gb.get(8) as i32;
            }
            cnt *= 8;
            while cnt > 7 {
                let ps_extension_id = gb.get(2);
                cnt -= 2 + self.read_extension_data(gb, ps_extension_id);
            }
            if cnt < 0 {
                // "ps extension overflow"
                return Err(());
            }
            gb.skip(cnt as u32);
        }
        // enable_ipdopd &= !PS_BASELINE
        // Fix up envelopes
        if self.num_env == 0 || self.border_position[self.num_env] < NUM_QMF_SLOTS - 1 {
            // Create a fake envelope
            let n = self.num_env;
            let source = if n != 0 { n as i32 - 1 } else { self.num_env_old as i32 - 1 };
            if source >= 0 && source as usize != n {
                let source = (source as usize).min(PS_MAX_NUM_ENV - 1);
                if self.enable_iid {
                    self.iid_par[n] = self.iid_par[source];
                }
                if self.enable_icc {
                    self.icc_par[n] = self.icc_par[source];
                }
                if self.enable_ipdopd {
                    self.ipd_par[n] = self.ipd_par[source];
                    self.opd_par[n] = self.opd_par[source];
                }
            }
            let nr = self.nr_iid_par.min(PS_MAX_NR_IIDICC);
            if self.enable_iid {
                let lim = 7 + 8 * self.iid_quant as i32;
                if self.iid_par[n][..nr].iter().any(|&v| (v as i32).abs() > lim) {
                    // "iid_par invalid"
                    return Err(());
                }
            }
            // FFmpeg checks icc over nr_iid_par entries
            if self.enable_icc && self.icc_par[n][..nr].iter().any(|&v| v as u8 > 7) {
                // "icc_par invalid"
                return Err(());
            }
            self.num_env += 1;
            self.border_position[self.num_env] = NUM_QMF_SLOTS - 1;
        }
        self.is34bands_old = self.is34bands;
        if self.enable_iid || self.enable_icc {
            self.is34bands = (self.enable_iid && self.nr_iid_par == 34) || (self.enable_icc && self.nr_icc_par == 34);
        }
        // Baseline
        if !self.enable_ipdopd {
            self.ipd_par = [[0; PS_MAX_NR_IIDICC]; PS_MAX_NUM_ENV];
            self.opd_par = [[0; PS_MAX_NR_IIDICC]; PS_MAX_NUM_ENV];
        }
        if header {
            self.start = true;
        }
        Ok(())
    }

    /// `ff_ps_read_data`: PS data of at most `bits_left` bits; the bits used. Read from a
    /// copy of the reader: `gb` moves by the bits used.
    pub(super) fn read_data(&mut self, gb: &mut Bits, bits_left: i32) -> i32 {
        let bit_count_start = gb.count();
        let header = gb.get1() != 0;
        let ok = self.read_body(gb, header);
        let bits_consumed = (gb.count() - bit_count_start) as i32;
        gb.set_pos(bit_count_start);
        if ok.is_ok() && bits_consumed <= bits_left {
            gb.skip_long(bits_consumed as i64);
            return bits_consumed;
        }
        // an error, or "Expected to read %d PS bits actually read %d."
        self.start = false;
        gb.skip_long(bits_left as i64);
        self.iid_par = [[0; PS_MAX_NR_IIDICC]; PS_MAX_NUM_ENV];
        self.icc_par = [[0; PS_MAX_NR_IIDICC]; PS_MAX_NUM_ENV];
        self.ipd_par = [[0; PS_MAX_NR_IIDICC]; PS_MAX_NUM_ENV];
        self.opd_par = [[0; PS_MAX_NR_IIDICC]; PS_MAX_NUM_ENV];
        bits_left
    }

    /// `decorrelation`: `rbuf` from `lbuf`.
    fn decorrelation(&mut self, is34: usize) {
        let t = tables();
        let k_to_i: &[u8] = if is34 != 0 { &K_TO_I_34 } else { &K_TO_I_20 };
        const TRANSIENT_IMPACT: f32 = 1.5;
        const A_SMOOTH: f32 = 0.25; // Smoothing coefficient
        const PEAK_DECAY_FACTOR: f32 = 0.76592833836465;
        let mut power = [[0.0f32; PS_QMF_TIME_SLOTS]; 34];
        let mut transient_gain = [[0.0f32; PS_QMF_TIME_SLOTS]; 34];
        if (is34 != 0) != self.is34bands_old {
            self.peak_decay_nrg = [0.0; 34];
            self.power_smooth = [0.0; 34];
            self.peak_decay_diff_smooth = [0.0; 34];
            for d in self.delay.iter_mut() {
                *d = [[0.0; 2]; PS_QMF_TIME_SLOTS + PS_MAX_DELAY];
            }
            for d in self.ap_delay.iter_mut() {
                *d = [[[0.0; 2]; PS_QMF_TIME_SLOTS + PS_MAX_AP_DELAY]; PS_AP_LINKS];
            }
        }
        let s = &*self.lbuf;
        for k in 0..NR_BANDS[is34] {
            let i = k_to_i[k] as usize;
            // add_squares
            for n in 0..32 {
                power[i][n] += s[k][n][0] * s[k][n][0] + s[k][n][1] * s[k][n][1];
            }
        }
        // Transient detection
        for i in 0..NR_PAR_BANDS[is34] {
            for n in 0..32 {
                let decayed_peak = PEAK_DECAY_FACTOR * self.peak_decay_nrg[i];
                self.peak_decay_nrg[i] = ffmax(decayed_peak, power[i][n]);
                self.power_smooth[i] += A_SMOOTH * (power[i][n] - self.power_smooth[i]);
                self.peak_decay_diff_smooth[i] += A_SMOOTH * (self.peak_decay_nrg[i] - power[i][n] - self.peak_decay_diff_smooth[i]);
                let denom = TRANSIENT_IMPACT * self.peak_decay_diff_smooth[i];
                transient_gain[i][n] = if denom > self.power_smooth[i] { self.power_smooth[i] / denom } else { 1.0 };
            }
        }
        // Decorrelation and transient reduction
        let out = &mut *self.rbuf;
        let mut k = 0;
        while k < NR_ALLPASS_BANDS[is34] {
            let b = k_to_i[k] as usize;
            let g = 1.0f32 - DECAY_SLOPE * (k as i32 - DECAY_CUTOFF[is34]) as f32;
            let g_decay_slope = clipf(g, 0.0, 1.0);
            let delay = &mut self.delay[k];
            delay.copy_within(32..32 + PS_MAX_DELAY, 0);
            delay[PS_MAX_DELAY..].copy_from_slice(&s[k]);
            for ap in self.ap_delay[k].iter_mut() {
                ap.copy_within(32..32 + 5, 0);
            }
            decorrelate(&mut out[k], &delay[PS_MAX_DELAY - 2..], &mut self.ap_delay[k], t.phi_fract[is34][k], &t.q_fract_allpass[is34][k], &transient_gain[b], g_decay_slope);
            k += 1;
        }
        while k < NR_BANDS[is34] {
            let i = k_to_i[k] as usize;
            let delay = &mut self.delay[k];
            delay.copy_within(32..32 + PS_MAX_DELAY, 0);
            delay[PS_MAX_DELAY..].copy_from_slice(&s[k]);
            // H = delay 14, then delay 1
            let d = if k < SHORT_DELAY_BAND[is34] { 14 } else { 1 };
            // mul_pair_single
            for n in 0..32 {
                out[k][n][0] = delay[PS_MAX_DELAY - d + n][0] * transient_gain[i][n];
                out[k][n][1] = delay[PS_MAX_DELAY - d + n][1] * transient_gain[i][n];
            }
            k += 1;
        }
    }

    /// `stereo_processing` of `lbuf` (s) and `rbuf` (d).
    fn stereo_processing(&mut self, is34: usize) {
        let t = tables();
        let k_to_i: &[u8] = if is34 != 0 { &K_TO_I_34 } else { &K_TO_I_20 };
        let h_lut = if self.icc_mode < 3 { &t.ha } else { &t.hb };
        let mut iid_mapped_buf = [[0i8; PS_MAX_NR_IIDICC]; PS_MAX_NUM_ENV];
        let mut icc_mapped_buf = [[0i8; PS_MAX_NR_IIDICC]; PS_MAX_NUM_ENV];
        let mut ipd_mapped_buf = [[0i8; PS_MAX_NR_IIDICC]; PS_MAX_NUM_ENV];
        let mut opd_mapped_buf = [[0i8; PS_MAX_NR_IIDICC]; PS_MAX_NUM_ENV];
        let num_env = self.num_env.min(PS_MAX_NUM_ENV);
        // Remapping
        if self.num_env_old != 0 {
            let old = self.num_env_old.min(PS_MAX_NUM_ENV);
            for h in [&mut self.h11, &mut self.h12, &mut self.h21, &mut self.h22] {
                h[0][0] = h[0][old];
                h[1][0] = h[1][old];
            }
        }
        let remap = if is34 != 0 { remap34 } else { remap20 };
        let iid_mapped = remap(&mut iid_mapped_buf, &self.iid_par, self.nr_iid_par, num_env, true);
        let icc_mapped = remap(&mut icc_mapped_buf, &self.icc_par, self.nr_icc_par, num_env, true);
        let (ipd_mapped, opd_mapped) = if self.enable_ipdopd {
            (remap(&mut ipd_mapped_buf, &self.ipd_par, self.nr_ipdopd_par, num_env, false), remap(&mut opd_mapped_buf, &self.opd_par, self.nr_ipdopd_par, num_env, false))
        } else {
            (&ipd_mapped_buf, &opd_mapped_buf)
        };
        if is34 != 0 && !self.is34bands_old {
            for h in [&mut self.h11, &mut self.h12, &mut self.h21, &mut self.h22] {
                map_val_20_to_34(&mut h[0][0]);
                map_val_20_to_34(&mut h[1][0]);
            }
            self.ipd_hist[..PS_MAX_NR_IPDOPD].fill(0);
            self.opd_hist[..PS_MAX_NR_IPDOPD].fill(0);
        } else if is34 == 0 && self.is34bands_old {
            for h in [&mut self.h11, &mut self.h12, &mut self.h21, &mut self.h22] {
                map_val_34_to_20(&mut h[0][0]);
                map_val_34_to_20(&mut h[1][0]);
            }
            self.ipd_hist[..PS_MAX_NR_IPDOPD].fill(0);
            self.opd_hist[..PS_MAX_NR_IPDOPD].fill(0);
        }
        // Mixing
        let iid_off = 7 + 23 * self.iid_quant as i32;
        for e in 0..num_env {
            for b in 0..NR_PAR_BANDS[is34] {
                let row = &h_lut[(iid_mapped[e][b] as i32 + iid_off).clamp(0, 45) as usize][(icc_mapped[e][b] as u8 as usize).min(7)];
                let (mut h11, mut h12, mut h21, mut h22) = (row[0], row[1], row[2], row[3]);
                if self.enable_ipdopd && b < NR_IPDOPD_BANDS[is34] {
                    // The spec says to only run this smoother when enable_ipdopd is set but the
                    // reference decoder appears to run it constantly
                    let opd_idx = (self.opd_hist[b] as i32 * 8 + opd_mapped[e][b] as i32).clamp(0, 511) as usize;
                    let ipd_idx = (self.ipd_hist[b] as i32 * 8 + ipd_mapped[e][b] as i32).clamp(0, 511) as usize;
                    let (opd_re, opd_im) = (t.pd_re_smooth[opd_idx], t.pd_im_smooth[opd_idx]);
                    let (ipd_re, ipd_im) = (t.pd_re_smooth[ipd_idx], t.pd_im_smooth[ipd_idx]);
                    self.opd_hist[b] = (opd_idx & 0x3F) as i8;
                    self.ipd_hist[b] = (ipd_idx & 0x3F) as i8;
                    let ipd_adj_re = opd_re * ipd_re + opd_im * ipd_im;
                    let ipd_adj_im = opd_im * ipd_re - opd_re * ipd_im;
                    let h11i = h11 * opd_im;
                    h11 *= opd_re;
                    let h12i = h12 * ipd_adj_im;
                    h12 *= ipd_adj_re;
                    let h21i = h21 * opd_im;
                    h21 *= opd_re;
                    let h22i = h22 * ipd_adj_im;
                    h22 *= ipd_adj_re;
                    self.h11[1][e + 1][b] = h11i;
                    self.h12[1][e + 1][b] = h12i;
                    self.h21[1][e + 1][b] = h21i;
                    self.h22[1][e + 1][b] = h22i;
                }
                self.h11[0][e + 1][b] = h11;
                self.h12[0][e + 1][b] = h12;
                self.h21[0][e + 1][b] = h21;
                self.h22[0][e + 1][b] = h22;
            }
            let start = self.border_position[e];
            let stop = self.border_position[e + 1];
            let width = 1.0f32 / (if stop - start != 0 { stop - start } else { 1 }) as f32;
            for k in 0..NR_BANDS[is34] {
                let b = k_to_i[k] as usize;
                let mut h = [[0.0f32; 4]; 2];
                let mut h_step = [[0.0f32; 4]; 2];
                let hs = [&self.h11, &self.h12, &self.h21, &self.h22];
                for j in 0..4 {
                    h[0][j] = hs[j][0][e][b];
                }
                if self.enable_ipdopd {
                    let neg = (is34 != 0 && (9..=13).contains(&k)) || (is34 == 0 && k <= 1);
                    for j in 0..4 {
                        h[1][j] = if neg { -hs[j][1][e][b] } else { hs[j][1][e][b] };
                    }
                }
                // Interpolation
                for j in 0..4 {
                    h_step[0][j] = (hs[j][0][e + 1][b] - h[0][j]) * width;
                }
                if self.enable_ipdopd {
                    for j in 0..4 {
                        h_step[1][j] = (hs[j][1][e + 1][b] - h[1][j]) * width;
                    }
                }
                if stop - start != 0 {
                    // l[k] + 1 + start; start >= -1, stop <= 31
                    let from = (1 + start).clamp(0, 32) as usize;
                    let len = ((stop - start).max(0) as usize).min(32 - from);
                    let l = &mut self.lbuf[k][from..from + len];
                    let r = &mut self.rbuf[k][from..from + len];
                    if self.enable_ipdopd {
                        stereo_interpolate_ipdopd(l, r, &h, &h_step);
                    } else {
                        stereo_interpolate(l, r, &h, &h_step);
                    }
                }
            }
        }
    }

    /// `ff_ps_apply`: makes the right channel's QMF samples `r` from the left's `l` (both
    /// replaced) for the SBR bands below `top`.
    pub(super) fn apply(&mut self, l: &mut [[[f32; 64]; 38]; 2], r: &mut [[[f32; 64]; 38]; 2], top: i32) {
        let len = 32;
        let is34 = self.is34bands as usize;
        let top = (top + NR_BANDS[is34] as i32 - 64).clamp(0, NR_BANDS[is34] as i32) as usize;
        for d in &mut self.delay[top..NR_BANDS[is34]] {
            *d = [[0.0; 2]; PS_QMF_TIME_SLOTS + PS_MAX_DELAY];
        }
        if top < NR_ALLPASS_BANDS[is34] {
            for d in &mut self.ap_delay[top..NR_ALLPASS_BANDS[is34]] {
                *d = [[[0.0; 2]; PS_QMF_TIME_SLOTS + PS_MAX_AP_DELAY]; PS_AP_LINKS];
            }
        }
        hybrid_analysis(&mut self.lbuf, &mut self.in_buf, l, is34 != 0, len);
        self.decorrelation(is34);
        self.stereo_processing(is34);
        hybrid_synthesis(l, &self.lbuf, is34 != 0, len);
        hybrid_synthesis(r, &self.rbuf, is34 != 0, len);
    }
}

/// `av_clipf`.
fn clipf(a: f32, amin: f32, amax: f32) -> f32 {
    if a < amin {
        amin
    } else if a > amax {
        amax
    } else {
        a
    }
}

/// `ps_decorrelate_c` over 32 slots.
fn decorrelate(
    out: &mut [[f32; 2]; 32],
    delay: &[[f32; 2]],
    ap_delay: &mut [[[f32; 2]; PS_QMF_TIME_SLOTS + PS_MAX_AP_DELAY]; PS_AP_LINKS],
    phi_fract: [f32; 2],
    q_fract: &[[f32; 2]; 3],
    transient_gain: &[f32; 32],
    g_decay_slope: f32,
) {
    const A: [f32; 3] = [0.65143905753106, 0.56471812200776, 0.48954165955695];
    let ag: [f32; 3] = std::array::from_fn(|m| A[m] * g_decay_slope);
    for n in 0..32 {
        let mut in_re = delay[n][0] * phi_fract[0] - delay[n][1] * phi_fract[1];
        let mut in_im = delay[n][0] * phi_fract[1] + delay[n][1] * phi_fract[0];
        for m in 0..PS_AP_LINKS {
            let a_re = ag[m] * in_re;
            let a_im = ag[m] * in_im;
            let link_delay_re = ap_delay[m][n + 2 - m][0];
            let link_delay_im = ap_delay[m][n + 2 - m][1];
            let fractional_delay_re = q_fract[m][0];
            let fractional_delay_im = q_fract[m][1];
            let apd_re = in_re;
            let apd_im = in_im;
            in_re = link_delay_re * fractional_delay_re - link_delay_im * fractional_delay_im;
            in_re -= a_re;
            in_im = link_delay_re * fractional_delay_im + link_delay_im * fractional_delay_re;
            in_im -= a_im;
            ap_delay[m][n + 5][0] = apd_re + ag[m] * in_re;
            ap_delay[m][n + 5][1] = apd_im + ag[m] * in_im;
        }
        out[n][0] = transient_gain[n] * in_re;
        out[n][1] = transient_gain[n] * in_im;
    }
}

/// `ps_stereo_interpolate_c` (l is s, r is d).
fn stereo_interpolate(l: &mut [[f32; 2]], r: &mut [[f32; 2]], h: &[[f32; 4]; 2], h_step: &[[f32; 4]; 2]) {
    let [mut h0, mut h1, mut h2, mut h3] = h[0];
    let [hs0, hs1, hs2, hs3] = h_step[0];
    for (l, r) in l.iter_mut().zip(r.iter_mut()) {
        let (l_re, l_im, r_re, r_im) = (l[0], l[1], r[0], r[1]);
        h0 += hs0;
        h1 += hs1;
        h2 += hs2;
        h3 += hs3;
        l[0] = h0 * l_re + h2 * r_re;
        l[1] = h0 * l_im + h2 * r_im;
        r[0] = h1 * l_re + h3 * r_re;
        r[1] = h1 * l_im + h3 * r_im;
    }
}

/// `ps_stereo_interpolate_ipdopd_c`.
fn stereo_interpolate_ipdopd(l: &mut [[f32; 2]], r: &mut [[f32; 2]], h: &[[f32; 4]; 2], h_step: &[[f32; 4]; 2]) {
    let [mut h00, mut h01, mut h02, mut h03] = h[0];
    let [mut h10, mut h11, mut h12, mut h13] = h[1];
    let [hs00, hs01, hs02, hs03] = h_step[0];
    let [hs10, hs11, hs12, hs13] = h_step[1];
    for (l, r) in l.iter_mut().zip(r.iter_mut()) {
        let (l_re, l_im, r_re, r_im) = (l[0], l[1], r[0], r[1]);
        h00 += hs00;
        h01 += hs01;
        h02 += hs02;
        h03 += hs03;
        h10 += hs10;
        h11 += hs11;
        h12 += hs12;
        h13 += hs13;
        // AAC_MSUB30_V8 / AAC_MADD30_V8
        l[0] = h00 * l_re + h02 * r_re - h10 * l_im - h12 * r_im;
        l[1] = h00 * l_im + h02 * r_im + h10 * l_re + h12 * r_re;
        r[0] = h01 * l_re + h03 * r_re - h11 * l_im - h13 * r_im;
        r[1] = h01 * l_im + h03 * r_im + h11 * l_re + h13 * r_re;
    }
}

/// `ps_hybrid_analysis_c`: `n` filters of `filter` on `input[0..13]`; output `q` goes to
/// `out[q * stride]`.
fn hybrid_analysis_c(out: &mut [[f32; 2]], input: &[[f32; 2]], filter: &[[[f32; 2]; 8]], stride: usize) {
    let mut inre0 = [0.0f32; 6];
    let mut inre1 = [0.0f32; 6];
    let mut inim0 = [0.0f32; 6];
    let mut inim1 = [0.0f32; 6];
    for j in 0..6 {
        inre0[j] = input[j][0] + input[12 - j][0];
        inre1[j] = input[j][1] - input[12 - j][1];
        inim0[j] = input[j][1] + input[12 - j][1];
        inim1[j] = input[j][0] - input[12 - j][0];
    }
    for (i, f) in filter.iter().enumerate() {
        let mut sum_re = f[6][0] * input[6][0];
        let mut sum_im = f[6][0] * input[6][1];
        for j in 0..6 {
            sum_re += f[j][0] * inre0[j] - f[j][1] * inre1[j];
            sum_im += f[j][0] * inim0[j] + f[j][1] * inim1[j];
        }
        out[i * stride] = [sum_re, sum_im];
    }
}

/// `hybrid2_re` into `out[0]` and `out[1]`.
fn hybrid2_re(input: &[[f32; 2]], out: &mut [[[f32; 2]; 32]], filter: &[f32; 7], len: usize, reverse: bool) {
    let (rv, nrv) = (reverse as usize, !reverse as usize);
    for i in 0..len {
        let inp = &input[i..];
        let re_in = filter[6] * inp[6][0]; // real inphase
        let mut re_op = 0.0f32; // real out of phase
        let im_in = filter[6] * inp[6][1]; // imag inphase
        let mut im_op = 0.0f32; // imag out of phase
        for j in (0..6).step_by(2) {
            re_op += filter[j + 1] * (inp[j + 1][0] + inp[12 - j - 1][0]);
            im_op += filter[j + 1] * (inp[j + 1][1] + inp[12 - j - 1][1]);
        }
        out[rv][i] = [re_in + re_op, im_in + im_op];
        out[nrv][i] = [re_in - re_op, im_in - im_op];
    }
}

/// `hybrid_analysis`: the hybrid subbands of `l` (the first 3 or 5 QMF bands split) in `out`.
fn hybrid_analysis(out: &mut [[[f32; 2]; 32]; 91], in_buf: &mut [[[f32; 2]; 44]; 5], l: &[[[f32; 64]; 38]; 2], is34: bool, len: usize) {
    let t = tables();
    for i in 0..5 {
        for j in 0..38 {
            in_buf[i][j + 6] = [l[0][j][i], l[1][j][i]];
        }
    }
    let ileave_from = if is34 {
        // hybrid4_8_12_cx
        for (band, start, filter) in [(0, 0, &t.f34_0_12[..]), (1, 12, &t.f34_1_8[..]), (2, 20, &t.f34_2_4[..]), (3, 24, &t.f34_2_4[..]), (4, 28, &t.f34_2_4[..])] {
            let n = filter.len();
            for i in 0..len {
                let mut tmp = [[0.0f32; 2]; 12];
                hybrid_analysis_c(&mut tmp, &in_buf[band][i..], filter, 1);
                for q in 0..n {
                    out[start + q][i] = tmp[q];
                }
            }
        }
        (27, 5)
    } else {
        // hybrid6_cx
        for i in 0..len {
            let mut temp = [[0.0f32; 2]; 8];
            hybrid_analysis_c(&mut temp, &in_buf[0][i..], &t.f20_0_8, 1);
            out[0][i] = temp[6];
            out[1][i] = temp[7];
            out[2][i] = temp[0];
            out[3][i] = temp[1];
            out[4][i] = [temp[2][0] + temp[5][0], temp[2][1] + temp[5][1]];
            out[5][i] = [temp[3][0] + temp[4][0], temp[3][1] + temp[4][1]];
        }
        hybrid2_re(&in_buf[1], &mut out[6..8], &G1_Q2, len, true);
        hybrid2_re(&in_buf[2], &mut out[8..10], &G1_Q2, len, false);
        (7, 3)
    };
    // hybrid_analysis_ileave
    let (off, from) = ileave_from;
    for i in from..64 {
        for j in 0..len {
            out[off + i][j] = [l[0][j][i], l[1][j][i]];
        }
    }
    // update in_buf
    for b in in_buf.iter_mut() {
        b.copy_within(32..38, 0);
    }
}

/// `hybrid_synthesis`: QMF samples `out` from the hybrid subbands `input`.
fn hybrid_synthesis(out: &mut [[[f32; 64]; 38]; 2], input: &[[[f32; 2]; 32]; 91], is34: bool, len: usize) {
    let (off, from);
    if is34 {
        for n in 0..len {
            for c in 0..2 {
                let o = &mut out[c][n];
                o[..5].fill(0.0);
                for i in 0..12 {
                    o[0] += input[i][n][c];
                }
                for i in 0..8 {
                    o[1] += input[12 + i][n][c];
                }
                for i in 0..4 {
                    o[2] += input[20 + i][n][c];
                    o[3] += input[24 + i][n][c];
                    o[4] += input[28 + i][n][c];
                }
            }
        }
        (off, from) = (27, 5);
    } else {
        for n in 0..len {
            for c in 0..2 {
                out[c][n][0] = input[0][n][c] + input[1][n][c] + input[2][n][c] + input[3][n][c] + input[4][n][c] + input[5][n][c];
                out[c][n][1] = input[6][n][c] + input[7][n][c];
                out[c][n][2] = input[8][n][c] + input[9][n][c];
            }
        }
        (off, from) = (7, 3);
    }
    // hybrid_synthesis_deint
    for i in from..64 {
        for n in 0..len {
            out[0][n][i] = input[off + i][n][0];
            out[1][n][i] = input[off + i][n][1];
        }
    }
}

type Pars = [[i8; PS_MAX_NR_IIDICC]; PS_MAX_NUM_ENV];

/// `remap34`: the parameters in 34 bands (`par` itself when already so).
fn remap34<'a>(mapped: &'a mut Pars, par: &'a Pars, num_par: usize, num_env: usize, full: bool) -> &'a Pars {
    if num_par == 20 || num_par == 11 {
        for e in 0..num_env {
            map_idx_20_to_34(&mut mapped[e], &par[e], full);
        }
        mapped
    } else if num_par == 10 || num_par == 5 {
        for e in 0..num_env {
            map_idx_10_to_34(&mut mapped[e], &par[e], full);
        }
        mapped
    } else {
        par
    }
}

/// `remap20`: the parameters in 20 bands (`par` itself when already so).
fn remap20<'a>(mapped: &'a mut Pars, par: &'a Pars, num_par: usize, num_env: usize, full: bool) -> &'a Pars {
    if num_par == 34 || num_par == 17 {
        for e in 0..num_env {
            map_idx_34_to_20(&mut mapped[e], &par[e], full);
        }
        mapped
    } else if num_par == 10 || num_par == 5 {
        for e in 0..num_env {
            map_idx_10_to_20(&mut mapped[e], &par[e], full);
        }
        mapped
    } else {
        par
    }
}

fn map_idx_10_to_20(m: &mut [i8; 34], par: &[i8; 34], full: bool) {
    let mut b: i32 = if full {
        9
    } else {
        m[10] = 0;
        4
    };
    while b >= 0 {
        let v = par[b as usize];
        m[2 * b as usize + 1] = v;
        m[2 * b as usize] = v;
        b -= 1;
    }
}

fn map_idx_34_to_20(m: &mut [i8; 34], par: &[i8; 34], full: bool) {
    let p = |i: usize| par[i] as i32;
    m[0] = ((2 * p(0) + p(1)) / 3) as i8;
    m[1] = ((p(1) + 2 * p(2)) / 3) as i8;
    m[2] = ((2 * p(3) + p(4)) / 3) as i8;
    m[3] = ((p(4) + 2 * p(5)) / 3) as i8;
    m[4] = ((p(6) + p(7)) / 2) as i8;
    m[5] = ((p(8) + p(9)) / 2) as i8;
    m[6] = par[10];
    m[7] = par[11];
    m[8] = ((p(12) + p(13)) / 2) as i8;
    m[9] = ((p(14) + p(15)) / 2) as i8;
    m[10] = par[16];
    if full {
        m[11] = par[17];
        m[12] = par[18];
        m[13] = par[19];
        m[14] = ((p(20) + p(21)) / 2) as i8;
        m[15] = ((p(22) + p(23)) / 2) as i8;
        m[16] = ((p(24) + p(25)) / 2) as i8;
        m[17] = ((p(26) + p(27)) / 2) as i8;
        m[18] = ((p(28) + p(29) + p(30) + p(31)) / 4) as i8;
        m[19] = ((p(32) + p(33)) / 2) as i8;
    }
}

fn map_val_34_to_20(par: &mut [f32; 34]) {
    let half = |x: f32, y: f32| (x + y) * 0.5f32;
    par[0] = (2.0 * par[0] + par[1]) * 0.33333333f32;
    par[1] = (par[1] + 2.0 * par[2]) * 0.33333333f32;
    par[2] = (2.0 * par[3] + par[4]) * 0.33333333f32;
    par[3] = (par[4] + 2.0 * par[5]) * 0.33333333f32;
    par[4] = half(par[6], par[7]);
    par[5] = half(par[8], par[9]);
    par[6] = par[10];
    par[7] = par[11];
    par[8] = half(par[12], par[13]);
    par[9] = half(par[14], par[15]);
    par[10] = par[16];
    par[11] = par[17];
    par[12] = par[18];
    par[13] = par[19];
    par[14] = half(par[20], par[21]);
    par[15] = half(par[22], par[23]);
    par[16] = half(par[24], par[25]);
    par[17] = half(par[26], par[27]);
    par[18] = (par[28] + par[29] + par[30] + par[31]) * 0.25f32;
    par[19] = half(par[32], par[33]);
}

fn map_idx_10_to_34(m: &mut [i8; 34], par: &[i8; 34], full: bool) {
    if full {
        m[28..34].fill(par[9]);
        m[24..28].fill(par[8]);
        m[20..24].fill(par[7]);
        m[18..20].fill(par[6]);
        m[16..18].fill(par[5]);
    } else {
        m[16] = 0;
    }
    m[12..16].fill(par[4]);
    m[10..12].fill(par[3]);
    m[6..10].fill(par[2]);
    m[3..6].fill(par[1]);
    m[0..3].fill(par[0]);
}

fn map_idx_20_to_34(m: &mut [i8; 34], par: &[i8; 34], full: bool) {
    if full {
        m[33] = par[19];
        m[32] = par[19];
        m[31] = par[18];
        m[30] = par[18];
        m[29] = par[18];
        m[28] = par[18];
        m[27] = par[17];
        m[26] = par[17];
        m[25] = par[16];
        m[24] = par[16];
        m[23] = par[15];
        m[22] = par[15];
        m[21] = par[14];
        m[20] = par[14];
        m[19] = par[13];
        m[18] = par[12];
        m[17] = par[11];
    }
    m[16] = par[10];
    m[15] = par[9];
    m[14] = par[9];
    m[13] = par[8];
    m[12] = par[8];
    m[11] = par[7];
    m[10] = par[6];
    m[9] = par[5];
    m[8] = par[5];
    m[7] = par[4];
    m[6] = par[4];
    m[5] = par[3];
    m[4] = ((par[2] as i32 + par[3] as i32) / 2) as i8;
    m[3] = par[2];
    m[2] = par[1];
    m[1] = ((par[0] as i32 + par[1] as i32) / 2) as i8;
    m[0] = par[0];
}

fn map_val_20_to_34(par: &mut [f32; 34]) {
    let half = |x: f32, y: f32| (x + y) * 0.5f32;
    par[33] = par[19];
    par[32] = par[19];
    par[31] = par[18];
    par[30] = par[18];
    par[29] = par[18];
    par[28] = par[18];
    par[27] = par[17];
    par[26] = par[17];
    par[25] = par[16];
    par[24] = par[16];
    par[23] = par[15];
    par[22] = par[15];
    par[21] = par[14];
    par[20] = par[14];
    par[19] = par[13];
    par[18] = par[12];
    par[17] = par[11];
    par[16] = par[10];
    par[15] = par[9];
    par[14] = par[9];
    par[13] = par[8];
    par[12] = par[8];
    par[11] = par[7];
    par[10] = par[6];
    par[9] = par[5];
    par[8] = par[5];
    par[7] = par[4];
    par[6] = par[4];
    par[5] = par[3];
    par[4] = half(par[2], par[3]);
    par[3] = par[2];
    par[2] = par[1];
    par[1] = half(par[0], par[1]);
}

#[cfg(test)]
pub(super) fn vlc_lengths_complete() -> bool {
    let mut start = 0;
    PS_HUFF_SIZES.iter().all(|&n| {
        let lens: Vec<u8> = PS_HUFFMAN[start..start + n].iter().map(|e| e.1).collect();
        start += n;
        Vlc::complete(&lens)
    })
}
