//! Individual channel stream syntax: ics_info, section data, scalefactors, pulse data, TNS
//! data, gain control (skipped), prediction / LTP side info, and the spectral data with its
//! dequantisation, plus the coupling channel element.
//!
//! Follows FFmpeg n9.1 libavcodec/aac/aacdec.c (decode_prediction, decode_ltp,
//! decode_ics_info, decode_band_types, decode_scalefactors, decode_pulses, ff_aac_decode_tns,
//! decode_mid_side_stereo, decode_gain_control, ff_aac_decode_ics, decode_cpe),
//! libavcodec/aac/aacdec_proc_template.c (lcg_random, decode_spectrum_and_dequant,
//! decode_cce) and libavcodec/aac/aacdec_float.c (VMUL2, VMUL4, VMUL2S, VMUL4S).
//! Rust port of FFmpeg (LGPL-2.1-or-later), see NOTICE.

use anyhow::{Result, bail};

use super::super::tables::{NUM_SWB_1024, NUM_SWB_128, SWB_OFFSET_1024, SWB_OFFSET_128, TNS_MAX_BANDS_1024, TNS_MAX_BANDS_128};
use super::bits::Bits;
use super::dsp;
use super::tables::{NUM_SWB_120, NUM_SWB_960, PRED_SFB_MAX, SWB_OFFSET_120, SWB_OFFSET_960, TYPE_CPE, TYPE_SCE, tables};
use super::{AOT_AAC_LC, AOT_AAC_MAIN, AacDecoder, ChannelElement, MAX_LTP_LONG_SFB, Sce};

pub(super) const ONLY_LONG_SEQUENCE: u8 = 0;
pub(super) const LONG_START_SEQUENCE: u8 = 1;
pub(super) const EIGHT_SHORT_SEQUENCE: u8 = 2;
pub(super) const LONG_STOP_SEQUENCE: u8 = 3;

pub(super) const ZERO_BT: u8 = 0;
pub(super) const NOISE_BT: u8 = 13;
pub(super) const INTENSITY_BT2: u8 = 14;
pub(super) const INTENSITY_BT: u8 = 15;

pub(super) const BEFORE_TNS: i32 = 0;
pub(super) const AFTER_IMDCT: i32 = 3;

const NOISE_PRE: i32 = 256;
const NOISE_PRE_BITS: u32 = 9;
const NOISE_OFFSET: i32 = 90;
const SCALE_DIFF_ZERO: i32 = 60;
const POW_SF2_ZERO: i32 = 200;

/// `Pulse`.
#[derive(Default)]
struct Pulse {
    num_pulse: usize,
    pos: [usize; 4],
    amp: [i32; 4],
}

/// `lcg_random`.
#[inline]
fn lcg_random(previous: i32) -> i32 {
    (previous as u32).wrapping_mul(1664525).wrapping_add(1013904223) as i32
}

impl AacDecoder {
    /// `decode_prediction`.
    fn decode_prediction(&self, sce: &mut Sce, gb: &mut Bits) -> Result<()> {
        let ics = &mut sce.ics;
        if gb.get1() != 0 {
            ics.predictor_reset_group = gb.get(5) as i32;
            if ics.predictor_reset_group == 0 || ics.predictor_reset_group > 30 {
                bail!("AAC: invalid predictor reset group");
            }
        }
        let n = (ics.max_sfb as usize).min(PRED_SFB_MAX[self.oc[1].m4ac.sampling_index as usize] as usize);
        for sfb in 0..n {
            ics.prediction_used[sfb] = gb.get1() as u8;
        }
        Ok(())
    }

    /// `decode_ics_info`; on failure max_sfb is 0.
    pub(super) fn decode_ics_info(&self, sce: &mut Sce, gb: &mut Bits) -> Result<()> {
        let r = self.decode_ics_info_inner(sce, gb);
        if r.is_err() {
            sce.ics.max_sfb = 0;
        }
        r
    }

    fn decode_ics_info_inner(&self, sce: &mut Sce, gb: &mut Bits) -> Result<()> {
        let aot = self.oc[1].m4ac.object_type;
        let sampling_index = self.oc[1].m4ac.sampling_index as usize;
        let frame_length_short = self.oc[1].m4ac.frame_length_short;
        {
            let ics = &mut sce.ics;
            // reserved bit: an error only with AV_EF_BITSTREAM
            gb.get1();
            ics.window_sequence[1] = ics.window_sequence[0];
            ics.window_sequence[0] = gb.get(2) as u8;
            ics.use_kb_window[1] = ics.use_kb_window[0];
            ics.use_kb_window[0] = gb.get1() as u8;
            ics.prev_num_window_groups = ics.num_window_groups.max(1);
            ics.num_window_groups = 1;
            ics.group_len[0] = 1;
        }
        if sce.ics.window_sequence[0] == EIGHT_SHORT_SEQUENCE {
            let ics = &mut sce.ics;
            ics.max_sfb = gb.get(4) as u8;
            for _ in 0..7 {
                if gb.get1() != 0 {
                    ics.group_len[ics.num_window_groups - 1] += 1;
                } else {
                    ics.num_window_groups += 1;
                    ics.group_len[ics.num_window_groups - 1] = 1;
                }
            }
            ics.num_windows = 8;
            if frame_length_short {
                ics.swb_offset = SWB_OFFSET_120[sampling_index];
                ics.num_swb = NUM_SWB_120[sampling_index] as usize;
            } else {
                ics.swb_offset = SWB_OFFSET_128[sampling_index];
                ics.num_swb = NUM_SWB_128[sampling_index] as usize;
            }
            ics.tns_max_bands = TNS_MAX_BANDS_128[sampling_index] as usize;
            ics.predictor_present = false;
        } else {
            {
                let ics = &mut sce.ics;
                ics.max_sfb = gb.get(6) as u8;
                ics.num_windows = 1;
                if frame_length_short {
                    ics.num_swb = NUM_SWB_960[sampling_index] as usize;
                    ics.swb_offset = SWB_OFFSET_960[sampling_index];
                } else {
                    ics.num_swb = NUM_SWB_1024[sampling_index] as usize;
                    ics.swb_offset = SWB_OFFSET_1024[sampling_index];
                }
                ics.tns_max_bands = TNS_MAX_BANDS_1024[sampling_index] as usize;
                ics.predictor_present = gb.get1() != 0;
                ics.predictor_reset_group = 0;
            }
            if sce.ics.predictor_present {
                if aot == AOT_AAC_MAIN {
                    self.decode_prediction(sce, gb)?;
                } else if aot == AOT_AAC_LC {
                    bail!("AAC: prediction is not allowed in AAC-LC");
                } else {
                    let max_sfb = sce.ics.max_sfb;
                    sce.ics.ltp.present = gb.get1() != 0;
                    if sce.ics.ltp.present {
                        self.decode_ltp(&mut sce.ics.ltp, gb, max_sfb);
                    }
                }
            }
        }
        if sce.ics.max_sfb as usize > sce.ics.num_swb {
            bail!("AAC: number of scalefactor bands in group ({}) exceeds limit ({})", sce.ics.max_sfb, sce.ics.num_swb);
        }
        Ok(())
    }

    /// `decode_ltp`.
    pub(super) fn decode_ltp(&self, ltp: &mut super::Ltp, gb: &mut Bits, max_sfb: u8) {
        ltp.lag = gb.get(11) as i32;
        ltp.coef = tables().ltp_coef[gb.get(3) as usize];
        for sfb in 0..(max_sfb as usize).min(MAX_LTP_LONG_SFB) {
            ltp.used[sfb] = gb.get1() as u8;
        }
    }

    /// `ff_aac_decode_tns`.
    fn decode_tns(&self, sce: &mut Sce, gb: &mut Bits) -> Result<()> {
        let is8 = (sce.ics.window_sequence[0] == EIGHT_SHORT_SEQUENCE) as u32;
        let tns_max_order = if is8 != 0 {
            7
        } else if self.oc[1].m4ac.object_type == AOT_AAC_MAIN {
            20
        } else {
            12
        };
        let tab = tables();
        let tns = &mut sce.tns;
        for w in 0..sce.ics.num_windows {
            tns.n_filt[w] = gb.get(2 - is8) as usize;
            if tns.n_filt[w] != 0 {
                let coef_res = gb.get1();
                for filt in 0..tns.n_filt[w] {
                    tns.length[w][filt] = gb.get(6 - 2 * is8) as i32;
                    tns.order[w][filt] = gb.get(5 - 2 * is8) as usize;
                    if tns.order[w][filt] > tns_max_order {
                        let o = tns.order[w][filt];
                        tns.order[w][filt] = 0;
                        bail!("AAC: TNS filter order {o} is greater than maximum {tns_max_order}");
                    }
                    if tns.order[w][filt] != 0 {
                        tns.direction[w][filt] = gb.get1() != 0;
                        let coef_compress = gb.get1();
                        let coef_len = coef_res + 3 - coef_compress;
                        let tmp2_idx = (2 * coef_compress + coef_res) as usize;
                        for i in 0..tns.order[w][filt] {
                            tns.coef[w][filt][i] = tab.tns_tmp2_map[tmp2_idx][gb.get(coef_len) as usize];
                        }
                    }
                }
            }
        }
        Ok(())
    }

    /// `ff_aac_decode_ics`: the channel's syntax, its dequantised spectrum and (AAC Main,
    /// independent windows) the prediction.
    pub(super) fn decode_ics(&mut self, sce: &mut Sce, gb: &mut Bits, common_window: bool) -> Result<()> {
        let r = self.decode_ics_inner(sce, gb, common_window);
        if r.is_err() {
            sce.sfo = [0; 128];
            sce.tns.present = false;
        }
        r
    }

    fn decode_ics_inner(&mut self, sce: &mut Sce, gb: &mut Bits, common_window: bool) -> Result<()> {
        let global_gain = gb.get(8) as i32;
        if !common_window {
            self.decode_ics_info(sce, gb)?;
        }
        decode_band_types(sce, gb)?;
        decode_scalefactors(sce, gb, global_gain)?;
        dequant_scalefactors(sce);

        let mut pulse = Pulse::default();
        let pulse_present = gb.get1() != 0;
        if pulse_present {
            if sce.ics.window_sequence[0] == EIGHT_SHORT_SEQUENCE {
                bail!("AAC: pulse tool not allowed in eight short sequence");
            }
            if !decode_pulses(&mut pulse, gb, sce.ics.swb_offset, sce.ics.num_swb) {
                bail!("AAC: pulse data corrupt or invalid");
            }
        }
        sce.tns.present = gb.get1() != 0;
        if sce.tns.present {
            self.decode_tns(sce, gb)?;
        }
        if gb.get1() != 0 {
            decode_gain_control(sce, gb);
            // "Gain control" is reported as a missing feature and otherwise ignored
        }
        self.decode_spectrum_and_dequant(gb, if pulse_present { Some(&pulse) } else { None }, sce)?;

        if self.oc[1].m4ac.object_type == AOT_AAC_MAIN && !common_window {
            dsp::apply_prediction(self.oc[1].m4ac.sampling_index as usize, sce);
        }
        Ok(())
    }

    /// `decode_spectrum_and_dequant` (float).
    fn decode_spectrum_and_dequant(&mut self, gb: &mut Bits, pulse: Option<&Pulse>, sce: &mut Sce) -> Result<()> {
        let tab = tables();
        let ics = &sce.ics;
        let c = 1024 / ics.num_windows;
        let offsets = ics.swb_offset;
        let max_sfb = ics.max_sfb as usize;
        let coef = &mut sce.coeffs;
        let sf = &sce.sf;
        let band_type = &sce.band_type;

        let off_max = offsets[max_sfb] as usize;
        for g in 0..ics.num_windows {
            coef[g * 128 + off_max..g * 128 + c].fill(0.0);
        }

        let mut idx = 0usize;
        let mut cbase = 0usize;
        for g in 0..ics.num_window_groups {
            let g_len = ics.group_len[g] as usize;
            for i in 0..max_sfb {
                let cbt_m1 = (band_type[idx] as u32).wrapping_sub(1);
                let off_len = (offsets[i + 1] - offsets[i]) as usize;
                let mut cfo = cbase + offsets[i] as usize;
                if cbt_m1 >= INTENSITY_BT2 as u32 - 1 {
                    for _ in 0..g_len {
                        coef[cfo..cfo + off_len].fill(0.0);
                        cfo += 128;
                    }
                } else if cbt_m1 == NOISE_BT as u32 - 1 {
                    for _ in 0..g_len {
                        let band = &mut coef[cfo..cfo + off_len];
                        for v in band.iter_mut() {
                            self.random_state = lcg_random(self.random_state);
                            *v = self.random_state as f32;
                        }
                        let band_energy = dsp::scalarproduct_float(band, band);
                        let scale = sf[idx] / band_energy.sqrt();
                        dsp::vector_fmul_scalar_inplace(band, scale);
                        cfo += 128;
                    }
                } else {
                    let cb = cbt_m1 as usize;
                    let vq = &tab.vector_vals[cb][..];
                    let vlc = &tab.vlc_spectral[cb];
                    let s = sf[idx];
                    match cb >> 1 {
                        0 => {
                            for _ in 0..g_len {
                                let mut k = cfo;
                                for _ in 0..off_len / 4 {
                                    let cb_idx = vlc.read(gb) as u32;
                                    // VMUL4
                                    coef[k] = vq[(cb_idx & 3) as usize] * s;
                                    coef[k + 1] = vq[(cb_idx >> 2 & 3) as usize] * s;
                                    coef[k + 2] = vq[(cb_idx >> 4 & 3) as usize] * s;
                                    coef[k + 3] = vq[(cb_idx >> 6 & 3) as usize] * s;
                                    k += 4;
                                }
                                cfo += 128;
                            }
                        }
                        1 => {
                            for _ in 0..g_len {
                                let mut k = cfo;
                                for _ in 0..off_len / 4 {
                                    let cb_idx = vlc.read(gb) as u32;
                                    let nnz = cb_idx >> 8 & 15;
                                    let bits = if nnz != 0 { gb.peek32() } else { 0 };
                                    gb.skip(nnz);
                                    // VMUL4S
                                    let mut nzm = cb_idx >> 12;
                                    let si = s.to_bits();
                                    let mut sign = bits;
                                    coef[k] = vq[(cb_idx & 3) as usize] * f32::from_bits(si ^ (sign & 1 << 31));
                                    sign <<= nzm & 1;
                                    nzm >>= 1;
                                    coef[k + 1] = vq[(cb_idx >> 2 & 3) as usize] * f32::from_bits(si ^ (sign & 1 << 31));
                                    sign <<= nzm & 1;
                                    nzm >>= 1;
                                    coef[k + 2] = vq[(cb_idx >> 4 & 3) as usize] * f32::from_bits(si ^ (sign & 1 << 31));
                                    sign <<= nzm & 1;
                                    coef[k + 3] = vq[(cb_idx >> 6 & 3) as usize] * f32::from_bits(si ^ (sign & 1 << 31));
                                    k += 4;
                                }
                                cfo += 128;
                            }
                        }
                        2 => {
                            for _ in 0..g_len {
                                let mut k = cfo;
                                for _ in 0..off_len / 2 {
                                    let cb_idx = vlc.read(gb) as u32;
                                    // VMUL2
                                    coef[k] = vq[(cb_idx & 15) as usize] * s;
                                    coef[k + 1] = vq[(cb_idx >> 4 & 15) as usize] * s;
                                    k += 2;
                                }
                                cfo += 128;
                            }
                        }
                        3 | 4 => {
                            for _ in 0..g_len {
                                let mut k = cfo;
                                for _ in 0..off_len / 2 {
                                    let cb_idx = vlc.read(gb) as u32;
                                    let nnz = cb_idx >> 8 & 15;
                                    let sign = if nnz != 0 { gb.show(nnz) << (cb_idx >> 12) } else { 0 };
                                    gb.skip(nnz);
                                    // VMUL2S
                                    let si = s.to_bits();
                                    let s0 = f32::from_bits(si ^ ((sign >> 1) << 31));
                                    let s1 = f32::from_bits(si ^ (sign << 31));
                                    coef[k] = vq[(cb_idx & 15) as usize] * s0;
                                    coef[k + 1] = vq[(cb_idx >> 4 & 15) as usize] * s1;
                                    k += 2;
                                }
                                cfo += 128;
                            }
                        }
                        _ => {
                            for _ in 0..g_len {
                                let mut k = cfo;
                                for _ in 0..off_len / 2 {
                                    let mut cb_idx = vlc.read(gb) as u32;
                                    if cb_idx == 0 {
                                        coef[k] = 0.0;
                                        coef[k + 1] = 0.0;
                                        k += 2;
                                        continue;
                                    }
                                    let nnz = cb_idx >> 12;
                                    let nzt = cb_idx >> 8;
                                    let mut bits = if nnz == 0 { 0 } else { gb.show(nnz) << (32 - nnz) };
                                    gb.skip(nnz);
                                    for j in 0..2 {
                                        if nzt & (1 << j) != 0 {
                                            let c = gb.peek32();
                                            let nc = !c;
                                            let b = 31 - if nc == 0 { 0 } else { 31 - nc.leading_zeros() };
                                            if b > 8 {
                                                bail!("AAC: error in spectral data, ESC overflow");
                                            }
                                            gb.skip(b + 1);
                                            let b = b + 4;
                                            let n = (1u32 << b) + gb.show(b);
                                            gb.skip(b);
                                            coef[k] = f32::from_bits(tab.cbrt[n as usize] | (bits & 1 << 31));
                                            bits <<= 1;
                                        } else {
                                            let v = vq[(cb_idx & 15) as usize].to_bits();
                                            coef[k] = f32::from_bits((bits & 1 << 31) | v);
                                            if v != 0 {
                                                bits <<= 1;
                                            }
                                        }
                                        k += 1;
                                        cb_idx >>= 4;
                                    }
                                }
                                dsp::vector_fmul_scalar_inplace(&mut coef[cfo..cfo + off_len], s);
                                cfo += 128;
                            }
                        }
                    }
                }
                idx += 1;
            }
            cbase += g_len << 7;
        }

        if let Some(pulse) = pulse {
            let mut idx = 0usize;
            for i in 0..pulse.num_pulse {
                let pos = pulse.pos[i];
                let mut co = coef[pos];
                while offsets[idx + 1] as usize <= pos {
                    idx += 1;
                }
                if band_type[idx] != NOISE_BT && sf[idx] != 0.0 {
                    let mut ico = -pulse.amp[i] as f32;
                    if co != 0.0 {
                        co /= sf[idx];
                        ico = co / co.abs().sqrt().sqrt() + if co > 0.0 { -ico } else { ico };
                    }
                    coef[pos] = ico.abs().cbrt() * ico * sf[idx];
                }
            }
        }
        Ok(())
    }

    /// `decode_cpe`.
    pub(super) fn decode_cpe(&mut self, gb: &mut Bits, cpe: &mut ChannelElement) -> Result<()> {
        let mut ms_present = 0u32;
        let common_window = gb.get1() != 0;
        if common_window {
            if self.decode_ics_info(&mut cpe.ch[0], gb).is_err() {
                bail!("AAC: invalid ics_info");
            }
            let i = cpe.ch[1].ics.use_kb_window[0];
            cpe.ch[1].ics = cpe.ch[0].ics.clone();
            cpe.ch[1].ics.use_kb_window[1] = i;
            if cpe.ch[1].ics.predictor_present && self.oc[1].m4ac.object_type != AOT_AAC_MAIN {
                cpe.ch[1].ics.ltp.present = gb.get1() != 0;
                if cpe.ch[1].ics.ltp.present {
                    let max_sfb = cpe.ch[1].ics.max_sfb;
                    self.decode_ltp(&mut cpe.ch[1].ics.ltp, gb, max_sfb);
                }
            }
            ms_present = gb.get(2);
            if ms_present == 3 {
                bail!("AAC: ms_present = 3 is reserved");
            } else if ms_present != 0 {
                // decode_mid_side_stereo
                let max_idx = cpe.ch[0].ics.num_window_groups * cpe.ch[0].ics.max_sfb as usize;
                cpe.max_sfb_ste = cpe.ch[0].ics.max_sfb;
                if ms_present == 1 {
                    for idx in 0..max_idx {
                        cpe.ms_mask[idx] = gb.get1() as u8;
                    }
                } else {
                    cpe.ms_mask[..max_idx].fill(1);
                }
            }
        }
        let [ch0, ch1] = &mut cpe.ch;
        self.decode_ics(ch0, gb, common_window)?;
        self.decode_ics(ch1, gb, common_window)?;

        if common_window {
            if ms_present != 0 {
                dsp::apply_mid_side_stereo(cpe);
            }
            if self.oc[1].m4ac.object_type == AOT_AAC_MAIN {
                let si = self.oc[1].m4ac.sampling_index as usize;
                dsp::apply_prediction(si, &mut cpe.ch[0]);
                dsp::apply_prediction(si, &mut cpe.ch[1]);
            }
        }
        dsp::apply_intensity_stereo(cpe, ms_present != 0);
        Ok(())
    }

    /// `decode_cce` (float).
    pub(super) fn decode_cce(&mut self, gb: &mut Bits, che: &mut ChannelElement) -> Result<()> {
        let tab = tables();
        let mut num_gain = 0usize;
        let coup = &mut che.coup;
        coup.coupling_point = 2 * gb.get1() as i32;
        coup.num_coupled = gb.get(3) as usize;
        for c in 0..=coup.num_coupled {
            num_gain += 1;
            coup.type_[c] = if gb.get1() != 0 { TYPE_CPE } else { TYPE_SCE };
            coup.id_select[c] = gb.get(4) as usize;
            if coup.type_[c] == TYPE_CPE {
                coup.ch_select[c] = gb.get(2) as i32;
                if coup.ch_select[c] == 3 {
                    num_gain += 1;
                }
            } else {
                coup.ch_select[c] = 2;
            }
        }
        let bit = gb.get1() as i32;
        coup.coupling_point += (bit != 0 || (coup.coupling_point >> 1) != 0) as i32;

        let sign = gb.get1() != 0;
        let scale = tab.cce_scale[gb.get(2) as usize];

        self.decode_ics(&mut che.ch[0], gb, false)?;
        let sce = &che.ch[0];
        let coup = &mut che.coup;

        for c in 0..num_gain {
            let mut idx = 0usize;
            let mut cge = true;
            let mut gain = 0i32;
            let mut gain_cache = 1.0f32;
            if c != 0 {
                cge = if coup.coupling_point == AFTER_IMDCT { true } else { gb.get1() != 0 };
                gain = if cge { tab.vlc_sf.read(gb) as i32 - 60 } else { 0 };
                gain_cache = scale.powf(-gain as f32);
            }
            if coup.coupling_point == AFTER_IMDCT {
                coup.gain[c][0] = gain_cache;
            } else {
                for _g in 0..sce.ics.num_window_groups {
                    for _sfb in 0..sce.ics.max_sfb {
                        if sce.band_type[idx] != ZERO_BT {
                            if !cge {
                                let mut t = tab.vlc_sf.read(gb) as i32 - 60;
                                if t != 0 {
                                    let mut s = 1i32;
                                    gain += t;
                                    t = gain;
                                    if sign {
                                        s -= 2 * (t & 0x1);
                                        t >>= 1;
                                    }
                                    gain_cache = scale.powf(-t as f32) * s as f32;
                                }
                            }
                            coup.gain[c][idx] = gain_cache;
                        }
                        idx += 1;
                    }
                }
            }
        }
        Ok(())
    }
}

/// `decode_band_types`.
fn decode_band_types(sce: &mut Sce, gb: &mut Bits) -> Result<()> {
    let ics = &sce.ics;
    let bits = if ics.window_sequence[0] == EIGHT_SHORT_SEQUENCE { 3 } else { 5 };
    let max_sfb = ics.max_sfb as usize;
    for g in 0..ics.num_window_groups {
        let mut k = 0usize;
        while k < max_sfb {
            let mut sect_end = k;
            let sect_band_type = gb.get(4) as u8;
            if sect_band_type == 12 {
                bail!("AAC: invalid band type");
            }
            loop {
                let sect_len_incr = gb.get(bits);
                sect_end += sect_len_incr as usize;
                if gb.left() < 0 {
                    bail!("AAC: decode_band_types: input buffer exhausted before END element found");
                }
                if sect_end > max_sfb {
                    bail!("AAC: number of bands ({sect_end}) exceeds limit ({max_sfb})");
                }
                if sect_len_incr != (1 << bits) - 1 {
                    break;
                }
            }
            while k < sect_end {
                sce.band_type[g * max_sfb + k] = sect_band_type;
                k += 1;
            }
        }
    }
    Ok(())
}

/// `decode_scalefactors`.
fn decode_scalefactors(sce: &mut Sce, gb: &mut Bits, global_gain: i32) -> Result<()> {
    let vlc = &tables().vlc_sf;
    let ics = &sce.ics;
    let max_sfb = ics.max_sfb as usize;
    let mut offset = [global_gain, global_gain - NOISE_OFFSET, 0];
    let mut noise_flag = 1i32;
    for g in 0..ics.num_window_groups {
        for sfb in 0..max_sfb {
            let i = g * max_sfb + sfb;
            match sce.band_type[i] {
                ZERO_BT => sce.sfo[i] = 0,
                INTENSITY_BT | INTENSITY_BT2 => {
                    offset[2] += vlc.read(gb) as i32 - SCALE_DIFF_ZERO;
                    let clipped = offset[2].clamp(-155, 100);
                    sce.sfo[i] = clipped - 100;
                }
                NOISE_BT => {
                    let f = noise_flag;
                    noise_flag -= 1;
                    if f > 0 {
                        offset[1] += gb.get(NOISE_PRE_BITS) as i32 - NOISE_PRE;
                    } else {
                        offset[1] += vlc.read(gb) as i32 - SCALE_DIFF_ZERO;
                    }
                    sce.sfo[i] = offset[1].clamp(-100, 155);
                }
                _ => {
                    offset[0] += vlc.read(gb) as i32 - SCALE_DIFF_ZERO;
                    if offset[0] as u32 > 255 {
                        bail!("AAC: scalefactor ({}) out of range", offset[0]);
                    }
                    sce.sfo[i] = offset[0] - 100;
                }
            }
        }
    }
    Ok(())
}

/// `dequant_scalefactors` (float).
fn dequant_scalefactors(sce: &mut Sce) {
    let pow2sf = &tables().pow2sf;
    let ics = &sce.ics;
    let max_sfb = ics.max_sfb as usize;
    let mut idx = 0;
    for g in 0..ics.num_window_groups {
        for sfb in 0..max_sfb {
            let sfo = sce.sfo[idx];
            sce.sf[idx] = match sce.band_type[g * max_sfb + sfb] {
                ZERO_BT => 0.0,
                INTENSITY_BT | INTENSITY_BT2 => pow2sf[(-sfo - 100 + POW_SF2_ZERO) as usize],
                _ => -pow2sf[(sfo + POW_SF2_ZERO) as usize],
            };
            idx += 1;
        }
    }
}

/// `decode_pulses`; false for invalid data.
fn decode_pulses(pulse: &mut Pulse, gb: &mut Bits, swb_offset: &[u16], num_swb: usize) -> bool {
    pulse.num_pulse = gb.get(2) as usize + 1;
    let pulse_swb = gb.get(6) as usize;
    if pulse_swb >= num_swb {
        return false;
    }
    let end = swb_offset[num_swb] as usize;
    pulse.pos[0] = swb_offset[pulse_swb] as usize;
    pulse.pos[0] += gb.get(5) as usize;
    if pulse.pos[0] >= end {
        return false;
    }
    pulse.amp[0] = gb.get(4) as i32;
    for i in 1..pulse.num_pulse {
        pulse.pos[i] = gb.get(5) as usize + pulse.pos[i - 1];
        if pulse.pos[i] >= end {
            return false;
        }
        pulse.amp[i] = gb.get(4) as i32;
    }
    true
}

/// `decode_gain_control`: parsed and dropped, as FFmpeg does.
fn decode_gain_control(sce: &Sce, gb: &mut Bits) {
    // wd_num, wd_test, aloc_size
    const GAIN_MODE: [[u8; 3]; 4] = [[1, 0, 5], [2, 1, 2], [8, 0, 2], [2, 1, 5]];
    let mode = GAIN_MODE[sce.ics.window_sequence[0] as usize & 3];
    let max_band = gb.get(2);
    for _bd in 0..max_band {
        for wd in 0..mode[0] {
            let adjust_num = gb.get(3);
            for _ad in 0..adjust_num {
                gb.skip(4 + if wd == 0 && mode[1] != 0 { 4 } else { mode[2] as u32 });
            }
        }
    }
}
