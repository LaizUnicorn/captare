//! Rust port of OpenJPEG 2.5.3 (BSD-2-Clause, Copyright (c) 2002-2014 Universite catholique de Louvain (UCL), Belgium; Copyright (c) 2002-2014 Professor Benoit Macq; and the other OpenJPEG authors), see NOTICE.
//! JPEG 2000 codestream reading (j2k.c): main and tile-part headers, marker segments, tile
//! decoding order and the assembly of decoded tiles into the output image.

use std::rc::Rc;

use anyhow::{anyhow, bail, Result};

use super::pi::{PiGeometry, PROG_UNKNOWN};
use super::t1::{self, T1};
use super::t2::{self, HeaderSource, ImageInfo};
use super::tcd::{self, Tile, TileGeometry};
use super::{check_pixels, dwt, mct, read_be, zeroed_samples, Component, Image, Stream};

// Marker codes.
const MS_SOC: u32 = 0xff4f;
const MS_SOT: u32 = 0xff90;
const MS_SOD: u32 = 0xff93;
const MS_EOC: u32 = 0xffd9;
const MS_CAP: u32 = 0xff50;
const MS_SIZ: u32 = 0xff51;
const MS_COD: u32 = 0xff52;
const MS_COC: u32 = 0xff53;
const MS_CPF: u32 = 0xff59;
const MS_RGN: u32 = 0xff5e;
const MS_QCD: u32 = 0xff5c;
const MS_QCC: u32 = 0xff5d;
const MS_POC: u32 = 0xff5f;
const MS_TLM: u32 = 0xff55;
const MS_PLM: u32 = 0xff57;
const MS_PLT: u32 = 0xff58;
const MS_PPM: u32 = 0xff60;
const MS_PPT: u32 = 0xff61;
const MS_SOP: u32 = 0xff91;
const MS_CRG: u32 = 0xff63;
const MS_COM: u32 = 0xff64;
const MS_CBD: u32 = 0xff78;
const MS_MCC: u32 = 0xff75;
const MS_MCT: u32 = 0xff74;
const MS_MCO: u32 = 0xff77;
/// OpenJPEG's id for markers it does not know.
const MS_UNK: u32 = 0;

// Decoder states (`J2K_STATUS`).
const ST_MHSOC: u32 = 0x0001;
const ST_MHSIZ: u32 = 0x0002;
const ST_MH: u32 = 0x0004;
const ST_TPHSOT: u32 = 0x0008;
const ST_TPH: u32 = 0x0010;
const ST_NEOC: u32 = 0x0040;
const ST_DATA: u32 = 0x0080;
const ST_EOC: u32 = 0x0100;

// Coding style flags.
pub(super) const CSTY_PRT: u32 = 0x01;
pub(super) const CSTY_SOP: u32 = 0x02;
pub(super) const CSTY_EPH: u32 = 0x04;
pub(super) const CBLKSTY_LAZY: u32 = 0x01;
pub(super) const CBLKSTY_RESET: u32 = 0x02;
pub(super) const CBLKSTY_TERMALL: u32 = 0x04;
pub(super) const CBLKSTY_VSC: u32 = 0x08;
pub(super) const CBLKSTY_SEGSYM: u32 = 0x20;
const CBLKSTY_HT: u32 = 0x40;
const CBLKSTY_HTMIXED: u32 = 0x80;

const QNTSTY_NOQNT: u32 = 0;
const QNTSTY_SIQNT: u32 = 1;
const MAXBANDS: usize = 97;
const MAXRLVLS: u32 = 33;

/// Cap on component coding parameters copied into tiles (deviation: OpenJPEG copies them for
/// every tile at once, which is the same in total for real files).
const MAX_TILE_TCCPS: usize = 1 << 20;
/// Cap on all samples of the output image relative to `max_pixels` (deviation, see notes).
const MAX_SAMPLES_PER_PIXEL: u64 = 16;

#[derive(Clone, Copy, Default)]
pub(super) struct Stepsize {
    pub expn: u8,
    pub mant: u16,
}

/// Tile-component coding parameters (`opj_tccp_t`).
#[derive(Clone)]
pub(super) struct Tccp {
    pub csty: u32,
    pub numresolutions: u32,
    pub cblkw: u32,
    pub cblkh: u32,
    pub cblksty: u32,
    pub qmfbid: u32,
    pub qntsty: u32,
    pub stepsizes: [Stepsize; MAXBANDS],
    pub numgbits: u32,
    pub roishift: i32,
    pub prcw: [u8; MAXRLVLS as usize],
    pub prch: [u8; MAXRLVLS as usize],
    pub dc_level_shift: i32,
}

impl Default for Tccp {
    fn default() -> Self {
        Tccp {
            csty: 0,
            numresolutions: 0,
            cblkw: 0,
            cblkh: 0,
            cblksty: 0,
            qmfbid: 0,
            qntsty: 0,
            stepsizes: [Stepsize::default(); MAXBANDS],
            numgbits: 0,
            roishift: 0,
            prcw: [0; MAXRLVLS as usize],
            prch: [0; MAXRLVLS as usize],
            dc_level_shift: 0,
        }
    }
}

/// A progression order change (`opj_poc_t`, fields the decoder uses).
#[derive(Clone, Copy, Default)]
pub(super) struct Poc {
    pub resno0: u32,
    pub compno0: u32,
    pub layno1: u32,
    pub resno1: u32,
    pub compno1: u32,
    pub prg: u32,
}

#[derive(Clone, Default)]
struct MctRecord {
    index: u32,
    element_type: u32,
    data: Option<Rc<[u8]>>,
}

#[derive(Clone, Copy, Default)]
struct MccRecord {
    index: u32,
    nb_comps: u32,
    deco: Option<usize>,
    offset: Option<usize>,
}

/// Tile coding parameters (`opj_tcp_t`, decoder fields). Component parameters live apart.
#[derive(Clone)]
pub(super) struct Tcp {
    pub csty: u32,
    pub prg: i32,
    pub numlayers: u32,
    pub num_layers_to_decode: u32,
    pub mct: u32,
    pub numpocs: u32,
    pub pocs: [Poc; 32],
    pub poc: bool,
    ppt: bool,
    ppt_markers: Vec<Option<Vec<u8>>>,
    ppt_buffer: Option<Vec<u8>>,
    ppt_off: usize,
    cod: bool,
    current_tile_part_number: i32,
    nb_tile_parts: u32,
    data: Option<Vec<u8>>,
    mct_records: Vec<MctRecord>,
    mcc_slots: Vec<MccRecord>,
    nb_mcc: usize,
}

impl Default for Tcp {
    fn default() -> Self {
        Tcp {
            csty: 0,
            prg: 0,
            numlayers: 0,
            num_layers_to_decode: 0,
            mct: 0,
            numpocs: 0,
            pocs: [Poc::default(); 32],
            poc: false,
            ppt: false,
            ppt_markers: Vec::new(),
            ppt_buffer: None,
            ppt_off: 0,
            cod: false,
            current_tile_part_number: -1,
            nb_tile_parts: 0,
            data: None,
            mct_records: Vec::new(),
            mcc_slots: Vec::new(),
            nb_mcc: 0,
        }
    }
}

/// Image component header (`opj_image_comp_t` without data).
#[derive(Clone, Copy, Default)]
pub(super) struct CompHeader {
    pub dx: u32,
    pub dy: u32,
    pub w: u32,
    pub h: u32,
    pub x0: u32,
    pub y0: u32,
    pub prec: u32,
    pub sgnd: bool,
    resno_decoded: u32,
}

fn uint_ceildiv(a: u32, b: u32) -> u32 {
    ((u64::from(a) + u64::from(b) - 1) / u64::from(b)) as u32
}

/// The codestream decoder (`opj_j2k_t` for decoding).
pub(super) struct Codestream {
    max_pixels: u64,
    state: u32,
    // Image header.
    pub x0: u32,
    pub y0: u32,
    pub x1: u32,
    pub y1: u32,
    pub comps: Vec<CompHeader>,
    // Coding parameters.
    tx0: u32,
    ty0: u32,
    tdx: u32,
    tdy: u32,
    tw: u32,
    th: u32,
    ppm: bool,
    ppm_markers: Vec<Option<Vec<u8>>>,
    ppm_buffer: Vec<u8>,
    ppm_off: usize,
    default_tcp: Tcp,
    default_tccps: Vec<Tccp>,
    tcps: Vec<Option<Box<Tcp>>>,
    tile_tccps: Vec<Option<Vec<Tccp>>>,
    tile_tccps_count: usize,
    // Decoder state.
    current_tile_number: u32,
    sot_length: u32,
    last_tile_part: bool,
    can_decode: bool,
    nb_tile_parts_correction_checked: bool,
    nb_tile_parts_correction: u32,
    /// Image size from a JP2 `ihdr` box, 0 when absent.
    pub ihdr_w: u32,
    pub ihdr_h: u32,
    tile: Option<Tile>,
    t1: T1,
}

/// (known id, allowed states, has a handler) of a marker (`opj_j2k_get_marker_handler`).
fn marker_info(id: u32) -> (u32, u32, bool) {
    const MH_TPH: u32 = ST_MH | ST_TPH;
    match id {
        MS_SOT => (id, ST_MH | ST_TPHSOT, true),
        MS_COD | MS_COC | MS_RGN | MS_QCD | MS_QCC | MS_POC => (id, MH_TPH, true),
        MS_SIZ => (id, ST_MHSIZ, true),
        MS_TLM | MS_PLM | MS_PPM | MS_CRG | MS_CBD | MS_CAP | MS_CPF => (id, ST_MH, true),
        MS_PLT | MS_PPT => (id, ST_TPH, true),
        MS_SOP => (id, 0, false),
        MS_COM | MS_MCT | MS_MCC | MS_MCO => (id, MH_TPH, true),
        _ => (MS_UNK, MH_TPH, false),
    }
}

/// `MCT_ELEMENT_SIZE`.
const MCT_ELEMENT_SIZE: [u32; 4] = [2, 4, 4, 8];

/// A C `(int)` cast of a float on MSVC x64 (`cvttsd2si`): truncation, with `i32::MIN` for NaN
/// and out-of-range values.
fn c_float_to_int(v: f64) -> i32 {
    if v.is_nan() || v >= 2147483648.0 || v <= -2147483649.0 {
        i32::MIN
    } else {
        v.trunc() as i32
    }
}

impl Codestream {
    pub(super) fn new(max_pixels: u64) -> Self {
        Codestream {
            max_pixels,
            state: 0,
            x0: 0,
            y0: 0,
            x1: 0,
            y1: 0,
            comps: Vec::new(),
            tx0: 0,
            ty0: 0,
            tdx: 0,
            tdy: 0,
            tw: 0,
            th: 0,
            ppm: false,
            ppm_markers: Vec::new(),
            ppm_buffer: Vec::new(),
            ppm_off: 0,
            default_tcp: Tcp::default(),
            default_tccps: Vec::new(),
            tcps: Vec::new(),
            tile_tccps: Vec::new(),
            tile_tccps_count: 0,
            current_tile_number: 0,
            sot_length: 0,
            last_tile_part: false,
            can_decode: false,
            nb_tile_parts_correction_checked: false,
            nb_tile_parts_correction: 0,
            ihdr_w: 0,
            ihdr_h: 0,
            tile: None,
            t1: T1::new(),
        }
    }

    fn numcomps(&self) -> u32 {
        self.comps.len() as u32
    }

    fn nb_tiles(&self) -> u32 {
        self.tw * self.th
    }

    /// The tile parameters a handler works on: the current tile's in a tile-part header,
    /// the defaults otherwise.
    fn cur_tcp(&mut self) -> &mut Tcp {
        if self.state == ST_TPH {
            let i = self.current_tile_number as usize;
            self.tcps[i].get_or_insert_with(|| Box::new(fresh_tile_tcp(&self.default_tcp)))
        } else {
            &mut self.default_tcp
        }
    }

    /// The component parameters a handler works on (see `cur_tcp`).
    fn cur_tccps(&mut self) -> Result<&mut Vec<Tccp>> {
        if self.state == ST_TPH {
            let i = self.current_tile_number as usize;
            if self.tile_tccps[i].is_none() {
                self.tile_tccps_count += self.default_tccps.len();
                if self.tile_tccps_count > MAX_TILE_TCCPS {
                    bail!("JPEG 2000: too many tile coding parameters");
                }
                self.tile_tccps[i] = Some(self.default_tccps.clone());
            }
            Ok(self.tile_tccps[i].as_mut().expect("just set"))
        } else {
            Ok(&mut self.default_tccps)
        }
    }

    fn tile_tcp(&self, tileno: u32) -> Option<&Tcp> {
        self.tcps.get(tileno as usize).and_then(|t| t.as_deref())
    }

    fn tccps_of(&self, tileno: u32) -> &[Tccp] {
        match self.tile_tccps.get(tileno as usize).and_then(|t| t.as_ref()) {
            Some(v) => v,
            None => &self.default_tccps,
        }
    }

    // ---------------------------------------------------------------- main header

    /// `opj_j2k_read_header` (validation, `opj_j2k_read_header_procedure` and
    /// `opj_j2k_copy_default_tcp_and_create_tcd`).
    pub(super) fn read_header(&mut self, stream: &mut Stream) -> Result<()> {
        self.state = ST_MHSOC;
        // opj_j2k_read_soc
        match stream.read(2) {
            Some(d) if d.len() == 2 && read_be(d, 0, 2) == MS_SOC => {}
            _ => bail!("JPEG 2000: expected a SOC marker"),
        }
        self.state = ST_MHSIZ;
        let mut marker = self.read_marker(stream).ok_or_else(|| anyhow!("JPEG 2000: stream too short"))?;
        let (mut has_siz, mut has_cod, mut has_qcd) = (false, false, false);
        while marker != MS_SOT {
            if marker < 0xff00 {
                bail!("JPEG 2000: marker {marker:#x} is not a valid marker");
            }
            let (mut id, mut states, mut handler) = marker_info(marker);
            if id == MS_UNK {
                marker = self.read_unk(stream)?;
                if marker == MS_SOT {
                    break;
                }
                (id, states, handler) = marker_info(marker);
            }
            match id {
                MS_SIZ => has_siz = true,
                MS_COD => has_cod = true,
                MS_QCD => has_qcd = true,
                _ => {}
            }
            if self.state & states == 0 {
                bail!("JPEG 2000: marker {marker:#x} is not compliant with its position");
            }
            let size = self.read_marker(stream).ok_or_else(|| anyhow!("JPEG 2000: stream too short"))?;
            if size < 2 {
                bail!("JPEG 2000: invalid marker size");
            }
            let data = stream
                .read_exact((size - 2) as usize)
                .ok_or_else(|| anyhow!("JPEG 2000: stream too short"))?;
            if !handler {
                bail!("JPEG 2000: marker {marker:#x} has no handler");
            }
            self.handle_marker(id, data)?;
            marker = self.read_marker(stream).ok_or_else(|| anyhow!("JPEG 2000: stream too short"))?;
        }
        if !has_siz {
            bail!("JPEG 2000: required SIZ marker not found in main header");
        }
        if !has_cod {
            bail!("JPEG 2000: required COD marker not found in main header");
        }
        if !has_qcd {
            bail!("JPEG 2000: required QCD marker not found in main header");
        }
        self.merge_ppm()?;
        self.state = ST_TPHSOT;
        // copy_default_tcp_and_create_tcd: tile parameters are materialised lazily.
        let n = self.nb_tiles() as usize;
        self.tcps = (0..n).map(|_| None).collect();
        self.tile_tccps = (0..n).map(|_| None).collect();
        Ok(())
    }

    /// Reads a 2-byte big-endian value (marker or size), `None` on a short read.
    fn read_marker(&self, stream: &mut Stream) -> Option<u32> {
        match stream.read(2) {
            Some(d) if d.len() == 2 => Some(read_be(d, 0, 2)),
            _ => None,
        }
    }

    /// `opj_j2k_read_unk`: skips until a known marker; returns its id.
    fn read_unk(&self, stream: &mut Stream) -> Result<u32> {
        loop {
            let m = self.read_marker(stream).ok_or_else(|| anyhow!("JPEG 2000: stream too short"))?;
            if m >= 0xff00 {
                let (id, states, _) = marker_info(m);
                if self.state & states == 0 {
                    bail!("JPEG 2000: marker is not compliant with its position");
                }
                if id != MS_UNK {
                    return Ok(id);
                }
            }
        }
    }

    fn handle_marker(&mut self, id: u32, d: &[u8]) -> Result<()> {
        match id {
            MS_SOT => self.read_sot(d),
            MS_COD => self.read_cod(d),
            MS_COC => self.read_coc(d),
            MS_RGN => self.read_rgn(d),
            MS_QCD => self.read_qcd(d),
            MS_QCC => self.read_qcc(d),
            MS_POC => self.read_poc(d),
            MS_SIZ => self.read_siz(d),
            MS_TLM => {
                if d.len() < 2 {
                    bail!("JPEG 2000: error reading TLM marker");
                }
                Ok(())
            }
            MS_PLM => {
                if d.is_empty() {
                    bail!("JPEG 2000: error reading PLM marker");
                }
                Ok(())
            }
            MS_PLT => self.read_plt(d),
            MS_PPM => self.read_ppm(d),
            MS_PPT => self.read_ppt(d),
            MS_CRG => {
                if d.len() as u64 != u64::from(self.numcomps()) * 4 {
                    bail!("JPEG 2000: error reading CRG marker");
                }
                Ok(())
            }
            MS_COM | MS_CAP | MS_CPF => Ok(()),
            MS_MCT => self.read_mct(d),
            MS_CBD => self.read_cbd(d),
            MS_MCC => self.read_mcc(d),
            MS_MCO => self.read_mco(d),
            _ => bail!("JPEG 2000: unexpected marker"),
        }
    }

    /// `opj_j2k_read_siz`.
    fn read_siz(&mut self, d: &[u8]) -> Result<()> {
        let size = d.len() as u32;
        if size < 36 {
            bail!("JPEG 2000: error with SIZ marker size");
        }
        let remaining = size - 36;
        let nb_comp_rem = remaining / 3;
        if !remaining.is_multiple_of(3) {
            bail!("JPEG 2000: error with SIZ marker size");
        }
        let x1 = read_be(d, 2, 4);
        let y1 = read_be(d, 6, 4);
        let x0 = read_be(d, 10, 4);
        let y0 = read_be(d, 14, 4);
        let tdx = read_be(d, 18, 4);
        let tdy = read_be(d, 22, 4);
        let tx0 = read_be(d, 26, 4);
        let ty0 = read_be(d, 30, 4);
        let numcomps = read_be(d, 34, 2);
        if numcomps >= 16385 {
            bail!("JPEG 2000: error with SIZ marker: number of components too large");
        }
        if numcomps != nb_comp_rem {
            bail!("JPEG 2000: error with SIZ marker: number of components mismatch");
        }
        if x0 >= x1 || y0 >= y1 {
            bail!("JPEG 2000: error with SIZ marker: negative or zero image size");
        }
        if tdx == 0 || tdy == 0 {
            bail!("JPEG 2000: error with SIZ marker: invalid tile size");
        }
        let tx1 = tx0.saturating_add(tdx);
        let ty1 = ty0.saturating_add(tdy);
        if tx0 > x0 || ty0 > y0 || tx1 <= x0 || ty1 <= y0 {
            bail!("JPEG 2000: error with SIZ marker: illegal tile offset");
        }
        if self.ihdr_w > 0 && self.ihdr_h > 0 && (self.ihdr_w != x1 - x0 || self.ihdr_h != y1 - y0) {
            bail!("JPEG 2000: size mismatch between JP2 header and codestream");
        }
        let mut comps = Vec::with_capacity(numcomps as usize);
        for i in 0..numcomps as usize {
            let b = read_be(d, 36 + 3 * i, 1);
            let prec = (b & 0x7f) + 1;
            let sgnd = (b >> 7) != 0;
            let dx = read_be(d, 37 + 3 * i, 1);
            let dy = read_be(d, 38 + 3 * i, 1);
            if !(1..=255).contains(&dx) || !(1..=255).contains(&dy) {
                bail!("JPEG 2000: invalid values for component {i}: dx={dx} dy={dy}");
            }
            if prec > 31 {
                bail!("JPEG 2000: component {i} precision {prec} is not supported");
            }
            comps.push(CompHeader { dx, dy, prec, sgnd, ..CompHeader::default() });
        }
        let tw = uint_ceildiv(x1 - tx0, tdx);
        let th = uint_ceildiv(y1 - ty0, tdy);
        if tw == 0 || th == 0 || tw > 65535 / th {
            bail!("JPEG 2000: invalid number of tiles");
        }
        self.x0 = x0;
        self.y0 = y0;
        self.x1 = x1;
        self.y1 = y1;
        self.tx0 = tx0;
        self.ty0 = ty0;
        self.tdx = tdx;
        self.tdy = tdy;
        self.tw = tw;
        self.th = th;
        self.default_tccps = comps
            .iter()
            .map(|c| Tccp {
                dc_level_shift: if c.sgnd { 0 } else { 1i32 << (c.prec - 1) },
                ..Tccp::default()
            })
            .collect();
        // opj_j2k_update_image_dimensions-like header update with factor 0.
        let lx0 = tx0.max(x0);
        let ly0 = ty0.max(y0);
        let lx1 = tx0.wrapping_add((tw - 1).wrapping_mul(tdx)).saturating_add(tdx).min(x1);
        let ly1 = ty0.wrapping_add((th - 1).wrapping_mul(tdy)).saturating_add(tdy).min(y1);
        for c in comps.iter_mut() {
            c.x0 = uint_ceildiv(lx0, c.dx);
            c.y0 = uint_ceildiv(ly0, c.dy);
            let cx1 = uint_ceildiv(lx1, c.dx);
            let cy1 = uint_ceildiv(ly1, c.dy);
            c.w = cx1.wrapping_sub(c.x0);
            c.h = cy1.wrapping_sub(c.y0);
        }
        self.comps = comps;
        self.state = ST_MH;
        Ok(())
    }

    /// `opj_j2k_read_SPCod_SPCoc`: returns the bytes used.
    fn read_spcod_spcoc(&mut self, compno: usize, d: &[u8]) -> Result<usize> {
        if d.len() < 5 {
            bail!("JPEG 2000: error reading SPCod SPCoc element");
        }
        let tccps = self.cur_tccps()?;
        let tccp = &mut tccps[compno];
        tccp.numresolutions = read_be(d, 0, 1) + 1;
        if tccp.numresolutions > MAXRLVLS {
            bail!("JPEG 2000: invalid number of resolutions");
        }
        tccp.cblkw = read_be(d, 1, 1) + 2;
        tccp.cblkh = read_be(d, 2, 1) + 2;
        if tccp.cblkw > 10 || tccp.cblkh > 10 || tccp.cblkw + tccp.cblkh > 12 {
            bail!("JPEG 2000: invalid code block size");
        }
        tccp.cblksty = read_be(d, 3, 1);
        if tccp.cblksty & CBLKSTY_HTMIXED != 0 {
            bail!("JPEG 2000: mixed HT code blocks are not supported");
        }
        if tccp.cblksty & CBLKSTY_HT != 0 {
            bail!("JPEG 2000: HTJ2K (high-throughput) code blocks are not supported");
        }
        tccp.qmfbid = read_be(d, 4, 1);
        if tccp.qmfbid > 1 {
            bail!("JPEG 2000: invalid wavelet transform");
        }
        let mut used = 5;
        if tccp.csty & CSTY_PRT != 0 {
            let n = tccp.numresolutions as usize;
            if d.len() - used < n {
                bail!("JPEG 2000: error reading SPCod SPCoc element");
            }
            for i in 0..n {
                let b = d[used + i];
                if i != 0 && ((b & 0xf) == 0 || (b >> 4) == 0) {
                    bail!("JPEG 2000: invalid precinct size");
                }
                tccp.prcw[i] = b & 0xf;
                tccp.prch[i] = b >> 4;
            }
            used += n;
        } else {
            for i in 0..tccp.numresolutions as usize {
                tccp.prcw[i] = 15;
                tccp.prch[i] = 15;
            }
        }
        Ok(used)
    }

    /// `opj_j2k_read_cod`.
    fn read_cod(&mut self, d: &[u8]) -> Result<()> {
        let numcomps = self.numcomps() as usize;
        let tcp = self.cur_tcp();
        if tcp.cod {
            bail!("JPEG 2000: COD marker already read");
        }
        tcp.cod = true;
        if d.len() < 5 {
            bail!("JPEG 2000: error reading COD marker");
        }
        tcp.csty = read_be(d, 0, 1);
        if tcp.csty & !(CSTY_PRT | CSTY_SOP | CSTY_EPH) != 0 {
            bail!("JPEG 2000: unknown Scod value in COD marker");
        }
        let prg = read_be(d, 1, 1);
        tcp.prg = if prg > 4 { PROG_UNKNOWN } else { prg as i32 };
        tcp.numlayers = read_be(d, 2, 2);
        if tcp.numlayers < 1 {
            bail!("JPEG 2000: invalid number of layers in COD marker");
        }
        tcp.num_layers_to_decode = tcp.numlayers;
        tcp.mct = read_be(d, 4, 1);
        if tcp.mct > 1 {
            bail!("JPEG 2000: invalid multiple component transformation");
        }
        let csty = tcp.csty;
        {
            let tccps = self.cur_tccps()?;
            for t in tccps.iter_mut() {
                t.csty = csty & CSTY_PRT;
            }
        }
        if numcomps == 0 {
            bail!("JPEG 2000: COD marker without components");
        }
        let used = self.read_spcod_spcoc(0, &d[5..])?;
        if used != d.len() - 5 {
            bail!("JPEG 2000: error reading COD marker");
        }
        // opj_j2k_copy_tile_component_parameters
        let tccps = self.cur_tccps()?;
        let (first, rest) = tccps.split_at_mut(1);
        let r = &first[0];
        for t in rest.iter_mut() {
            t.numresolutions = r.numresolutions;
            t.cblkw = r.cblkw;
            t.cblkh = r.cblkh;
            t.cblksty = r.cblksty;
            t.qmfbid = r.qmfbid;
            t.prcw = r.prcw;
            t.prch = r.prch;
        }
        Ok(())
    }

    fn comp_room(&self) -> usize {
        if self.numcomps() <= 256 {
            1
        } else {
            2
        }
    }

    /// `opj_j2k_read_coc`.
    fn read_coc(&mut self, d: &[u8]) -> Result<()> {
        let room = self.comp_room();
        if d.len() < room + 1 {
            bail!("JPEG 2000: error reading COC marker");
        }
        let compno = read_be(d, 0, room) as usize;
        if compno >= self.comps.len() {
            bail!("JPEG 2000: error reading COC marker (bad number of components)");
        }
        let csty = read_be(d, room, 1);
        self.cur_tccps()?[compno].csty = csty;
        let used = self.read_spcod_spcoc(compno, &d[room + 1..])?;
        if used != d.len() - room - 1 {
            bail!("JPEG 2000: error reading COC marker");
        }
        Ok(())
    }

    /// `opj_j2k_read_SQcd_SQcc`: returns the bytes used.
    fn read_sqcd_sqcc(&mut self, compno: usize, d: &[u8]) -> Result<usize> {
        if d.is_empty() {
            bail!("JPEG 2000: error reading SQcd or SQcc element");
        }
        let size = d.len() - 1;
        let tccp = &mut self.cur_tccps()?[compno];
        let b = u32::from(d[0]);
        tccp.qntsty = b & 0x1f;
        tccp.numgbits = b >> 5;
        let numbands = if tccp.qntsty == QNTSTY_SIQNT {
            1
        } else if tccp.qntsty == QNTSTY_NOQNT {
            size
        } else {
            size / 2
        };
        let body = &d[1..];
        let used = if tccp.qntsty == QNTSTY_NOQNT {
            if size < numbands {
                bail!("JPEG 2000: error reading SQcd or SQcc element");
            }
            for (band, step) in tccp.stepsizes.iter_mut().enumerate().take(numbands.min(MAXBANDS)) {
                *step = Stepsize { expn: body[band] >> 3, mant: 0 };
            }
            numbands
        } else {
            if size < 2 * numbands {
                bail!("JPEG 2000: error reading SQcd or SQcc element");
            }
            for (band, step) in tccp.stepsizes.iter_mut().enumerate().take(numbands.min(MAXBANDS)) {
                let v = read_be(body, 2 * band, 2);
                *step = Stepsize { expn: (v >> 11) as u8, mant: (v & 0x7ff) as u16 };
            }
            2 * numbands
        };
        if tccp.qntsty == QNTSTY_SIQNT {
            let s0 = tccp.stepsizes[0];
            for (band, step) in tccp.stepsizes.iter_mut().enumerate().take(MAXBANDS).skip(1) {
                let e = i32::from(s0.expn) - ((band as i32 - 1) / 3);
                *step = Stepsize { expn: e.max(0) as u8, mant: s0.mant };
            }
        }
        Ok(used + 1)
    }

    /// `opj_j2k_read_qcd`.
    fn read_qcd(&mut self, d: &[u8]) -> Result<()> {
        if self.comps.is_empty() {
            bail!("JPEG 2000: QCD marker without components");
        }
        let used = self.read_sqcd_sqcc(0, d)?;
        if used != d.len() {
            bail!("JPEG 2000: error reading QCD marker");
        }
        // opj_j2k_copy_tile_quantization_parameters
        let tccps = self.cur_tccps()?;
        let (first, rest) = tccps.split_at_mut(1);
        let r = &first[0];
        for t in rest.iter_mut() {
            t.qntsty = r.qntsty;
            t.numgbits = r.numgbits;
            t.stepsizes = r.stepsizes;
        }
        Ok(())
    }

    /// `opj_j2k_read_qcc`.
    fn read_qcc(&mut self, d: &[u8]) -> Result<()> {
        let room = self.comp_room();
        if d.len() < room {
            bail!("JPEG 2000: error reading QCC marker");
        }
        let compno = read_be(d, 0, room) as usize;
        if compno >= self.comps.len() {
            bail!("JPEG 2000: invalid component number in QCC marker");
        }
        let used = self.read_sqcd_sqcc(compno, &d[room..])?;
        if used != d.len() - room {
            bail!("JPEG 2000: error reading QCC marker");
        }
        Ok(())
    }

    /// `opj_j2k_read_poc`.
    fn read_poc(&mut self, d: &[u8]) -> Result<()> {
        let numcomps = self.numcomps();
        let room = self.comp_room();
        let chunk = 5 + 2 * room;
        let nb = d.len() / chunk;
        let rem = d.len() % chunk;
        if nb == 0 || rem != 0 {
            bail!("JPEG 2000: error reading POC marker");
        }
        let tcp = self.cur_tcp();
        let old = if tcp.poc { tcp.numpocs as usize + 1 } else { 0 };
        let total = nb + old;
        if total >= 32 {
            bail!("JPEG 2000: too many POCs");
        }
        tcp.poc = true;
        let mut off = 0;
        for i in old..total {
            let p = &mut tcp.pocs[i];
            p.resno0 = read_be(d, off, 1);
            p.compno0 = read_be(d, off + 1, room);
            p.layno1 = read_be(d, off + 1 + room, 2).min(tcp.numlayers);
            p.resno1 = read_be(d, off + 3 + room, 1);
            p.compno1 = read_be(d, off + 4 + room, room).min(numcomps);
            p.prg = read_be(d, off + 4 + 2 * room, 1);
            off += chunk;
        }
        tcp.numpocs = (total - 1) as u32;
        Ok(())
    }

    /// `opj_j2k_read_rgn`.
    fn read_rgn(&mut self, d: &[u8]) -> Result<()> {
        let room = self.comp_room();
        if d.len() != 2 + room {
            bail!("JPEG 2000: error reading RGN marker");
        }
        let compno = read_be(d, 0, room) as usize;
        if compno >= self.comps.len() {
            bail!("JPEG 2000: bad component number in RGN marker");
        }
        let shift = read_be(d, room + 1, 1) as i32;
        self.cur_tccps()?[compno].roishift = shift;
        Ok(())
    }

    /// `opj_j2k_read_plt`.
    fn read_plt(&mut self, d: &[u8]) -> Result<()> {
        if d.is_empty() {
            bail!("JPEG 2000: error reading PLT marker");
        }
        let mut len: u32 = 0;
        for &b in &d[1..] {
            len |= u32::from(b & 0x7f);
            if b & 0x80 != 0 {
                len <<= 7;
            } else {
                len = 0;
            }
        }
        if len != 0 {
            bail!("JPEG 2000: error reading PLT marker");
        }
        Ok(())
    }

    /// `opj_j2k_read_ppm`.
    fn read_ppm(&mut self, d: &[u8]) -> Result<()> {
        if d.len() < 2 {
            bail!("JPEG 2000: error reading PPM marker");
        }
        self.ppm = true;
        let z = d[0] as usize;
        if self.ppm_markers.len() < z + 1 {
            self.ppm_markers.resize(z + 1, None);
        }
        if self.ppm_markers[z].is_some() {
            bail!("JPEG 2000: Zppm {z} already read");
        }
        self.ppm_markers[z] = Some(d[1..].to_vec());
        Ok(())
    }

    /// `opj_j2k_merge_ppm`.
    fn merge_ppm(&mut self) -> Result<()> {
        if !self.ppm {
            return Ok(());
        }
        let mut buf = Vec::new();
        let mut remaining: u32 = 0;
        for m in self.ppm_markers.iter().flatten() {
            let mut data: &[u8] = m;
            if remaining as usize >= data.len() {
                buf.extend_from_slice(data);
                remaining -= data.len() as u32;
                data = &[];
            } else {
                buf.extend_from_slice(&data[..remaining as usize]);
                data = &data[remaining as usize..];
                remaining = 0;
            }
            while !data.is_empty() {
                if data.len() < 4 {
                    bail!("JPEG 2000: not enough bytes to read Nppm");
                }
                let n = read_be(data, 0, 4);
                data = &data[4..];
                if (buf.len() as u64) + u64::from(remaining) + u64::from(n) > u64::from(u32::MAX) {
                    bail!("JPEG 2000: too large value for Nppm");
                }
                if data.len() as u64 >= u64::from(n) {
                    buf.extend_from_slice(&data[..n as usize]);
                    data = &data[n as usize..];
                } else {
                    buf.extend_from_slice(data);
                    remaining = n - data.len() as u32;
                    data = &[];
                }
            }
        }
        if remaining != 0 {
            bail!("JPEG 2000: corrupted PPM markers");
        }
        if buf.is_empty() {
            // opj_malloc(0) returns NULL in OpenJPEG, which it reports as out of memory.
            bail!("JPEG 2000: PPM markers hold no packet headers");
        }
        self.ppm_buffer = buf;
        self.ppm_off = 0;
        self.ppm_markers.clear();
        Ok(())
    }

    /// `opj_j2k_read_ppt`.
    fn read_ppt(&mut self, d: &[u8]) -> Result<()> {
        if d.len() < 2 {
            bail!("JPEG 2000: error reading PPT marker");
        }
        if self.ppm {
            bail!("JPEG 2000: PPT and PPM markers are not allowed together");
        }
        let tcp = self.cur_tcp();
        tcp.ppt = true;
        let z = d[0] as usize;
        if tcp.ppt_markers.len() < z + 1 {
            tcp.ppt_markers.resize(z + 1, None);
        }
        if tcp.ppt_markers[z].is_some() {
            bail!("JPEG 2000: Zppt {z} already read");
        }
        tcp.ppt_markers[z] = Some(d[1..].to_vec());
        Ok(())
    }

    /// `opj_j2k_merge_ppt`.
    fn merge_ppt(tcp: &mut Tcp) -> Result<()> {
        if tcp.ppt_buffer.is_some() {
            bail!("JPEG 2000: PPT buffer already merged");
        }
        if !tcp.ppt {
            return Ok(());
        }
        let mut buf = Vec::new();
        for m in tcp.ppt_markers.iter().flatten() {
            buf.extend_from_slice(m);
        }
        tcp.ppt_markers.clear();
        tcp.ppt_buffer = Some(buf);
        tcp.ppt_off = 0;
        Ok(())
    }

    /// `opj_j2k_read_cbd`.
    fn read_cbd(&mut self, d: &[u8]) -> Result<()> {
        let n = self.comps.len();
        if d.len() != n + 2 {
            bail!("JPEG 2000: error reading CBD marker");
        }
        if read_be(d, 0, 2) as usize != n {
            bail!("JPEG 2000: CBD marker component count mismatch");
        }
        for i in 0..n {
            let b = u32::from(d[2 + i]);
            self.comps[i].sgnd = (b >> 7) & 1 != 0;
            self.comps[i].prec = (b & 0x7f) + 1;
            if self.comps[i].prec > 31 {
                bail!("JPEG 2000: component {i} precision is not supported");
            }
        }
        Ok(())
    }

    /// `opj_j2k_read_mct`.
    fn read_mct(&mut self, d: &[u8]) -> Result<()> {
        let tcp = self.cur_tcp();
        if d.len() < 2 {
            bail!("JPEG 2000: error reading MCT marker");
        }
        if read_be(d, 0, 2) != 0 {
            return Ok(());
        }
        if d.len() <= 6 {
            bail!("JPEG 2000: error reading MCT marker");
        }
        let tmp = read_be(d, 2, 2);
        let index = tmp & 0xff;
        let pos = match tcp.mct_records.iter().position(|r| r.index == index) {
            Some(p) => p,
            None => {
                tcp.mct_records.push(MctRecord::default());
                tcp.mct_records.len() - 1
            }
        };
        let rec = &mut tcp.mct_records[pos];
        rec.data = None;
        rec.index = index;
        rec.element_type = (tmp >> 10) & 3;
        if read_be(d, 4, 2) != 0 {
            return Ok(());
        }
        rec.data = Some(Rc::from(&d[6..]));
        Ok(())
    }

    /// `opj_j2k_read_mcc`.
    fn read_mcc(&mut self, d: &[u8]) -> Result<()> {
        let tcp = self.cur_tcp();
        if d.len() < 2 {
            bail!("JPEG 2000: error reading MCC marker");
        }
        if read_be(d, 0, 2) != 0 {
            return Ok(());
        }
        if d.len() < 7 {
            bail!("JPEG 2000: error reading MCC marker");
        }
        let index = read_be(d, 2, 1);
        let mut slot = tcp.mcc_slots[..tcp.nb_mcc].iter().position(|r| r.index == index);
        let new = slot.is_none();
        if new {
            if tcp.nb_mcc == tcp.mcc_slots.len() {
                let n = tcp.mcc_slots.len() + 10;
                tcp.mcc_slots.resize(n, MccRecord::default());
            }
            slot = Some(tcp.nb_mcc);
        }
        let si = slot.expect("set above");
        tcp.mcc_slots[si].index = index;
        if read_be(d, 3, 2) != 0 {
            return Ok(());
        }
        let nb_collections = read_be(d, 5, 2);
        if nb_collections > 1 {
            return Ok(());
        }
        let mut size = d.len() - 7;
        let mut p = 7usize;
        for _ in 0..nb_collections {
            if size < 3 {
                bail!("JPEG 2000: error reading MCC marker");
            }
            if read_be(d, p, 1) != 1 {
                return Ok(());
            }
            let nb = read_be(d, p + 1, 2);
            p += 3;
            size -= 3;
            let bytes = 1 + (nb >> 15) as usize;
            let nbc = nb & 0x7fff;
            tcp.mcc_slots[si].nb_comps = nbc;
            let need = bytes * nbc as usize + 2;
            if size < need {
                bail!("JPEG 2000: error reading MCC marker");
            }
            size -= need;
            for j in 0..nbc {
                if read_be(d, p, bytes) != j {
                    return Ok(());
                }
                p += bytes;
            }
            let nb = read_be(d, p, 2);
            p += 2;
            let bytes = 1 + (nb >> 15) as usize;
            if nb & 0x7fff != nbc {
                return Ok(());
            }
            let need = bytes * nbc as usize + 3;
            if size < need {
                bail!("JPEG 2000: error reading MCC marker");
            }
            size -= need;
            for j in 0..nbc {
                if read_be(d, p, bytes) != j {
                    return Ok(());
                }
                p += bytes;
            }
            let v = read_be(d, p, 3);
            p += 3;
            let rec = &mut tcp.mcc_slots[si];
            rec.deco = None;
            rec.offset = None;
            let di = v & 0xff;
            if di != 0 {
                match tcp.mct_records.iter().position(|r| r.index == di) {
                    Some(k) => tcp.mcc_slots[si].deco = Some(k),
                    None => bail!("JPEG 2000: error reading MCC marker"),
                }
            }
            let oi = (v >> 8) & 0xff;
            if oi != 0 {
                match tcp.mct_records.iter().position(|r| r.index == oi) {
                    Some(k) => tcp.mcc_slots[si].offset = Some(k),
                    None => bail!("JPEG 2000: error reading MCC marker"),
                }
            }
        }
        if size != 0 {
            bail!("JPEG 2000: error reading MCC marker");
        }
        if new {
            tcp.nb_mcc += 1;
        }
        Ok(())
    }

    /// `opj_j2k_read_mco` with `opj_j2k_add_mct`.
    fn read_mco(&mut self, d: &[u8]) -> Result<()> {
        if d.is_empty() {
            bail!("JPEG 2000: error reading MCO marker");
        }
        let nb_stages = u32::from(d[0]);
        if nb_stages > 1 {
            return Ok(());
        }
        if d.len() as u32 != nb_stages + 1 {
            bail!("JPEG 2000: error reading MCO marker");
        }
        let numcomps = self.numcomps();
        for t in self.cur_tccps()?.iter_mut() {
            t.dc_level_shift = 0;
        }
        for i in 0..nb_stages as usize {
            let index = u32::from(d[1 + i]);
            // opj_j2k_add_mct: only the first MCC record is ever compared.
            let tcp = self.cur_tcp();
            if tcp.nb_mcc == 0 || tcp.mcc_slots[0].index != index {
                continue;
            }
            let rec = tcp.mcc_slots[0];
            if rec.nb_comps != numcomps {
                continue;
            }
            if let Some(k) = rec.deco {
                let r = &tcp.mct_records[k];
                let size = r.data.as_ref().map(|d| d.len()).unwrap_or(0) as u64;
                let need = u64::from(MCT_ELEMENT_SIZE[r.element_type as usize])
                    * u64::from(numcomps)
                    * u64::from(numcomps);
                if size != need & 0xffff_ffff {
                    bail!("JPEG 2000: MCT decorrelation array has the wrong size");
                }
            }
            if let Some(k) = rec.offset {
                let r = tcp.mct_records[k].clone();
                let data = r.data.as_deref().unwrap_or(&[]);
                let esize = MCT_ELEMENT_SIZE[r.element_type as usize] as usize;
                if data.len() != esize * numcomps as usize {
                    bail!("JPEG 2000: MCT offset array has the wrong size");
                }
                let values: Vec<i32> = (0..numcomps as usize)
                    .map(|c| {
                        let o = c * esize;
                        match r.element_type {
                            0 => read_be(data, o, 2) as i32,
                            1 => read_be(data, o, 4) as i32,
                            2 => c_float_to_int(f64::from(f32::from_bits(read_be(data, o, 4)))),
                            _ => {
                                let hi = u64::from(read_be(data, o, 4));
                                let lo = u64::from(read_be(data, o + 4, 4));
                                c_float_to_int(f64::from_bits((hi << 32) | lo))
                            }
                        }
                    })
                    .collect();
                for (t, v) in self.cur_tccps()?.iter_mut().zip(values) {
                    t.dc_level_shift = v;
                }
            }
        }
        Ok(())
    }

    /// `opj_j2k_read_sot`.
    fn read_sot(&mut self, d: &[u8]) -> Result<()> {
        if d.len() != 8 {
            bail!("JPEG 2000: error reading SOT marker");
        }
        let tileno = read_be(d, 0, 2);
        let tot_len = read_be(d, 2, 4);
        let current_part = read_be(d, 6, 1);
        let mut num_parts = read_be(d, 7, 1);
        self.current_tile_number = tileno;
        if tileno >= self.nb_tiles() {
            bail!("JPEG 2000: invalid tile number {tileno}");
        }
        let correction = self.nb_tile_parts_correction;
        let default = &self.default_tcp;
        let tcp = self.tcps[tileno as usize].get_or_insert_with(|| Box::new(fresh_tile_tcp(default)));
        if tcp.current_tile_part_number + 1 != current_part as i32 {
            bail!("JPEG 2000: invalid tile part index for tile number {tileno}");
        }
        tcp.current_tile_part_number = current_part as i32;
        if tot_len != 0 && tot_len < 14 && tot_len != 12 {
            bail!("JPEG 2000: Psot value {tot_len} is not correct");
        }
        if tot_len == 0 {
            self.last_tile_part = true;
        }
        if tcp.nb_tile_parts != 0 && current_part >= tcp.nb_tile_parts {
            self.last_tile_part = true;
            bail!("JPEG 2000: invalid tile part index");
        }
        if num_parts != 0 {
            num_parts += correction;
            if tcp.nb_tile_parts != 0 && current_part >= tcp.nb_tile_parts {
                self.last_tile_part = true;
                bail!("JPEG 2000: invalid tile part index");
            }
            if current_part >= num_parts {
                self.last_tile_part = true;
                bail!("JPEG 2000: invalid tile part index");
            }
            tcp.nb_tile_parts = num_parts;
        }
        if tcp.nb_tile_parts != 0 && tcp.nb_tile_parts == current_part + 1 {
            self.can_decode = true;
        }
        self.sot_length = if !self.last_tile_part { tot_len.wrapping_sub(12) } else { 0 };
        self.state = ST_TPH;
        Ok(())
    }

    // ---------------------------------------------------------------- tiles

    /// `opj_j2k_read_tile_header`: returns whether there is a tile to decode.
    fn read_tile_header(&mut self, stream: &mut Stream) -> Result<bool> {
        let nb_tiles = self.nb_tiles();
        let mut marker = MS_SOT;
        if self.state == ST_EOC {
            marker = MS_EOC;
        } else if self.state != ST_TPHSOT {
            bail!("JPEG 2000: stream does not continue with a tile part");
        }
        while !self.can_decode && marker != MS_EOC {
            while marker != MS_SOD {
                if stream.bytes_left() == 0 {
                    self.state = ST_NEOC;
                    break;
                }
                let mut size = self.read_marker(stream).ok_or_else(|| anyhow!("JPEG 2000: stream too short"))?;
                if size < 2 {
                    bail!("JPEG 2000: invalid marker size");
                }
                if marker == 0x8080 && stream.bytes_left() == 0 {
                    self.state = ST_NEOC;
                    break;
                }
                if self.state & ST_TPH != 0 && self.sot_length != 0 {
                    if self.sot_length < size + 2 {
                        bail!("JPEG 2000: sum of marker sizes exceeds the tile part length");
                    }
                    self.sot_length -= size + 2;
                }
                size -= 2;
                let (id, states, handler) = marker_info(marker);
                if self.state & states == 0 {
                    bail!("JPEG 2000: marker {marker:#x} is not compliant with its position");
                }
                let data = stream
                    .read_exact(size as usize)
                    .ok_or_else(|| anyhow!("JPEG 2000: stream too short"))?;
                if !handler {
                    bail!("JPEG 2000: unknown marker {marker:#x} in tile part header");
                }
                self.handle_marker(id, data)?;
                marker = self.read_marker(stream).ok_or_else(|| anyhow!("JPEG 2000: stream too short"))?;
            }
            if stream.bytes_left() == 0 && self.state == ST_NEOC {
                break;
            }
            self.read_sod(stream)?;
            if self.can_decode && !self.nb_tile_parts_correction_checked {
                self.nb_tile_parts_correction_checked = true;
                let cur = self.current_tile_number;
                let nb = self.tile_tcp(cur).map(|t| t.nb_tile_parts).unwrap_or(0);
                let mut needed = false;
                if nb != 1 {
                    needed = need_nb_tile_parts_correction(stream, cur)?;
                }
                if needed {
                    self.can_decode = false;
                    self.nb_tile_parts_correction = 1;
                    for t in self.tcps.iter_mut().flatten() {
                        if t.nb_tile_parts != 0 {
                            t.nb_tile_parts += 1;
                        }
                    }
                }
            }
            if !self.can_decode {
                match self.read_marker(stream) {
                    Some(m) => marker = m,
                    None => {
                        if self.current_tile_number + 1 == nb_tiles {
                            let found = (0..nb_tiles).find(|&t| {
                                self.tile_tcp(t)
                                    .map(|tcp| tcp.current_tile_part_number == 0 && tcp.nb_tile_parts == 0)
                                    .unwrap_or(false)
                            });
                            if let Some(t) = found {
                                self.current_tile_number = t;
                                marker = MS_EOC;
                                self.state = ST_EOC;
                                break;
                            }
                        }
                        bail!("JPEG 2000: stream too short");
                    }
                }
            }
        }
        if marker == MS_EOC && self.state != ST_EOC {
            self.current_tile_number = 0;
            self.state = ST_EOC;
        }
        if !self.can_decode {
            while self.current_tile_number < nb_tiles
                && self.tile_tcp(self.current_tile_number).and_then(|t| t.data.as_ref()).is_none()
            {
                self.current_tile_number += 1;
            }
            if self.current_tile_number == nb_tiles {
                return Ok(false);
            }
        }
        let cur = self.current_tile_number;
        {
            let default = &self.default_tcp;
            let tcp = self.tcps[cur as usize].get_or_insert_with(|| Box::new(fresh_tile_tcp(default)));
            Self::merge_ppt(tcp)?;
        }
        let dims: Vec<(u32, u32, u32)> = self.comps.iter().map(|c| (c.dx, c.dy, c.prec)).collect();
        let geom = TileGeometry {
            tx0: self.tx0,
            ty0: self.ty0,
            tdx: self.tdx,
            tdy: self.tdy,
            tw: self.tw,
            img_x0: self.x0,
            img_y0: self.y0,
            img_x1: self.x1,
            img_y1: self.y1,
            comps: &dims,
        };
        for c in self.comps.iter_mut() {
            c.resno_decoded = 0;
        }
        self.tile = None;
        let tile = tcd::init_tile(&geom, self.tccps_of(cur), cur)?;
        self.tile = Some(tile);
        self.state |= ST_DATA;
        Ok(true)
    }

    /// `opj_j2k_read_sod`.
    fn read_sod(&mut self, stream: &mut Stream) -> Result<()> {
        if self.last_tile_part {
            self.sot_length = (stream.bytes_left() as i64 - 2) as u32;
        } else if self.sot_length >= 2 {
            self.sot_length -= 2;
        }
        let cur = self.current_tile_number as usize;
        let sot_length = self.sot_length;
        if sot_length != 0 {
            if u64::from(sot_length) > stream.bytes_left() {
                bail!("JPEG 2000: tile part length {sot_length} exceeds the remaining stream");
            }
            if sot_length > u32::MAX - 2 {
                bail!("JPEG 2000: tile part length too large");
            }
        }
        let default = &self.default_tcp;
        let tcp = self.tcps[cur].get_or_insert_with(|| Box::new(fresh_tile_tcp(default)));
        let read = if sot_length != 0 {
            let len = tcp.data.as_ref().map(|d| d.len()).unwrap_or(0) as u64;
            if len + u64::from(sot_length) > u64::from(u32::MAX - 2) {
                bail!("JPEG 2000: tile data too large");
            }
            match stream.read(sot_length as usize) {
                None => bail!("JPEG 2000: stream too short"),
                Some(d) => {
                    tcp.data.get_or_insert_with(Vec::new).extend_from_slice(d);
                    d.len() as u32
                }
            }
        } else {
            0
        };
        self.state = if read != sot_length { ST_NEOC } else { ST_TPHSOT };
        Ok(())
    }

    /// `opj_j2k_decode_tile` (with `opj_tcd_decode_tile`).
    fn decode_tile(&mut self, stream: &mut Stream, tileno: u32) -> Result<()> {
        if self.state & ST_DATA == 0 || tileno != self.current_tile_number {
            bail!("JPEG 2000: tile {tileno} is not ready to decode");
        }
        if self.tile_tcp(tileno).and_then(|t| t.data.as_ref()).is_none() {
            bail!("JPEG 2000: tile {tileno} has no data");
        }
        self.tcd_decode_tile(tileno)?;
        self.can_decode = false;
        self.state &= !ST_DATA;
        if stream.bytes_left() == 0 && self.state == ST_NEOC {
            return Ok(());
        }
        if self.state != ST_EOC {
            let m = self.read_marker(stream).ok_or_else(|| anyhow!("JPEG 2000: stream too short"))?;
            if m == MS_EOC {
                self.current_tile_number = 0;
                self.state = ST_EOC;
            } else if m != MS_SOT {
                if stream.bytes_left() == 0 {
                    self.state = ST_NEOC;
                    return Ok(());
                }
                bail!("JPEG 2000: stream too short, expected SOT");
            }
        }
        Ok(())
    }

    /// `opj_tcd_decode_tile` for whole-tile decoding.
    fn tcd_decode_tile(&mut self, tileno: u32) -> Result<()> {
        let mut tile = self.tile.take().ok_or_else(|| anyhow!("JPEG 2000: tile not initialised"))?;
        let tccps: Vec<Tccp> = self.tccps_of(tileno).to_vec();
        for tilec in tile.comps.iter_mut() {
            let min = tilec.minimum_num_resolutions as usize;
            let r = &tilec.resolutions[min - 1];
            let w = (r.x1 - r.x0) as u32 as u64;
            let h = (r.y1 - r.y0) as u32 as u64;
            check_pixels("tile component", w, h, self.max_pixels)?;
            tilec.data = zeroed_samples((w * h) as usize)?;
        }
        let comps_dxdy: Vec<(u32, u32)> = self.comps.iter().map(|c| (c.dx, c.dy)).collect();
        let mut resno_decoded: Vec<u32> = self.comps.iter().map(|c| c.resno_decoded).collect();
        {
            let geom = PiGeometry {
                tx0: self.tx0,
                ty0: self.ty0,
                tdx: self.tdx,
                tdy: self.tdy,
                tw: self.tw,
                img_x0: self.x0,
                img_y0: self.y0,
                img_x1: self.x1,
                img_y1: self.y1,
            };
            let img = ImageInfo { bounds: (self.x0, self.y0, self.x1, self.y1), comps_dxdy: &comps_dxdy };
            let ppm = self.ppm;
            let tcp = self.tcps[tileno as usize].as_deref_mut().expect("tile parameters exist");
            let mut tcp_copy = tcp.clone();
            tcp_copy.data = None;
            tcp_copy.ppt_buffer = None;
            let data = tcp.data.as_deref().unwrap_or(&[]);
            let hdr = if ppm {
                Some(HeaderSource { data: &self.ppm_buffer, off: &mut self.ppm_off })
            } else if tcp.ppt {
                Some(HeaderSource { data: tcp.ppt_buffer.as_deref().unwrap_or(&[]), off: &mut tcp.ppt_off })
            } else {
                None
            };
            t2::decode_packets(&mut tile, &tcp_copy, &tccps, &geom, &img, tileno, data, hdr, &mut resno_decoded)?;
        }
        {
            let tcp = self.tcps[tileno as usize].as_deref().expect("tile parameters exist");
            let data = tcp.data.as_deref().unwrap_or(&[]);
            let bounds = (self.x0, self.y0, self.x1, self.y1);
            for (compno, tilec) in tile.comps.iter_mut().enumerate() {
                let dxdy = (self.comps[compno].dx, self.comps[compno].dy);
                t1::decode_cblks(&mut self.t1, tilec, &tccps[compno], data, bounds, dxdy)?;
            }
        }
        for (compno, tilec) in tile.comps.iter_mut().enumerate() {
            let numres = resno_decoded[compno] + 1;
            let min = tilec.minimum_num_resolutions as usize;
            let mut data = std::mem::take(&mut tilec.data);
            if tccps[compno].qmfbid == 1 {
                dwt::decode_53(&tilec.resolutions, min, &mut data, numres)?;
            } else {
                dwt::decode_97(&tilec.resolutions, min, &mut data, numres)?;
            }
            tilec.data = data;
        }
        let mct_flag = self.tile_tcp(tileno).map(|t| t.mct).unwrap_or(0);
        mct::mct_decode(&mut tile.comps, mct_flag, tccps[0].qmfbid, &resno_decoded)?;
        for (compno, tilec) in tile.comps.iter_mut().enumerate() {
            let c = &self.comps[compno];
            mct::dc_level_shift(
                tilec,
                resno_decoded[compno],
                tccps[compno].qmfbid,
                tccps[compno].dc_level_shift,
                c.prec,
                c.sgnd,
            )?;
        }
        for (c, r) in self.comps.iter_mut().zip(resno_decoded) {
            c.resno_decoded = r;
        }
        self.tile = Some(tile);
        Ok(())
    }

    /// `opj_j2k_decode` / `opj_j2k_decode_tiles` / `opj_j2k_move_data_from_codec_to_output_image`.
    pub(super) fn decode(&mut self, stream: &mut Stream) -> Result<Image> {
        // Memory limits before any sample buffer exists.
        let area_w = u64::from(self.x1 - self.x0);
        let area_h = u64::from(self.y1 - self.y0);
        check_pixels("image", area_w, area_h, self.max_pixels)?;
        let mut total: u64 = 0;
        for c in &self.comps {
            check_pixels("image component", u64::from(c.w), u64::from(c.h), self.max_pixels)?;
            total += u64::from(c.w) * u64::from(c.h);
        }
        if total > self.max_pixels.saturating_mul(MAX_SAMPLES_PER_PIXEL) {
            bail!("JPEG 2000: image has too many samples ({total})");
        }
        let mut out: Vec<Option<Vec<i32>>> = vec![None; self.comps.len()];
        if self.tw == 1
            && self.th == 1
            && self.tx0 == 0
            && self.ty0 == 0
            && self.x0 == 0
            && self.y0 == 0
            && self.x1 == self.tdx
            && self.y1 == self.tdy
        {
            if !self.read_tile_header(stream)? {
                bail!("JPEG 2000: failed to decode tile 1/1");
            }
            let cur = self.current_tile_number;
            self.decode_tile(stream, cur)?;
            let tile = self.tile.take().ok_or_else(|| anyhow!("JPEG 2000: no tile"))?;
            for (o, tc) in out.iter_mut().zip(tile.comps) {
                *o = if tc.data.is_empty() { None } else { Some(tc.data) };
            }
        } else {
            let mut nr_tiles = 0u32;
            loop {
                // OpenJPEG first checks for a single tile whose data is still there; tile data
                // only exists between reading a tile header and decoding it, so that never
                // happens here.
                if !self.read_tile_header(stream)? {
                    break;
                }
                let tileno = self.current_tile_number;
                self.decode_tile(stream, tileno)?;
                self.update_image_data(&mut out)?;
                if let Some(t) = self.tcps[tileno as usize].as_deref_mut() {
                    t.data = None;
                }
                if stream.bytes_left() == 0 && self.state == ST_NEOC {
                    break;
                }
                nr_tiles += 1;
                if nr_tiles == self.tw * self.th {
                    break;
                }
            }
            if out.iter().any(|o| o.is_none()) {
                bail!("JPEG 2000: failed to decode all used components");
            }
        }
        let comps = self
            .comps
            .iter()
            .zip(out)
            .map(|(c, d)| Component {
                dx: c.dx,
                dy: c.dy,
                w: c.w,
                h: c.h,
                x0: c.x0,
                y0: c.y0,
                prec: c.prec,
                sgnd: c.sgnd,
                alpha: 0,
                data: d.unwrap_or_default(),
            })
            .collect();
        Ok(Image {
            x0: self.x0,
            y0: self.y0,
            x1: self.x1,
            y1: self.y1,
            color_space: super::ColorSpace::Unspecified,
            comps,
            icc: None,
        })
    }

    /// `opj_j2k_update_image_data` (whole-tile decoding).
    fn update_image_data(&mut self, out: &mut [Option<Vec<i32>>]) -> Result<()> {
        let tile = self.tile.as_mut().ok_or_else(|| anyhow!("JPEG 2000: no tile"))?;
        for (i, tilec) in tile.comps.iter_mut().enumerate() {
            let comp = &self.comps[i];
            let res = &tilec.resolutions[comp.resno_decoded as usize];
            let (res_x0, res_y0, res_x1, res_y1) = (res.x0, res.y0, res.x1, res.y1);
            let full = &tilec.resolutions[tilec.minimum_num_resolutions as usize - 1];
            let stride = (full.x1 - full.x0) as u32;
            if tilec.data.is_empty() {
                continue;
            }
            let width_src = (res_x1 - res_x0) as u32;
            let height_src = (res_y1 - res_y0) as u32;
            let x0_dest = comp.x0;
            let y0_dest = comp.y0;
            let x1_dest = x0_dest.wrapping_add(comp.w);
            let y1_dest = y0_dest.wrapping_add(comp.h);
            let (start_x_dest, off_x0_src, width_dest, off_x1_src): (u32, i32, u32, i32);
            if x0_dest < res_x0 as u32 {
                start_x_dest = res_x0 as u32 - x0_dest;
                off_x0_src = 0;
                if x1_dest >= res_x1 as u32 {
                    width_dest = width_src;
                    off_x1_src = 0;
                } else {
                    width_dest = x1_dest.wrapping_sub(res_x0 as u32);
                    off_x1_src = width_src.wrapping_sub(width_dest) as i32;
                }
            } else {
                start_x_dest = 0;
                off_x0_src = (x0_dest as i32).wrapping_sub(res_x0);
                if x1_dest >= res_x1 as u32 {
                    width_dest = width_src.wrapping_sub(off_x0_src as u32);
                    off_x1_src = 0;
                } else {
                    width_dest = comp.w;
                    off_x1_src = res_x1.wrapping_sub(x1_dest as i32);
                }
            }
            let (start_y_dest, off_y0_src, height_dest, off_y1_src): (u32, i32, u32, i32);
            if y0_dest < res_y0 as u32 {
                start_y_dest = res_y0 as u32 - y0_dest;
                off_y0_src = 0;
                if y1_dest >= res_y1 as u32 {
                    height_dest = height_src;
                    off_y1_src = 0;
                } else {
                    height_dest = y1_dest.wrapping_sub(res_y0 as u32);
                    off_y1_src = height_src.wrapping_sub(height_dest) as i32;
                }
            } else {
                start_y_dest = 0;
                off_y0_src = (y0_dest as i32).wrapping_sub(res_y0);
                if y1_dest >= res_y1 as u32 {
                    height_dest = height_src.wrapping_sub(off_y0_src as u32);
                    off_y1_src = 0;
                } else {
                    height_dest = comp.h;
                    off_y1_src = res_y1.wrapping_sub(y1_dest as i32);
                }
            }
            if off_x0_src < 0 || off_y0_src < 0 || off_x1_src < 0 || off_y1_src < 0 {
                bail!("JPEG 2000: tile does not fit the image");
            }
            if (width_dest as i32) < 0 || (height_dest as i32) < 0 {
                bail!("JPEG 2000: tile does not fit the image");
            }
            let start_src = off_x0_src as usize + off_y0_src as usize * stride as usize;
            let start_dest = start_x_dest as usize + start_y_dest as usize * comp.w as usize;
            let cw = comp.w as usize;
            let ch = comp.h as usize;
            if out[i].is_none()
                && start_src == 0
                && start_dest == 0
                && stride == comp.w
                && width_dest == comp.w
                && height_dest == comp.h
            {
                let mut d = std::mem::take(&mut tilec.data);
                if d.len() < cw * ch {
                    bail!("JPEG 2000: tile data smaller than the component");
                }
                d.truncate(cw * ch);
                out[i] = Some(d);
                continue;
            }
            if out[i].is_none() {
                if ch == 0 {
                    bail!("JPEG 2000: empty image component");
                }
                out[i] = Some(zeroed_samples(cw * ch)?);
            }
            let dest = out[i].as_mut().expect("set above");
            let (wd, hd) = (width_dest as usize, height_dest as usize);
            for j in 0..hd {
                let s = start_src + j * stride as usize;
                let t = start_dest + j * cw;
                let (Some(src), Some(dst)) = (tilec.data.get(s..s + wd), dest.get_mut(t..t + wd)) else {
                    bail!("JPEG 2000: tile does not fit the image");
                };
                dst.copy_from_slice(src);
            }
        }
        Ok(())
    }
}

/// A tile's parameters as `opj_j2k_copy_default_tcp_and_create_tcd` makes them.
fn fresh_tile_tcp(default: &Tcp) -> Tcp {
    let mut t = default.clone();
    t.cod = false;
    t.ppt = false;
    t.ppt_buffer = None;
    t.ppt_markers = Vec::new();
    t.current_tile_part_number = -1;
    t.nb_tile_parts = 0;
    t.data = None;
    t
}

/// `opj_j2k_need_nb_tile_parts_correction`.
fn need_nb_tile_parts_correction(stream: &mut Stream, tile_no: u32) -> Result<bool> {
    let backup = stream.tell();
    let result;
    loop {
        let m = match stream.read(2) {
            Some(d) if d.len() == 2 => read_be(d, 0, 2),
            _ => {
                stream.seek(backup);
                return Ok(false);
            }
        };
        if m != MS_SOT {
            stream.seek(backup);
            return Ok(false);
        }
        let size = match stream.read(2) {
            Some(d) if d.len() == 2 => read_be(d, 0, 2),
            _ => bail!("JPEG 2000: stream too short"),
        };
        if size != 10 {
            bail!("JPEG 2000: inconsistent marker size");
        }
        let d = stream.read_exact(8).ok_or_else(|| anyhow!("JPEG 2000: stream too short"))?;
        let tileno = read_be(d, 0, 2);
        let tot_len = read_be(d, 2, 4);
        let current_part = read_be(d, 6, 1);
        let num_parts = read_be(d, 7, 1);
        if tileno == tile_no {
            result = current_part == num_parts;
            break;
        }
        if tot_len < 14 {
            stream.seek(backup);
            return Ok(false);
        }
        let skip = u64::from(tot_len - 12);
        if stream.skip(skip) != skip as i64 {
            stream.seek(backup);
            return Ok(false);
        }
    }
    stream.seek(backup);
    Ok(result)
}

