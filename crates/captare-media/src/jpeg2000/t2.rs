//! Rust port of OpenJPEG 2.5.3 (BSD-2-Clause, Copyright (c) 2002-2014 Universite catholique de Louvain (UCL), Belgium; Copyright (c) 2002-2014 Professor Benoit Macq; and the other OpenJPEG authors), see NOTICE.
//! Tier-2 decoding (t2.c, bio.c): packet headers and packet bodies, which give every code block
//! its coding passes and the byte ranges holding them.

use anyhow::{bail, Result};

use super::codestream::{Tccp, Tcp, CBLKSTY_LAZY, CBLKSTY_TERMALL, CSTY_EPH, CSTY_SOP};
use super::pi::{self, Packet, PiGeometry};
use super::tcd::{is_subband_area_of_interest, Cblk, Tile};

/// Bit reader of packet headers (`opj_bio_t`). Bytes past the end read as nothing, so bits
/// come out as zeros, like OpenJPEG's.
pub(super) struct Bio<'a> {
    data: &'a [u8],
    bp: usize,
    buf: u32,
    ct: u32,
}

impl<'a> Bio<'a> {
    pub(super) fn new(data: &'a [u8]) -> Self {
        Bio { data, bp: 0, buf: 0, ct: 0 }
    }

    fn bytein(&mut self) -> bool {
        self.buf = (self.buf << 8) & 0xffff;
        self.ct = if self.buf == 0xff00 { 7 } else { 8 };
        match self.data.get(self.bp) {
            Some(&b) => {
                self.buf |= u32::from(b);
                self.bp += 1;
                true
            }
            None => false,
        }
    }

    fn getbit(&mut self) -> u32 {
        if self.ct == 0 {
            self.bytein();
        }
        self.ct = self.ct.wrapping_sub(1);
        (self.buf >> (self.ct & 31)) & 1
    }

    pub(super) fn read(&mut self, n: u32) -> u32 {
        let mut v = 0u32;
        let mut i = n as i32 - 1;
        while i >= 0 {
            v |= self.getbit() << i;
            i -= 1;
        }
        v
    }

    fn inalign(&mut self) -> bool {
        if (self.buf & 0xff) == 0xff && !self.bytein() {
            return false;
        }
        self.ct = 0;
        true
    }

    fn numbytes(&self) -> usize {
        self.bp
    }
}

fn getcommacode(bio: &mut Bio) -> u32 {
    let mut n = 0u32;
    while bio.read(1) != 0 {
        n = n.wrapping_add(1);
        if n > 1 << 20 {
            // A run of ones this long only comes from 0xFF bytes past any sane header;
            // OpenJPEG would read on until the bits run out (deviation: stop early, and
            // the length bit count check then refuses the packet).
            break;
        }
    }
    n
}

fn getnumpasses(bio: &mut Bio) -> u32 {
    if bio.read(1) == 0 {
        return 1;
    }
    if bio.read(1) == 0 {
        return 2;
    }
    let n = bio.read(2);
    if n != 3 {
        return 3 + n;
    }
    let n = bio.read(5);
    if n != 31 {
        return 6 + n;
    }
    37 + bio.read(7)
}

fn floorlog2(mut a: u32) -> u32 {
    let mut l = 0;
    while a > 1 {
        a >>= 1;
        l += 1;
    }
    l
}

/// `opj_t2_init_seg`.
fn init_seg(cblk: &mut Cblk, index: u32, cblksty: u32, first: bool) {
    let prev_max = if index > 0 { cblk.seg_mut(index as usize - 1).maxpasses } else { 0 };
    let seg = cblk.seg_mut(index as usize);
    *seg = Default::default();
    seg.maxpasses = if cblksty & CBLKSTY_TERMALL != 0 {
        1
    } else if cblksty & CBLKSTY_LAZY != 0 {
        if first {
            10
        } else if prev_max == 1 || prev_max == 10 {
            2
        } else {
            1
        }
    } else {
        109
    };
}

/// Where packet headers come from: PPM/PPT data (with the consumed offset) or the tile data.
pub(super) struct HeaderSource<'a> {
    pub data: &'a [u8],
    pub off: &'a mut usize,
}

/// Image facts needed for the area-of-interest test.
pub(super) struct ImageInfo<'a> {
    pub bounds: (u32, u32, u32, u32),
    pub comps_dxdy: &'a [(u32, u32)],
}

/// `opj_t2_decode_packets`: reads all packets of a tile from `src`.
#[allow(clippy::too_many_arguments)]
pub(super) fn decode_packets(
    tile: &mut Tile,
    tcp: &Tcp,
    tccps: &[Tccp],
    geom: &PiGeometry,
    img: &ImageInfo,
    tileno: u32,
    src: &[u8],
    mut hdr: Option<HeaderSource>,
    resno_decoded: &mut [u32],
) -> Result<()> {
    let (mut pis, mut include) = pi::create_decode(geom, img.comps_dxdy, tcp, tccps, tileno)?;
    let mut pos = 0usize;
    let mut max_len = src.len() as u32;
    let numcomps = img.comps_dxdy.len();
    for it in pis.iter_mut() {
        if it.prg() == pi::PROG_UNKNOWN {
            bail!("JPEG 2000: unknown progression order");
        }
        let mut first_pass_failed = vec![true; numcomps];
        it.for_each(&mut include, &mut |p: Packet| {
            let compno = p.compno as usize;
            let tilec = &tile.comps[compno];
            let skip = if p.layno >= tcp.num_layers_to_decode
                || p.resno >= tilec.minimum_num_resolutions
            {
                true
            } else {
                let res = &tilec.resolutions[p.resno as usize];
                let mut skip = true;
                for band in &res.bands {
                    match band.precincts.get(p.precno as usize) {
                        Some(prec) => {
                            if is_subband_area_of_interest(
                                tilec,
                                tccps[compno].qmfbid,
                                img.bounds,
                                img.comps_dxdy[compno],
                                p.resno,
                                band.bandno,
                                (prec.x0 as u32, prec.y0 as u32, prec.x1 as u32, prec.y1 as u32),
                            ) {
                                skip = false;
                                break;
                            }
                        }
                        None => {
                            skip = false;
                            break;
                        }
                    }
                }
                skip
            };
            let read = if !skip {
                first_pass_failed[compno] = false;
                let n = decode_packet(tile, tcp, tccps, &p, src, pos, max_len, &mut hdr, false)?;
                resno_decoded[compno] = resno_decoded[compno].max(p.resno);
                n
            } else {
                decode_packet(tile, tcp, tccps, &p, src, pos, max_len, &mut hdr, true)?
            };
            if first_pass_failed[compno] && resno_decoded[compno] == 0 {
                resno_decoded[compno] = tile.comps[compno].minimum_num_resolutions - 1;
            }
            pos += read as usize;
            max_len -= read;
            Ok(())
        })?;
    }
    Ok(())
}

/// `opj_t2_decode_packet` / `opj_t2_skip_packet`: returns the bytes consumed from `src`.
#[allow(clippy::too_many_arguments)]
fn decode_packet(
    tile: &mut Tile,
    tcp: &Tcp,
    tccps: &[Tccp],
    p: &Packet,
    src: &[u8],
    pos: usize,
    max_len: u32,
    hdr: &mut Option<HeaderSource>,
    skip: bool,
) -> Result<u32> {
    let (present, header_read) =
        read_packet_header(tile, tcp, tccps, p, &src[pos..], max_len, hdr)?;
    let mut total = header_read;
    if present {
        let rest = max_len - header_read;
        let n = read_packet_data(tile, p, pos + header_read as usize, rest, skip)?;
        total += n;
    }
    Ok(total)
}

/// `opj_t2_read_packet_header`: returns (data present, bytes consumed from `src`).
fn read_packet_header(
    tile: &mut Tile,
    tcp: &Tcp,
    tccps: &[Tccp],
    p: &Packet,
    src: &[u8],
    max_len: u32,
    hdr: &mut Option<HeaderSource>,
) -> Result<(bool, u32)> {
    let compno = p.compno as usize;
    let cblksty = tccps[compno].cblksty;
    let res = &mut tile.comps[compno].resolutions[p.resno as usize];
    for band in res.bands.iter_mut() {
        if band.is_empty() {
            continue;
        }
        let Some(prc) = band.precincts.get_mut(p.precno as usize) else {
            bail!("JPEG 2000: invalid precinct");
        };
        if p.layno == 0 {
            if let Some(t) = prc.incltree.as_mut() {
                t.reset();
            }
            if let Some(t) = prc.imsbtree.as_mut() {
                t.reset();
            }
            for cblk in prc.cblks.iter_mut() {
                cblk.numsegs = 0;
                cblk.real_num_segs = 0;
            }
        }
    }
    let mut cur = 0usize;
    if tcp.csty & CSTY_SOP != 0 && max_len >= 6 && src[0] == 0xff && src[1] == 0x91 {
        cur += 6;
    }
    // The header bytes and where they start.
    let (hdata, hstart): (&[u8], usize) = match hdr {
        Some(h) => (h.data, *h.off),
        None => (&src[..max_len as usize], cur),
    };
    let hslice = hdata.get(hstart..).unwrap_or(&[]);
    let mut bio = Bio::new(hslice);
    let present = bio.read(1);
    if present == 0 {
        bio.inalign();
        let mut hlen = bio.numbytes();
        if tcp.csty & CSTY_EPH != 0 {
            if hslice.len() - hlen < 2 {
                bail!("JPEG 2000: not enough space for the expected EPH marker");
            }
            if hslice[hlen] != 0xff || hslice[hlen + 1] != 0x92 {
                bail!("JPEG 2000: expected EPH marker");
            }
            hlen += 2;
        }
        match hdr {
            Some(h) => *h.off += hlen,
            None => cur += hlen,
        }
        return Ok((false, cur as u32));
    }
    for band in res.bands.iter_mut() {
        if band.is_empty() {
            continue;
        }
        let numbps = band.numbps;
        let Some(prc) = band.precincts.get_mut(p.precno as usize) else {
            bail!("JPEG 2000: invalid precinct");
        };
        for (cblkno, cblk) in prc.cblks.iter_mut().enumerate() {
            let included = if cblk.numsegs == 0 {
                match prc.incltree.as_mut() {
                    Some(t) => t.decode(&mut bio, cblkno as u32, p.layno as i32 + 1),
                    None => 0,
                }
            } else {
                bio.read(1)
            };
            if included == 0 {
                cblk.numnewpasses = 0;
                continue;
            }
            if cblk.numsegs == 0 {
                let mut i = 0i32;
                if let Some(t) = prc.imsbtree.as_mut() {
                    while t.decode(&mut bio, cblkno as u32, i) == 0 {
                        i += 1;
                    }
                }
                cblk.numbps = (numbps as u32).wrapping_add(1).wrapping_sub(i as u32);
                cblk.numlenbits = 3;
            }
            cblk.numnewpasses = getnumpasses(&mut bio);
            let increment = getcommacode(&mut bio);
            cblk.numlenbits = cblk.numlenbits.wrapping_add(increment);
            let mut segno = 0u32;
            if cblk.numsegs == 0 {
                init_seg(cblk, 0, cblksty, true);
            } else {
                segno = cblk.numsegs - 1;
                let s = *cblk.seg_mut(segno as usize);
                if s.numpasses == s.maxpasses {
                    segno += 1;
                    init_seg(cblk, segno, cblksty, false);
                }
            }
            let mut n = cblk.numnewpasses as i32;
            let mut guard = 0u32;
            loop {
                guard += 1;
                if guard > 1000 {
                    bail!("JPEG 2000: inconsistent code block segments");
                }
                let numlenbits = cblk.numlenbits;
                let seg = cblk.seg_mut(segno as usize);
                seg.numnewpasses =
                    (seg.maxpasses.wrapping_sub(seg.numpasses) as i32).min(n) as u32;
                let bits = numlenbits.wrapping_add(floorlog2(seg.numnewpasses));
                if bits > 32 || numlenbits > 32 {
                    bail!("JPEG 2000: invalid bit number in packet header");
                }
                seg.newlen = bio.read(bits);
                n = n.wrapping_sub(seg.numnewpasses as i32);
                if n > 0 {
                    segno += 1;
                    init_seg(cblk, segno, cblksty, false);
                } else {
                    break;
                }
            }
        }
    }
    if !bio.inalign() {
        bail!("JPEG 2000: corrupted packet header");
    }
    let mut hlen = bio.numbytes();
    if tcp.csty & CSTY_EPH != 0 {
        if hslice.len() - hlen < 2 {
            bail!("JPEG 2000: not enough space for the expected EPH marker");
        }
        if hslice[hlen] != 0xff || hslice[hlen + 1] != 0x92 {
            bail!("JPEG 2000: expected EPH marker");
        }
        hlen += 2;
    }
    if hlen == 0 {
        bail!("JPEG 2000: empty packet header");
    }
    match hdr {
        Some(h) => *h.off += hlen,
        None => cur += hlen,
    }
    Ok((true, cur as u32))
}

/// `opj_t2_read_packet_data` / `opj_t2_skip_packet_data` (strict mode): `start` is the offset
/// of the body in the tile data, `max_len` the bytes left there.
fn read_packet_data(tile: &mut Tile, p: &Packet, start: usize, max_len: u32, skip: bool) -> Result<u32> {
    let res = &mut tile.comps[p.compno as usize].resolutions[p.resno as usize];
    let mut read: u64 = 0;
    for band in res.bands.iter_mut() {
        if band.is_empty() {
            continue;
        }
        let Some(prc) = band.precincts.get_mut(p.precno as usize) else {
            bail!("JPEG 2000: invalid precinct");
        };
        for cblk in prc.cblks.iter_mut() {
            if cblk.numnewpasses == 0 {
                continue;
            }
            if !skip && cblk.corrupted {
                cblk.chunks.clear();
                continue;
            }
            let mut segno;
            if cblk.numsegs == 0 {
                segno = 0usize;
                cblk.numsegs += 1;
            } else {
                segno = cblk.numsegs as usize - 1;
                let Some(&s) = cblk.segs.get(segno) else {
                    bail!("JPEG 2000: inconsistent code block segments");
                };
                if s.numpasses == s.maxpasses {
                    segno += 1;
                    cblk.numsegs += 1;
                }
            }
            loop {
                let Some(&seg) = cblk.segs.get(segno) else {
                    bail!("JPEG 2000: inconsistent code block segments");
                };
                if read + u64::from(seg.newlen) > u64::from(max_len) {
                    bail!("JPEG 2000: packet body too short for its code block data");
                }
                if !skip {
                    cblk.chunks.push((start + read as usize, seg.newlen));
                }
                read += u64::from(seg.newlen);
                let numnew = seg.numnewpasses;
                let s = &mut cblk.segs[segno];
                if !skip {
                    s.len = s.len.wrapping_add(s.newlen);
                }
                s.numpasses = s.numpasses.wrapping_add(numnew);
                if !skip {
                    s.real_num_passes = s.numpasses;
                }
                cblk.numnewpasses = cblk.numnewpasses.wrapping_sub(numnew);
                if cblk.numnewpasses > 0 {
                    segno += 1;
                    cblk.numsegs += 1;
                } else {
                    break;
                }
            }
            if !skip {
                cblk.real_num_segs = cblk.numsegs;
            }
        }
    }
    Ok(read as u32)
}
