//! HEVC decoder configuration (hvcC) from Annex B parameter sets, as FFmpeg's muxers build it
//! from an encoder's global header.
//!
//! Follows libavformat/hevc.c (`ff_isom_write_hvcc`: `hvcc_parse_vps`, `hvcc_parse_sps`,
//! `hvcc_parse_pps`, `hvcc_parse_ptl`, `hvcc_update_ptl`, `hvcc_parse_vui`,
//! `skip_hrd_parameters`, `parse_rps`, `hvcc_write`) and libavformat/nal.c
//! (`ff_nal_parse_units`, `ff_nal_unit_extract_rbsp`). Layered and alpha-layer video, which no
//! encoder here makes, is left out: units of other layers are dropped.
//!
//! Rust port of FFmpeg (LGPL-2.1-or-later), see NOTICE
//!
//! The bit reader is shared with [`crate::colour`]. The SPS walk here is FFmpeg's hvcC one, not
//! the decoder's that `colour` follows: libavformat reads fields with its own rules (no
//! rejections of out-of-range values, `get_ue_golomb_long` everywhere), and the record must come
//! out byte for byte as libavformat's, so each side keeps FFmpeg's own walk.

use anyhow::{Result, bail};

use crate::colour::Br;
use crate::types::annexb_nals;

const MAX_SPATIAL_SEGMENTATION: u32 = 4096;
const NAL_VPS: u8 = 32;
const NAL_SPS: u8 = 33;
const NAL_PPS: u8 = 34;
const NAL_SEI_PREFIX: u8 = 39;
const NAL_SEI_SUFFIX: u8 = 40;
const ARRAY_TYPES: [u8; 5] = [NAL_VPS, NAL_SPS, NAL_PPS, NAL_SEI_PREFIX, NAL_SEI_SUFFIX];

/// `get_ue_golomb_long`, with its behaviour on invalid (all-zero) codes.
fn ue_long(g: &mut Br) -> u32 {
    let buf = g.show32();
    let log = if buf == 0 { 31 } else { buf.leading_zeros() };
    g.skip(log as u64);
    g.bits(log + 1).wrapping_sub(1)
}

#[derive(Debug, Default)]
struct Array<'a> {
    completeness: bool,
    nal_type: u8,
    nals: Vec<&'a [u8]>,
}

#[derive(Debug)]
struct Hvcc<'a> {
    profile_space: u8,
    tier: u8,
    profile_idc: u8,
    compat: u32,
    constraint: u64,
    level: u8,
    min_spatial_segmentation: u32,
    parallelism: u8,
    chroma_format: u8,
    bit_depth_luma_minus8: u8,
    bit_depth_chroma_minus8: u8,
    num_temporal_layers: u8,
    temporal_id_nested: u8,
    arrays: [Array<'a>; 5],
}

impl<'a> Hvcc<'a> {
    /// `hvcc_init`.
    fn new() -> Hvcc<'a> {
        Hvcc {
            profile_space: 0,
            tier: 0,
            profile_idc: 0,
            compat: 0xffff_ffff,
            constraint: 0xffff_ffff_ffff,
            level: 0,
            min_spatial_segmentation: MAX_SPATIAL_SEGMENTATION + 1,
            parallelism: 0,
            chroma_format: 0,
            bit_depth_luma_minus8: 0,
            bit_depth_chroma_minus8: 0,
            num_temporal_layers: 0,
            temporal_id_nested: 0,
            arrays: Default::default(),
        }
    }

    /// `hvcc_parse_ptl` (with `hvcc_update_ptl`).
    fn parse_ptl(&mut self, g: &mut Br, max_sub_layers_minus1: u32) {
        let space = g.bits(2) as u8;
        let tier = g.bits(1) as u8;
        let idc = g.bits(5) as u8;
        let compat = g.bits(32);
        let constraint = ((g.bits(16) as u64) << 32) | g.bits(32) as u64;
        let level = g.bits(8) as u8;
        self.profile_space = space;
        if self.tier < tier {
            self.level = level;
        } else {
            self.level = self.level.max(level);
        }
        self.tier = self.tier.max(tier);
        self.profile_idc = self.profile_idc.max(idc);
        self.compat &= compat;
        self.constraint &= constraint;
        let n = max_sub_layers_minus1.min(7) as usize;
        let mut flags = [(false, false); 7];
        for f in flags.iter_mut().take(n) {
            *f = (g.flag(), g.flag());
        }
        if max_sub_layers_minus1 > 0 {
            g.skip(2 * 8u64.saturating_sub(max_sub_layers_minus1 as u64));
        }
        for &(p, l) in flags.iter().take(n) {
            if p {
                g.skip(88);
            }
            if l {
                g.skip(8);
            }
        }
    }

    /// `hvcc_parse_vui`.
    fn parse_vui(&mut self, g: &mut Br, max_sub_layers_minus1: u32) {
        if g.flag() && g.bits(8) == 255 {
            g.skip(32);
        }
        if g.flag() {
            g.skip(1);
        }
        if g.flag() {
            g.skip(4);
            if g.flag() {
                g.skip(24);
            }
        }
        if g.flag() {
            ue_long(g);
            ue_long(g);
        }
        g.skip(3);
        if g.flag() {
            for _ in 0..4 {
                ue_long(g);
            }
        }
        if g.flag() {
            skip_timing_info(g);
            if g.flag() {
                let _ = skip_hrd(g, max_sub_layers_minus1);
            }
        }
        if g.flag() {
            g.skip(3);
            let m = ue_long(g);
            self.min_spatial_segmentation = self.min_spatial_segmentation.min(m) & 0xffff;
            for _ in 0..4 {
                ue_long(g);
            }
        }
    }

    /// `hvcc_parse_vps`, as far as the record needs it.
    fn parse_vps(&mut self, g: &mut Br) {
        g.skip(4 + 1 + 1 + 6); // id, base layer flags, max layers
        let max_m1 = g.bits(3);
        self.num_temporal_layers = self.num_temporal_layers.max(max_m1 as u8 + 1);
        g.skip(17);
        self.parse_ptl(g, max_m1);
    }

    /// `hvcc_parse_sps`; `Err` where FFmpeg fails the whole record.
    fn parse_sps(&mut self, g: &mut Br) -> Result<()> {
        g.skip(4); // sps_video_parameter_set_id
        let max_m1 = g.bits(3);
        self.num_temporal_layers = self.num_temporal_layers.max(max_m1 as u8 + 1);
        self.temporal_id_nested = g.bits(1) as u8;
        self.parse_ptl(g, max_m1);
        ue_long(g); // sps_seq_parameter_set_id
        self.chroma_format = ue_long(g) as u8;
        if self.chroma_format == 3 {
            g.skip(1);
        }
        ue_long(g);
        ue_long(g);
        if g.flag() {
            for _ in 0..4 {
                ue_long(g);
            }
        }
        self.bit_depth_luma_minus8 = ue_long(g) as u8;
        self.bit_depth_chroma_minus8 = ue_long(g) as u8;
        let log2_poc_minus4 = ue_long(g);
        let start = if g.flag() { 0 } else { max_m1 };
        for _ in start..=max_m1 {
            ue_long(g);
            ue_long(g);
            ue_long(g);
        }
        for _ in 0..6 {
            ue_long(g);
        }
        if g.flag() && g.flag() {
            skip_scaling_list(g);
        }
        g.skip(2);
        if g.flag() {
            g.skip(8);
            ue_long(g);
            ue_long(g);
            g.skip(1);
        }
        let num_rps = ue_long(g);
        if num_rps > 64 {
            bail!("too many HEVC short-term RPS");
        }
        let mut num_delta_pocs = [0u64; 64];
        for i in 0..num_rps as usize {
            parse_rps(g, i, num_rps as usize, &mut num_delta_pocs)?;
        }
        if g.flag() {
            let n = ue_long(g);
            if n > 31 {
                bail!("too many HEVC long-term reference pictures");
            }
            let len = (log2_poc_minus4 as u64 + 4).min(16);
            for _ in 0..n {
                g.skip(len + 1);
            }
        }
        g.skip(2);
        if g.flag() {
            self.parse_vui(g, max_m1);
        }
        Ok(())
    }

    /// `hvcc_parse_pps`.
    fn parse_pps(&mut self, g: &mut Br) {
        ue_long(g); // pps_pic_parameter_set_id
        ue_long(g);
        g.skip(7);
        ue_long(g);
        ue_long(g);
        ue_long(g); // init_qp_minus26 (se)
        g.skip(2);
        if g.flag() {
            ue_long(g);
        }
        ue_long(g);
        ue_long(g);
        g.skip(4);
        let tiles = g.flag();
        let sync = g.flag();
        self.parallelism = match (sync, tiles) {
            (true, true) => 0,
            (true, false) => 3,
            (false, true) => 2,
            (false, false) => 1,
        };
    }

    /// `hvcc_add_nal_unit`.
    fn add(&mut self, data: &'a [u8], array_idx: usize, completeness: bool) -> Result<()> {
        let rbsp = extract_rbsp(data, 2);
        let mut g = Br::new(&rbsp);
        g.skip(1);
        let nal_type = g.bits(6) as u8;
        let layer = g.bits(6) as u8;
        g.skip(3);
        if layer > 0 {
            return Ok(());
        }
        let array = &mut self.arrays[array_idx];
        if array.nals.len() >= u16::MAX as usize {
            bail!("too many HEVC NAL units");
        }
        array.nals.push(data);
        if array.nals.len() == 1 {
            array.nal_type = nal_type;
            if matches!(nal_type, NAL_VPS | NAL_SPS | NAL_PPS) {
                array.completeness = completeness;
            }
        }
        match nal_type {
            NAL_VPS => self.parse_vps(&mut g),
            NAL_SPS => self.parse_sps(&mut g)?,
            NAL_PPS => self.parse_pps(&mut g),
            _ => {}
        }
        Ok(())
    }

    /// `hvcc_write`.
    fn write(mut self, completeness: bool) -> Result<Vec<u8>> {
        if self.min_spatial_segmentation > MAX_SPATIAL_SEGMENTATION {
            self.min_spatial_segmentation = 0;
        }
        if self.min_spatial_segmentation == 0 {
            self.parallelism = 0;
        }
        let counts: Vec<usize> = self.arrays.iter().map(|a| a.nals.len()).collect();
        if completeness && (counts[0] == 0 || counts[0] > 16 || counts[1] == 0 || counts[1] > 16 || counts[2] == 0 || counts[2] > 64) {
            bail!("an HEVC header without VPS, SPS and PPS");
        }
        let mut o = Vec::with_capacity(64);
        o.push(1);
        o.push(self.profile_space << 6 | self.tier << 5 | self.profile_idc);
        o.extend_from_slice(&self.compat.to_be_bytes());
        o.extend_from_slice(&((self.constraint >> 16) as u32).to_be_bytes());
        o.extend_from_slice(&(self.constraint as u16).to_be_bytes());
        o.push(self.level);
        o.extend_from_slice(&((self.min_spatial_segmentation as u16) | 0xf000).to_be_bytes());
        o.push(self.parallelism | 0xfc);
        o.push(self.chroma_format | 0xfc);
        o.push(self.bit_depth_luma_minus8 | 0xf8);
        o.push(self.bit_depth_chroma_minus8 | 0xf8);
        o.extend_from_slice(&[0, 0]); // avgFrameRate
        // constantFrameRate 0, numTemporalLayers, temporalIdNested, lengthSizeMinusOne 3
        o.push(((self.num_temporal_layers as u32) << 3 | (self.temporal_id_nested as u32) << 2 | 3) as u8);
        o.push(counts.iter().filter(|&&c| c > 0).count() as u8);
        for a in &self.arrays {
            if a.nals.is_empty() {
                continue;
            }
            o.push((a.completeness as u8) << 7 | (a.nal_type & 0x3f));
            o.extend_from_slice(&(a.nals.len() as u16).to_be_bytes());
            for n in &a.nals {
                // `nalUnitLength` is a 16-bit field: longer units are cut, as in FFmpeg.
                let len = n.len() as u16;
                o.extend_from_slice(&len.to_be_bytes());
                o.extend_from_slice(&n[..len as usize]);
            }
        }
        Ok(o)
    }
}

/// `ff_nal_unit_extract_rbsp`: the first `header` bytes kept, then emulation prevention bytes
/// removed.
fn extract_rbsp(src: &[u8], header: usize) -> Vec<u8> {
    let mut dst = Vec::with_capacity(src.len());
    let mut i = 0;
    while i < header && i < src.len() {
        dst.push(src[i]);
        i += 1;
    }
    while i + 2 < src.len() {
        if src[i] == 0 && src[i + 1] == 0 && src[i + 2] == 3 {
            dst.push(0);
            dst.push(0);
            i += 3;
        } else {
            dst.push(src[i]);
            i += 1;
        }
    }
    dst.extend_from_slice(&src[i..]);
    dst
}

/// `skip_timing_info`.
fn skip_timing_info(g: &mut Br) {
    g.skip(64);
    if g.flag() {
        ue_long(g);
    }
}

/// `skip_sub_layer_hrd_parameters`.
fn skip_sub_layer_hrd(g: &mut Br, cpb_cnt_minus1: u32, sub_pic: bool) {
    for _ in 0..=cpb_cnt_minus1 {
        ue_long(g);
        ue_long(g);
        if sub_pic {
            ue_long(g);
            ue_long(g);
        }
        g.skip(1);
    }
}

/// `skip_hrd_parameters`; `Err` stops it where FFmpeg returns early.
fn skip_hrd(g: &mut Br, max_sub_layers_minus1: u32) -> std::result::Result<(), ()> {
    let mut sub_pic = false;
    let nal_hrd = g.flag();
    let vcl_hrd = g.flag();
    if nal_hrd || vcl_hrd {
        sub_pic = g.flag();
        if sub_pic {
            g.skip(19);
        }
        g.skip(8);
        if sub_pic {
            g.skip(4);
        }
        g.skip(15);
    }
    for _ in 0..=max_sub_layers_minus1 {
        let mut cpb = 0;
        let mut low_delay = false;
        let general = g.flag();
        let within = !general && g.flag();
        // fixed_pic_rate_general_flag implies fixed_pic_rate_within_cvs_flag in the spec,
        // but FFmpeg reads the elemental duration only when the within flag was read as 1.
        if within {
            ue_long(g);
        } else {
            low_delay = g.flag();
        }
        if !low_delay {
            cpb = ue_long(g);
            if cpb > 31 {
                return Err(());
            }
        }
        if nal_hrd {
            skip_sub_layer_hrd(g, cpb, sub_pic);
        }
        if vcl_hrd {
            skip_sub_layer_hrd(g, cpb, sub_pic);
        }
    }
    Ok(())
}

/// `skip_scaling_list_data`.
fn skip_scaling_list(g: &mut Br) {
    for i in 0..4u32 {
        for _ in 0..if i == 3 { 2 } else { 6 } {
            if !g.flag() {
                ue_long(g);
            } else {
                let n = 64.min(1u32 << (4 + (i << 1)));
                if i > 1 {
                    ue_long(g);
                }
                for _ in 0..n {
                    ue_long(g);
                }
            }
        }
    }
}

/// `parse_rps` (libavformat's, counting delta POCs only).
fn parse_rps(g: &mut Br, idx: usize, num_rps: usize, num_delta_pocs: &mut [u64; 64]) -> Result<()> {
    if idx != 0 && g.flag() {
        if idx >= num_rps {
            bail!("an invalid HEVC RPS");
        }
        g.skip(1);
        ue_long(g);
        num_delta_pocs[idx] = 0;
        let mut i = 0u64;
        while i <= num_delta_pocs[idx - 1] {
            let used = g.flag();
            let use_delta = !used && g.flag();
            if used || use_delta {
                num_delta_pocs[idx] += 1;
            }
            i += 1;
        }
    } else {
        let neg = ue_long(g) as u64;
        let pos = ue_long(g) as u64;
        if (pos + neg) * 2 > g.left().max(0) as u64 {
            bail!("an invalid HEVC RPS");
        }
        num_delta_pocs[idx] = (neg + pos) & 0xffff_ffff;
        for _ in 0..neg + pos {
            ue_long(g);
            g.skip(1);
        }
    }
    Ok(())
}

/// hvcC from an HEVC encoder's Annex B global header (VPS / SPS / PPS / SEI), as
/// `ff_isom_write_hvcc` writes it; `ps_array_completeness` as FFmpeg's argument (1 for MP4
/// `hvc1`, 0 for Matroska CodecPrivate and `hev1`). Data already in hvcC form goes through
/// [`crate::mux::mp4::write_hvcc`].
pub fn hvcc_from_annexb(data: &[u8], ps_array_completeness: bool) -> Result<Vec<u8>> {
    if data.len() < 6 {
        bail!("no HEVC parameter sets");
    }
    if data[0] == 1 {
        return crate::mux::mp4::write_hvcc(data, ps_array_completeness);
    }
    if !(data.starts_with(&[0, 0, 1]) || data.starts_with(&[0, 0, 0, 1])) {
        bail!("HEVC extradata that is neither Annex B nor hvcC");
    }
    let mut h = Hvcc::new();
    for nal in annexb_nals(data) {
        let t = (nal[0] >> 1) & 0x3f;
        if let Some(idx) = ARRAY_TYPES.iter().position(|&a| a == t) {
            h.add(nal, idx, ps_array_completeness)?;
        }
    }
    h.write(ps_array_completeness)
}
