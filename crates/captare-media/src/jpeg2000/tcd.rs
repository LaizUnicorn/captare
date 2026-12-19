//! Rust port of OpenJPEG 2.5.3 (BSD-2-Clause, Copyright (c) 2002-2014 Universite catholique de Louvain (UCL), Belgium; Copyright (c) 2002-2014 Professor Benoit Macq; and the other OpenJPEG authors), see NOTICE.
//! Tile coder/decoder structures (tcd.c, tgt.c): resolutions, bands, precincts, code blocks,
//! tag trees, and the construction of a tile's structure from its coding parameters.

use anyhow::{bail, Result};

use super::codestream::Tccp;

/// Cap on the precincts of one tile (all components), far above any real image (deviation:
/// OpenJPEG only stops at what memory allows).
const MAX_PRECINCTS_PER_TILE: u64 = 1 << 26;
/// Cap on the code blocks of one tile, same reasoning.
const MAX_CBLKS_PER_TILE: u64 = 1 << 26;

/// A code-block segment (`opj_tcd_seg_t`, decoder fields).
#[derive(Clone, Copy, Default)]
pub(super) struct Seg {
    pub len: u32,
    pub numpasses: u32,
    pub real_num_passes: u32,
    pub maxpasses: u32,
    pub numnewpasses: u32,
    pub newlen: u32,
}

/// A code block (`opj_tcd_cblk_dec_t`). Chunks are (offset into the tile data, length).
#[derive(Default)]
pub(super) struct Cblk {
    pub x0: i32,
    pub y0: i32,
    pub x1: i32,
    pub y1: i32,
    pub numbps: u32,
    pub numlenbits: u32,
    pub numnewpasses: u32,
    pub numsegs: u32,
    pub real_num_segs: u32,
    pub segs: Vec<Seg>,
    pub chunks: Vec<(usize, u32)>,
    pub corrupted: bool,
}

impl Cblk {
    /// The segment `index`, growing the list with zeroed segments like `opj_t2_init_seg`.
    pub(super) fn seg_mut(&mut self, index: usize) -> &mut Seg {
        if index >= self.segs.len() {
            let new_len = (index / 10 + 1) * 10;
            self.segs.resize(new_len, Seg::default());
        }
        &mut self.segs[index]
    }
}

/// A tag tree (`opj_tgt_tree_t`).
pub(super) struct TagTree {
    parent: Vec<u32>,
    value: Vec<i32>,
    low: Vec<i32>,
}

const NO_PARENT: u32 = u32::MAX;

impl TagTree {
    /// `opj_tgt_create`; `None` when the tree has no nodes.
    pub(super) fn new(numleafsh: u32, numleafsv: u32) -> Option<TagTree> {
        let mut nplh = [0i32; 32];
        let mut nplv = [0i32; 32];
        nplh[0] = numleafsh as i32;
        nplv[0] = numleafsv as i32;
        let mut numnodes: u64 = 0;
        let mut numlvls = 0usize;
        loop {
            let n = (i64::from(nplh[numlvls]) * i64::from(nplv[numlvls])) as u32;
            if numlvls + 1 >= 32 {
                return None;
            }
            nplh[numlvls + 1] = (nplh[numlvls] + 1) / 2;
            nplv[numlvls + 1] = (nplv[numlvls] + 1) / 2;
            numnodes += u64::from(n);
            numlvls += 1;
            if n <= 1 {
                break;
            }
        }
        if numnodes == 0 || numnodes > (MAX_CBLKS_PER_TILE * 2) {
            return None;
        }
        let numnodes = numnodes as usize;
        let mut parent = vec![NO_PARENT; numnodes];
        let mut node = 0usize;
        let mut parent_node = (numleafsh as usize) * (numleafsv as usize);
        let mut parent_node0 = parent_node;
        for i in 0..numlvls - 1 {
            for j in 0..nplv[i] {
                let mut k = nplh[i];
                loop {
                    k -= 1;
                    if k < 0 {
                        break;
                    }
                    parent[node] = parent_node as u32;
                    node += 1;
                    k -= 1;
                    if k >= 0 {
                        parent[node] = parent_node as u32;
                        node += 1;
                    }
                    parent_node += 1;
                }
                if (j & 1) != 0 || j == nplv[i] - 1 {
                    parent_node0 = parent_node;
                } else {
                    parent_node = parent_node0;
                    parent_node0 += nplh[i] as usize;
                }
            }
        }
        parent[node] = NO_PARENT;
        Some(TagTree { parent, value: vec![999; numnodes], low: vec![0; numnodes] })
    }

    /// `opj_tgt_reset`.
    pub(super) fn reset(&mut self) {
        self.value.iter_mut().for_each(|v| *v = 999);
        self.low.iter_mut().for_each(|v| *v = 0);
    }

    /// `opj_tgt_decode`.
    pub(super) fn decode(&mut self, bio: &mut super::t2::Bio, leafno: u32, threshold: i32) -> u32 {
        let mut stk = [0u32; 32];
        let mut sp = 0usize;
        let mut node = leafno as usize;
        if node >= self.parent.len() {
            return 0;
        }
        while self.parent[node] != NO_PARENT && sp < 31 {
            stk[sp] = node as u32;
            sp += 1;
            node = self.parent[node] as usize;
        }
        let mut low = 0i32;
        loop {
            if low > self.low[node] {
                self.low[node] = low;
            } else {
                low = self.low[node];
            }
            while low < threshold && low < self.value[node] {
                if bio.read(1) != 0 {
                    self.value[node] = low;
                } else {
                    low += 1;
                }
            }
            self.low[node] = low;
            if sp == 0 {
                break;
            }
            sp -= 1;
            node = stk[sp] as usize;
        }
        u32::from(self.value[node] < threshold)
    }
}

pub(super) struct Precinct {
    pub x0: i32,
    pub y0: i32,
    pub x1: i32,
    pub y1: i32,
    pub cblks: Vec<Cblk>,
    pub incltree: Option<TagTree>,
    pub imsbtree: Option<TagTree>,
}

pub(super) struct Band {
    pub x0: i32,
    pub y0: i32,
    pub x1: i32,
    pub y1: i32,
    pub bandno: u32,
    pub precincts: Vec<Precinct>,
    pub numbps: i32,
    pub stepsize: f32,
}

impl Band {
    /// `opj_tcd_is_band_empty`.
    pub(super) fn is_empty(&self) -> bool {
        self.x1.wrapping_sub(self.x0) == 0 || self.y1.wrapping_sub(self.y0) == 0
    }
}

pub(super) struct Resolution {
    pub x0: i32,
    pub y0: i32,
    pub x1: i32,
    pub y1: i32,
    pub pw: u32,
    pub ph: u32,
    pub bands: Vec<Band>,
}

pub(super) struct TileComp {
    pub x0: i32,
    pub y0: i32,
    pub x1: i32,
    pub y1: i32,
    pub numresolutions: u32,
    pub minimum_num_resolutions: u32,
    pub resolutions: Vec<Resolution>,
    pub data: Vec<i32>,
}

pub(super) struct Tile {
    pub comps: Vec<TileComp>,
}

fn int_ceildiv(a: i32, b: i32) -> i32 {
    ((i64::from(a) + i64::from(b) - 1) / i64::from(b)) as i32
}

fn int_ceildivpow2(a: i32, b: u32) -> i32 {
    ((i64::from(a) + (1i64 << b) - 1) >> b) as i32
}

fn int64_ceildivpow2(a: i64, b: u32) -> i32 {
    ((a + (1i64 << b) - 1) >> b) as i32
}

fn uint_ceildiv(a: u32, b: u32) -> u32 {
    ((u64::from(a) + u64::from(b) - 1) / u64::from(b)) as u32
}

fn uint_ceildivpow2(a: u32, b: u32) -> u32 {
    ((u64::from(a) + (1u64 << b) - 1) >> b) as u32
}

/// What `init_tile` needs about the image and the tiling.
pub(super) struct TileGeometry<'a> {
    pub tx0: u32,
    pub ty0: u32,
    pub tdx: u32,
    pub tdy: u32,
    pub tw: u32,
    pub img_x0: u32,
    pub img_y0: u32,
    pub img_x1: u32,
    pub img_y1: u32,
    /// Per component: (dx, dy, prec).
    pub comps: &'a [(u32, u32, u32)],
}

/// `opj_tcd_init_tile` for decoding.
pub(super) fn init_tile(geom: &TileGeometry, tccps: &[Tccp], tileno: u32) -> Result<Tile> {
    let p = tileno % geom.tw;
    let q = tileno / geom.tw;
    let l_tx0 = geom.tx0.wrapping_add(p.wrapping_mul(geom.tdx));
    let x0 = l_tx0.max(geom.img_x0) as i32;
    let x1 = l_tx0.saturating_add(geom.tdx).min(geom.img_x1) as i32;
    if x0 < 0 || x1 <= x0 {
        bail!("JPEG 2000: tile {tileno} has invalid horizontal bounds");
    }
    let l_ty0 = geom.ty0.wrapping_add(q.wrapping_mul(geom.tdy));
    let y0 = l_ty0.max(geom.img_y0) as i32;
    let y1 = l_ty0.saturating_add(geom.tdy).min(geom.img_y1) as i32;
    if y0 < 0 || y1 <= y0 {
        bail!("JPEG 2000: tile {tileno} has invalid vertical bounds");
    }
    if tccps.first().map(|t| t.numresolutions).unwrap_or(0) == 0 {
        bail!("JPEG 2000: tile {tileno} has no resolutions");
    }
    let mut total_precincts: u64 = 0;
    let mut total_cblks: u64 = 0;
    let mut comps = Vec::with_capacity(geom.comps.len());
    for (compno, &(dx, dy, prec)) in geom.comps.iter().enumerate() {
        let tccp = &tccps[compno];
        let tcx0 = int_ceildiv(x0, dx as i32);
        let tcy0 = int_ceildiv(y0, dy as i32);
        let tcx1 = int_ceildiv(x1, dx as i32);
        let tcy1 = int_ceildiv(y1, dy as i32);
        let numres = tccp.numresolutions;
        if numres == 0 || numres > 33 {
            bail!("JPEG 2000: invalid number of resolutions");
        }
        let mut resolutions = Vec::with_capacity(numres as usize);
        let mut level = numres;
        let mut stepno = 0usize;
        for resno in 0..numres as usize {
            level -= 1;
            let rx0 = int_ceildivpow2(tcx0, level);
            let ry0 = int_ceildivpow2(tcy0, level);
            let rx1 = int_ceildivpow2(tcx1, level);
            let ry1 = int_ceildivpow2(tcy1, level);
            let pdx = u32::from(tccp.prcw[resno]);
            let pdy = u32::from(tccp.prch[resno]);
            let tl_prc_x = (rx0 >> pdx).wrapping_shl(pdx);
            let tl_prc_y = (ry0 >> pdy).wrapping_shl(pdy);
            let tmp = (int_ceildivpow2(rx1, pdx) as u32).wrapping_shl(pdx);
            if tmp > i32::MAX as u32 {
                bail!("JPEG 2000: precinct grid exceeds integer range");
            }
            let br_prc_x = tmp as i32;
            let tmp = (int_ceildivpow2(ry1, pdy) as u32).wrapping_shl(pdy);
            if tmp > i32::MAX as u32 {
                bail!("JPEG 2000: precinct grid exceeds integer range");
            }
            let br_prc_y = tmp as i32;
            let pw = if rx0 == rx1 { 0 } else { (br_prc_x.wrapping_sub(tl_prc_x) >> pdx) as u32 };
            let ph = if ry0 == ry1 { 0 } else { (br_prc_y.wrapping_sub(tl_prc_y) >> pdy) as u32 };
            if pw != 0 && u32::MAX / pw < ph {
                bail!("JPEG 2000: too many precincts");
            }
            let nb_precincts = pw * ph;
            if u32::MAX / 56 < nb_precincts {
                bail!("JPEG 2000: too many precincts");
            }
            let (tlcbgx, tlcbgy, cbgwexpn, cbghexpn, numbands) = if resno == 0 {
                (tl_prc_x, tl_prc_y, pdx, pdy, 1)
            } else {
                (
                    int_ceildivpow2(tl_prc_x, 1),
                    int_ceildivpow2(tl_prc_y, 1),
                    pdx.wrapping_sub(1),
                    pdy.wrapping_sub(1),
                    3,
                )
            };
            if cbgwexpn > 30 || cbghexpn > 30 {
                bail!("JPEG 2000: invalid precinct size");
            }
            let cblkwexpn = tccp.cblkw.min(cbgwexpn);
            let cblkhexpn = tccp.cblkh.min(cbghexpn);
            let mut bands = Vec::with_capacity(numbands);
            for bandno in 0..numbands as u32 {
                let (bno, bx0, by0, bx1, by1);
                if resno == 0 {
                    bno = 0;
                    bx0 = int_ceildivpow2(tcx0, level);
                    by0 = int_ceildivpow2(tcy0, level);
                    bx1 = int_ceildivpow2(tcx1, level);
                    by1 = int_ceildivpow2(tcy1, level);
                } else {
                    bno = bandno + 1;
                    let x0b = i64::from(bno & 1);
                    let y0b = i64::from(bno >> 1);
                    bx0 = int64_ceildivpow2(i64::from(tcx0) - (x0b << level), level + 1);
                    by0 = int64_ceildivpow2(i64::from(tcy0) - (y0b << level), level + 1);
                    bx1 = int64_ceildivpow2(i64::from(tcx1) - (x0b << level), level + 1);
                    by1 = int64_ceildivpow2(i64::from(tcy1) - (y0b << level), level + 1);
                }
                let step = tccp.stepsizes[stepno.min(96)];
                stepno += 1;
                let log2_gain: i32 = if tccp.qmfbid == 0 || bno == 0 {
                    0
                } else if bno == 3 {
                    2
                } else {
                    1
                };
                let rb = prec as i32 + log2_gain;
                let stepsize = ((1.0 + f64::from(step.mant) / 2048.0)
                    * 2f64.powi(rb - i32::from(step.expn))) as f32;
                let numbps = i32::from(step.expn) + tccp.numgbits as i32 - 1;
                total_precincts += u64::from(nb_precincts);
                if total_precincts > MAX_PRECINCTS_PER_TILE {
                    bail!("JPEG 2000: too many precincts in tile {tileno}");
                }
                let mut precincts = Vec::with_capacity(nb_precincts as usize);
                for precno in 0..nb_precincts {
                    let cbgxstart = tlcbgx
                        .wrapping_add(((precno % pw) as i32).wrapping_mul(1i32 << cbgwexpn));
                    let cbgystart = tlcbgy
                        .wrapping_add(((precno / pw) as i32).wrapping_mul(1i32 << cbghexpn));
                    let cbgxend = cbgxstart.wrapping_add(1i32 << cbgwexpn);
                    let cbgyend = cbgystart.wrapping_add(1i32 << cbghexpn);
                    let px0 = cbgxstart.max(bx0);
                    let py0 = cbgystart.max(by0);
                    let px1 = cbgxend.min(bx1);
                    let py1 = cbgyend.min(by1);
                    let tlcblkx = (px0 >> cblkwexpn).wrapping_shl(cblkwexpn);
                    let tlcblky = (py0 >> cblkhexpn).wrapping_shl(cblkhexpn);
                    let brcblkx = int_ceildivpow2(px1, cblkwexpn).wrapping_shl(cblkwexpn);
                    let brcblky = int_ceildivpow2(py1, cblkhexpn).wrapping_shl(cblkhexpn);
                    let cw = (brcblkx.wrapping_sub(tlcblkx) >> cblkwexpn) as u32;
                    let ch = (brcblky.wrapping_sub(tlcblky) >> cblkhexpn) as u32;
                    let nb_cblks_wide = u64::from(cw) * u64::from(ch);
                    let nb_cblks = cw.wrapping_mul(ch);
                    if u32::MAX / 88 < nb_cblks {
                        bail!("JPEG 2000: size of code block data exceeds system limits");
                    }
                    total_cblks += nb_cblks_wide;
                    if nb_cblks_wide != u64::from(nb_cblks) || total_cblks > MAX_CBLKS_PER_TILE {
                        bail!("JPEG 2000: too many code blocks in tile {tileno}");
                    }
                    let incltree = TagTree::new(cw, ch);
                    let imsbtree = TagTree::new(cw, ch);
                    let mut cblks = Vec::with_capacity(nb_cblks as usize);
                    for cblkno in 0..nb_cblks {
                        let cx = tlcblkx
                            .wrapping_add(((cblkno % cw) as i32).wrapping_mul(1i32 << cblkwexpn));
                        let cy = tlcblky
                            .wrapping_add(((cblkno / cw) as i32).wrapping_mul(1i32 << cblkhexpn));
                        let cxe = cx.wrapping_add(1i32 << cblkwexpn);
                        let cye = cy.wrapping_add(1i32 << cblkhexpn);
                        cblks.push(Cblk {
                            x0: cx.max(px0),
                            y0: cy.max(py0),
                            x1: cxe.min(px1),
                            y1: cye.min(py1),
                            segs: vec![Seg::default(); 10],
                            ..Cblk::default()
                        });
                    }
                    precincts.push(Precinct {
                        x0: px0,
                        y0: py0,
                        x1: px1,
                        y1: py1,
                        cblks,
                        incltree,
                        imsbtree,
                    });
                }
                bands.push(Band {
                    x0: bx0,
                    y0: by0,
                    x1: bx1,
                    y1: by1,
                    bandno: bno,
                    precincts,
                    numbps,
                    stepsize,
                });
            }
            resolutions.push(Resolution { x0: rx0, y0: ry0, x1: rx1, y1: ry1, pw, ph, bands });
        }
        comps.push(TileComp {
            x0: tcx0,
            y0: tcy0,
            x1: tcx1,
            y1: tcy1,
            numresolutions: numres,
            minimum_num_resolutions: numres,
            resolutions,
            data: Vec::new(),
        });
    }
    Ok(Tile { comps })
}

/// `opj_tcd_is_subband_area_of_interest` with the decoding window equal to the image area.
#[allow(clippy::too_many_arguments)]
pub(super) fn is_subband_area_of_interest(
    tilec: &TileComp,
    qmfbid: u32,
    img: (u32, u32, u32, u32),
    dxdy: (u32, u32),
    resno: u32,
    bandno: u32,
    band: (u32, u32, u32, u32),
) -> bool {
    let filter_margin: u32 = if qmfbid == 1 { 2 } else { 3 };
    let tcx0 = (tilec.x0 as u32).max(uint_ceildiv(img.0, dxdy.0));
    let tcy0 = (tilec.y0 as u32).max(uint_ceildiv(img.1, dxdy.1));
    let tcx1 = (tilec.x1 as u32).min(uint_ceildiv(img.2, dxdy.0));
    let tcy1 = (tilec.y1 as u32).min(uint_ceildiv(img.3, dxdy.1));
    let nb = if resno == 0 { tilec.numresolutions - 1 } else { tilec.numresolutions - resno };
    let x0b = bandno & 1;
    let y0b = bandno >> 1;
    let f = |tc: u32, b: u32| -> u32 {
        if nb == 0 {
            tc
        } else {
            let off = ((1u64 << (nb - 1)) * u64::from(b)) as u32;
            if tc <= off {
                0
            } else {
                uint_ceildivpow2(tc - off, nb)
            }
        }
    };
    let mut tbx0 = f(tcx0, x0b);
    let mut tby0 = f(tcy0, y0b);
    let mut tbx1 = f(tcx1, x0b);
    let mut tby1 = f(tcy1, y0b);
    tbx0 = tbx0.saturating_sub(filter_margin);
    tby0 = tby0.saturating_sub(filter_margin);
    tbx1 = tbx1.saturating_add(filter_margin);
    tby1 = tby1.saturating_add(filter_margin);
    band.0 < tbx1 && band.1 < tby1 && band.2 > tbx0 && band.3 > tby0
}
