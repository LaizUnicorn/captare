//! Rust port of OpenJPEG 2.5.3 (BSD-2-Clause, Copyright (c) 2002-2014 Universite catholique de Louvain (UCL), Belgium; Copyright (c) 2002-2014 Professor Benoit Macq; and the other OpenJPEG authors), see NOTICE.
//! Packet iterators (pi.c): the order in which a tile's packets appear, for the five
//! progression orders and progression order changes.
//!
//! OpenJPEG's `opj_pi_next_*` functions are resumable generators built with `goto`; here each
//! progression is a plain loop that hands every packet to a callback, which is equivalent
//! because the decoder consumes packets strictly in order.

use std::collections::HashSet;

use anyhow::{bail, Result};

use super::codestream::{Poc, Tccp, Tcp};

/// Progression orders (`OPJ_PROG_ORDER`).
pub(super) const PROG_UNKNOWN: i32 = -1;
const LRCP: i32 = 0;
const RLCP: i32 = 1;
const RPCL: i32 = 2;
const PCRL: i32 = 3;
const CPRL: i32 = 4;

#[derive(Clone, Copy, Default)]
struct PiResolution {
    pdx: u32,
    pdy: u32,
    pw: u32,
    ph: u32,
}

struct PiComp {
    dx: u32,
    dy: u32,
    resolutions: Vec<PiResolution>,
}

/// The current position in a progression (`opj_pi_poc_t` as the decoder uses it).
#[derive(Clone, Copy, Default)]
struct PiPoc {
    prg: i32,
    resno0: u32,
    compno0: u32,
    layno0: u32,
    precno0: u32,
    resno1: u32,
    compno1: u32,
    layno1: u32,
}

/// The "already seen" marks shared by all progressions of a tile (`pi->include`).
pub(super) struct Include {
    size: u32,
    bits: Vec<u64>,
    sparse: Option<HashSet<u32>>,
}

impl Include {
    fn new(size: u32) -> Self {
        if size <= 1 << 27 {
            Include { size, bits: vec![0; (size as usize).div_ceil(64)], sparse: None }
        } else {
            Include { size, bits: Vec::new(), sparse: Some(HashSet::new()) }
        }
    }

    /// Marks `index`; returns whether it was unmarked before.
    fn mark(&mut self, index: u32) -> bool {
        match &mut self.sparse {
            Some(set) => set.insert(index),
            None => {
                let word = &mut self.bits[(index / 64) as usize];
                let bit = 1u64 << (index % 64);
                let fresh = *word & bit == 0;
                *word |= bit;
                fresh
            }
        }
    }
}

/// A packet's identity.
#[derive(Clone, Copy, Debug)]
pub(super) struct Packet {
    pub compno: u32,
    pub resno: u32,
    pub precno: u32,
    pub layno: u32,
}

/// One progression of a tile (`opj_pi_iterator_t`).
pub(super) struct PacketIterator {
    tx0: u32,
    ty0: u32,
    tx1: u32,
    ty1: u32,
    step_p: u32,
    step_c: u32,
    step_r: u32,
    step_l: u32,
    comps: Vec<PiComp>,
    poc: PiPoc,
}

/// Tile geometry the iterators need.
pub(super) struct PiGeometry {
    pub tx0: u32,
    pub ty0: u32,
    pub tdx: u32,
    pub tdy: u32,
    pub tw: u32,
    pub img_x0: u32,
    pub img_y0: u32,
    pub img_x1: u32,
    pub img_y1: u32,
}

fn uint_ceildiv(a: u32, b: u32) -> u32 {
    ((u64::from(a) + u64::from(b) - 1) / u64::from(b)) as u32
}

fn uint_ceildivpow2(a: u32, b: u32) -> u32 {
    ((u64::from(a) + (1u64 << b) - 1) >> b) as u32
}

fn ceildiv_u64(a: u64, b: u64) -> u32 {
    a.div_ceil(b) as u32
}

/// `opj_pi_create_decode`: the iterators of a tile, one per progression order change (or one),
/// plus their shared include marks.
pub(super) fn create_decode(
    geom: &PiGeometry,
    comps_dxdy: &[(u32, u32)],
    tcp: &Tcp,
    tccps: &[Tccp],
    tileno: u32,
) -> Result<(Vec<PacketIterator>, Include)> {
    let numcomps = comps_dxdy.len() as u32;
    let p = tileno % geom.tw;
    let q = tileno / geom.tw;
    let l_tx0 = geom.tx0.wrapping_add(p.wrapping_mul(geom.tdx));
    let tx0 = l_tx0.max(geom.img_x0);
    let tx1 = l_tx0.saturating_add(geom.tdx).min(geom.img_x1);
    let l_ty0 = geom.ty0.wrapping_add(q.wrapping_mul(geom.tdy));
    let ty0 = l_ty0.max(geom.img_y0);
    let ty1 = l_ty0.saturating_add(geom.tdy).min(geom.img_y1);
    let mut max_prec = 0u32;
    let mut max_res = 0u32;
    let mut comps = Vec::with_capacity(comps_dxdy.len());
    for (compno, &(dx, dy)) in comps_dxdy.iter().enumerate() {
        let tccp = &tccps[compno];
        if tccp.numresolutions == 0 {
            bail!("JPEG 2000: component without resolutions");
        }
        let tcx0 = uint_ceildiv(tx0, dx);
        let tcy0 = uint_ceildiv(ty0, dy);
        let tcx1 = uint_ceildiv(tx1, dx);
        let tcy1 = uint_ceildiv(ty1, dy);
        max_res = max_res.max(tccp.numresolutions);
        let mut resolutions = Vec::with_capacity(tccp.numresolutions as usize);
        let mut level = tccp.numresolutions;
        for resno in 0..tccp.numresolutions as usize {
            level -= 1;
            let pdx = u32::from(tccp.prcw[resno]);
            let pdy = u32::from(tccp.prch[resno]);
            let rx0 = uint_ceildivpow2(tcx0, level);
            let ry0 = uint_ceildivpow2(tcy0, level);
            let rx1 = uint_ceildivpow2(tcx1, level);
            let ry1 = uint_ceildivpow2(tcy1, level);
            let px0 = (rx0 >> pdx) << pdx;
            let py0 = (ry0 >> pdy) << pdy;
            let px1 = uint_ceildivpow2(rx1, pdx) << pdx;
            let py1 = uint_ceildivpow2(ry1, pdy) << pdy;
            let pw = if rx0 == rx1 { 0 } else { px1.wrapping_sub(px0) >> pdx };
            let ph = if ry0 == ry1 { 0 } else { py1.wrapping_sub(py0) >> pdy };
            max_prec = max_prec.max(pw.wrapping_mul(ph));
            resolutions.push(PiResolution { pdx, pdy, pw, ph });
        }
        comps.push(PiComp { dx, dy, resolutions });
    }
    let step_p = 1u32;
    let step_c = max_prec.wrapping_mul(step_p);
    let step_r = numcomps.wrapping_mul(step_c);
    let step_l = max_res.wrapping_mul(step_r);
    if step_l > u32::MAX / (tcp.numlayers + 1) {
        bail!("JPEG 2000: too many packets in a tile");
    }
    let include_size = (tcp.numlayers + 1) * step_l;
    if include_size == 0 {
        bail!("JPEG 2000: tile without packets");
    }
    let include = Include::new(include_size);
    let bound = tcp.numpocs + 1;
    let mut pis = Vec::with_capacity(bound as usize);
    for pino in 0..bound as usize {
        let poc = if tcp.poc {
            let c: &Poc = &tcp.pocs[pino];
            PiPoc {
                prg: c.prg as i32,
                resno0: c.resno0,
                compno0: c.compno0,
                layno0: 0,
                precno0: 0,
                resno1: c.resno1,
                compno1: c.compno1,
                layno1: c.layno1.min(tcp.numlayers),
            }
        } else {
            PiPoc {
                prg: tcp.prg,
                resno0: 0,
                compno0: 0,
                layno0: 0,
                precno0: 0,
                resno1: max_res,
                compno1: numcomps,
                layno1: tcp.numlayers,
            }
        };
        let comps = comps
            .iter()
            .map(|c| PiComp { dx: c.dx, dy: c.dy, resolutions: c.resolutions.clone() })
            .collect();
        pis.push(PacketIterator { tx0, ty0, tx1, ty1, step_p, step_c, step_r, step_l, comps, poc });
    }
    Ok((pis, include))
}

impl PacketIterator {
    /// The progression order (`pi->poc.prg`).
    pub(super) fn prg(&self) -> i32 {
        self.poc.prg
    }

    fn index(&self, p: &Packet) -> u32 {
        p.layno
            .wrapping_mul(self.step_l)
            .wrapping_add(p.resno.wrapping_mul(self.step_r))
            .wrapping_add(p.compno.wrapping_mul(self.step_c))
            .wrapping_add(p.precno.wrapping_mul(self.step_p))
    }

    /// Visits a packet: `Ok(false)` ends the progression (index out of the include range).
    fn visit(
        &self,
        include: &mut Include,
        p: Packet,
        f: &mut dyn FnMut(Packet) -> Result<()>,
    ) -> Result<bool> {
        let index = self.index(&p);
        if index >= include.size {
            return Ok(false);
        }
        if include.mark(index) {
            f(p)?;
        }
        Ok(true)
    }

    /// Runs `f` on every packet of this progression, in order (`opj_pi_next` until false).
    pub(super) fn for_each(
        &mut self,
        include: &mut Include,
        f: &mut dyn FnMut(Packet) -> Result<()>,
    ) -> Result<()> {
        let numcomps = self.comps.len() as u32;
        if self.poc.compno0 >= numcomps || self.poc.compno1 > numcomps {
            return Ok(());
        }
        match self.poc.prg {
            LRCP => self.lrcp(include, f),
            RLCP => self.rlcp(include, f),
            RPCL => self.rpcl(include, f),
            PCRL => self.pcrl(include, f),
            CPRL => self.cprl(include, f),
            _ => Ok(()),
        }
    }

    fn lrcp(&mut self, include: &mut Include, f: &mut dyn FnMut(Packet) -> Result<()>) -> Result<()> {
        let poc = self.poc;
        for layno in poc.layno0..poc.layno1 {
            for resno in poc.resno0..poc.resno1 {
                for compno in poc.compno0..poc.compno1 {
                    let comp = &self.comps[compno as usize];
                    if resno as usize >= comp.resolutions.len() {
                        continue;
                    }
                    let res = comp.resolutions[resno as usize];
                    let precno1 = res.pw.wrapping_mul(res.ph);
                    for precno in poc.precno0..precno1 {
                        let p = Packet { compno, resno, precno, layno };
                        if !self.visit(include, p, f)? {
                            return Ok(());
                        }
                    }
                }
            }
        }
        Ok(())
    }

    fn rlcp(&mut self, include: &mut Include, f: &mut dyn FnMut(Packet) -> Result<()>) -> Result<()> {
        let poc = self.poc;
        for resno in poc.resno0..poc.resno1 {
            for layno in poc.layno0..poc.layno1 {
                for compno in poc.compno0..poc.compno1 {
                    let comp = &self.comps[compno as usize];
                    if resno as usize >= comp.resolutions.len() {
                        continue;
                    }
                    let res = comp.resolutions[resno as usize];
                    let precno1 = res.pw.wrapping_mul(res.ph);
                    for precno in poc.precno0..precno1 {
                        let p = Packet { compno, resno, precno, layno };
                        if !self.visit(include, p, f)? {
                            return Ok(());
                        }
                    }
                }
            }
        }
        Ok(())
    }

    /// The smallest precinct step on the reference grid over the given components.
    fn min_steps(&self, comps: std::ops::Range<usize>) -> (u32, u32) {
        let mut pdx_min = 0u32;
        let mut pdy_min = 0u32;
        for comp in &self.comps[comps] {
            let numres = comp.resolutions.len() as u32;
            for (resno, res) in comp.resolutions.iter().enumerate() {
                let sx = res.pdx + numres - 1 - resno as u32;
                if sx < 32 && comp.dx <= u32::MAX / (1u32 << sx) {
                    let dx = comp.dx * (1u32 << sx);
                    pdx_min = if pdx_min == 0 { dx } else { pdx_min.min(dx) };
                }
                let sy = res.pdy + numres - 1 - resno as u32;
                if sy < 32 && comp.dy <= u32::MAX / (1u32 << sy) {
                    let dy = comp.dy * (1u32 << sy);
                    pdy_min = if pdy_min == 0 { dy } else { pdy_min.min(dy) };
                }
            }
        }
        (pdx_min, pdy_min)
    }

    /// The precinct of `comp`/`resno` at reference grid point (x, y), if a packet starts there
    /// (the common body of RPCL, PCRL and CPRL).
    fn precinct_at(&self, compno: u32, resno: u32, x: u32, y: u32) -> Option<u32> {
        let comp = &self.comps[compno as usize];
        let res = comp.resolutions[resno as usize];
        let levelno = comp.resolutions.len() as u32 - 1 - resno;
        let dx = u64::from(comp.dx);
        let dy = u64::from(comp.dy);
        if levelno >= 64
            || ((dx << levelno) >> levelno) as u32 != comp.dx
            || ((dy << levelno) >> levelno) as u32 != comp.dy
        {
            return None;
        }
        let dxl = dx << levelno;
        let dyl = dy << levelno;
        let trx0 = ceildiv_u64(u64::from(self.tx0), dxl);
        let try0 = ceildiv_u64(u64::from(self.ty0), dyl);
        let trx1 = ceildiv_u64(u64::from(self.tx1), dxl);
        let try1 = ceildiv_u64(u64::from(self.ty1), dyl);
        let rpx = res.pdx + levelno;
        let rpy = res.pdy + levelno;
        if rpx >= 64
            || rpy >= 64
            || ((dx << rpx) >> rpx) as u32 != comp.dx
            || ((dy << rpy) >> rpy) as u32 != comp.dy
        {
            return None;
        }
        let ymod = (dy << rpy).max(1);
        let xmod = (dx << rpx).max(1);
        if !(u64::from(y).is_multiple_of(ymod)
            || (y == self.ty0 && !(u64::from(try0) << levelno).is_multiple_of(1u64 << rpy)))
        {
            return None;
        }
        if !(u64::from(x).is_multiple_of(xmod)
            || (x == self.tx0 && !(u64::from(trx0) << levelno).is_multiple_of(1u64 << rpx)))
        {
            return None;
        }
        if res.pw == 0 || res.ph == 0 {
            return None;
        }
        if trx0 == trx1 || try0 == try1 {
            return None;
        }
        let prci = (ceildiv_u64(u64::from(x), dxl) >> res.pdx).wrapping_sub(trx0 >> res.pdx);
        let prcj = (ceildiv_u64(u64::from(y), dyl) >> res.pdy).wrapping_sub(try0 >> res.pdy);
        Some(prci.wrapping_add(prcj.wrapping_mul(res.pw)))
    }

    /// Next grid position of the spatial loops; `None` when the step would wrap around.
    fn step(v: u32, d: u32) -> Option<u32> {
        v.checked_add(d - v % d)
    }

    fn rpcl(&mut self, include: &mut Include, f: &mut dyn FnMut(Packet) -> Result<()>) -> Result<()> {
        let (dx, dy) = self.min_steps(0..self.comps.len());
        if dx == 0 || dy == 0 {
            return Ok(());
        }
        let poc = self.poc;
        for resno in poc.resno0..poc.resno1 {
            let mut y = self.ty0;
            while y < self.ty1 {
                let mut x = self.tx0;
                while x < self.tx1 {
                    for compno in poc.compno0..poc.compno1 {
                        if resno as usize >= self.comps[compno as usize].resolutions.len() {
                            continue;
                        }
                        let Some(precno) = self.precinct_at(compno, resno, x, y) else {
                            continue;
                        };
                        for layno in poc.layno0..poc.layno1 {
                            let p = Packet { compno, resno, precno, layno };
                            if !self.visit(include, p, f)? {
                                return Ok(());
                            }
                        }
                    }
                    match Self::step(x, dx) {
                        Some(n) => x = n,
                        None => break,
                    }
                }
                match Self::step(y, dy) {
                    Some(n) => y = n,
                    None => break,
                }
            }
        }
        Ok(())
    }

    fn pcrl(&mut self, include: &mut Include, f: &mut dyn FnMut(Packet) -> Result<()>) -> Result<()> {
        let (dx, dy) = self.min_steps(0..self.comps.len());
        if dx == 0 || dy == 0 {
            return Ok(());
        }
        let poc = self.poc;
        let mut y = self.ty0;
        while y < self.ty1 {
            let mut x = self.tx0;
            while x < self.tx1 {
                for compno in poc.compno0..poc.compno1 {
                    let numres = self.comps[compno as usize].resolutions.len() as u32;
                    for resno in poc.resno0..poc.resno1.min(numres) {
                        let Some(precno) = self.precinct_at(compno, resno, x, y) else {
                            continue;
                        };
                        for layno in poc.layno0..poc.layno1 {
                            let p = Packet { compno, resno, precno, layno };
                            if !self.visit(include, p, f)? {
                                return Ok(());
                            }
                        }
                    }
                }
                match Self::step(x, dx) {
                    Some(n) => x = n,
                    None => break,
                }
            }
            match Self::step(y, dy) {
                Some(n) => y = n,
                None => break,
            }
        }
        Ok(())
    }

    fn cprl(&mut self, include: &mut Include, f: &mut dyn FnMut(Packet) -> Result<()>) -> Result<()> {
        let poc = self.poc;
        for compno in poc.compno0..poc.compno1 {
            let (dx, dy) = self.min_steps(compno as usize..compno as usize + 1);
            if dx == 0 || dy == 0 {
                return Ok(());
            }
            let numres = self.comps[compno as usize].resolutions.len() as u32;
            let mut y = self.ty0;
            while y < self.ty1 {
                let mut x = self.tx0;
                while x < self.tx1 {
                    for resno in poc.resno0..poc.resno1.min(numres) {
                        let Some(precno) = self.precinct_at(compno, resno, x, y) else {
                            continue;
                        };
                        for layno in poc.layno0..poc.layno1 {
                            let p = Packet { compno, resno, precno, layno };
                            if !self.visit(include, p, f)? {
                                return Ok(());
                            }
                        }
                    }
                    match Self::step(x, dx) {
                        Some(n) => x = n,
                        None => break,
                    }
                }
                match Self::step(y, dy) {
                    Some(n) => y = n,
                    None => break,
                }
            }
        }
        Ok(())
    }
}

