//! Rust port of OpenJPEG 2.5.3 (BSD-2-Clause, Copyright (c) 2002-2014 Universite catholique de Louvain (UCL), Belgium; Copyright (c) 2002-2014 Professor Benoit Macq; and the other OpenJPEG authors), see NOTICE.
//! JP2 file format reading (jp2.c): boxes, colour specification, palette, component mapping
//! and channel definitions applied to the decoded codestream.

use anyhow::{bail, Result};

use super::codestream::Codestream;
use super::{read_be, ColorSpace, Image, Stream};

const JP2_JP: u32 = 0x6a50_2020;
const JP2_FTYP: u32 = 0x6674_7970;
const JP2_JP2H: u32 = 0x6a70_3268;
const JP2_IHDR: u32 = 0x6968_6472;
const JP2_COLR: u32 = 0x636f_6c72;
const JP2_BPCC: u32 = 0x6270_6363;
const JP2_PCLR: u32 = 0x7063_6c72;
const JP2_CMAP: u32 = 0x636d_6170;
const JP2_CDEF: u32 = 0x6364_6566;
const JP2_JP2C: u32 = 0x6a70_3263;

const STATE_NONE: u32 = 0x0;
const STATE_SIGNATURE: u32 = 0x1;
const STATE_FILE_TYPE: u32 = 0x2;
const STATE_HEADER: u32 = 0x4;
const STATE_CODESTREAM: u32 = 0x8;
/// `JP2_STATE_UNKNOWN`: or-ing it in sets every state flag, as in OpenJPEG.
const STATE_UNKNOWN: u32 = 0x7fff_ffff;

struct CmapComp {
    cmp: u16,
    mtyp: u8,
    pcol: u8,
}

struct Pclr {
    entries: Vec<u32>,
    channel_size: Vec<u8>,
    channel_sign: Vec<u8>,
    nr_entries: u16,
    nr_channels: u8,
    cmap: Option<Vec<CmapComp>>,
}

#[derive(Clone, Copy)]
struct CdefInfo {
    cn: u16,
    typ: u16,
    asoc: u16,
}

#[derive(Default)]
struct Jp2 {
    state: u32,
    has_jp2h: bool,
    has_ihdr: bool,
    w: u32,
    h: u32,
    numcomps: u32,
    comps_read: bool,
    enumcs: u32,
    has_colr: bool,
    icc: Option<Vec<u8>>,
    pclr: Option<Pclr>,
    cdef: Option<Vec<CdefInfo>>,
}

/// Box header (`opj_jp2_read_boxhdr`): (length, type, header bytes), `None` on a short read
/// or an invalid extended length.
fn read_boxhdr(stream: &mut Stream) -> Option<(u32, u32, u32)> {
    let d = stream.read(8)?;
    if d.len() != 8 {
        return None;
    }
    let mut length = read_be(d, 0, 4);
    let typ = read_be(d, 4, 4);
    if length == 0 {
        let left = stream.bytes_left();
        if left > u64::from(0xFFFF_FFFFu32 - 8) {
            return None;
        }
        return Some((left as u32 + 8, typ, 8));
    }
    if length == 1 {
        let x = stream.read(8)?;
        if x.len() != 8 {
            return None;
        }
        if read_be(x, 0, 4) != 0 {
            return None;
        }
        length = read_be(x, 4, 4);
        return Some((length, typ, 16));
    }
    Some((length, typ, 8))
}

impl Jp2 {
    /// `opj_jp2_read_header_procedure`.
    fn read_header_procedure(&mut self, stream: &mut Stream) -> Result<()> {
        while let Some((length, typ, nb_read)) = read_boxhdr(stream) {
            if typ == JP2_JP2C {
                if self.state & STATE_HEADER != 0 {
                    self.state |= STATE_CODESTREAM;
                    return Ok(());
                }
                bail!("JP2: codestream box found before the JP2 header");
            } else if length == 0 {
                bail!("JP2: cannot handle box of undefined sizes");
            } else if length < nb_read {
                bail!("JP2: box length is inconsistent");
            }
            let top = matches!(typ, JP2_JP | JP2_FTYP | JP2_JP2H);
            let img = is_img_box(typ);
            let data_size = length - nb_read;
            if top || img {
                if !top && self.state & STATE_HEADER == 0 {
                    self.state |= STATE_UNKNOWN;
                    if stream.skip(u64::from(data_size)) != i64::from(data_size) {
                        bail!("JP2: problem with skipping JPEG 2000 box, stream error");
                    }
                    continue;
                }
                if u64::from(data_size) > stream.bytes_left() {
                    bail!("JP2: invalid box size");
                }
                let data = match stream.read(data_size as usize) {
                    Some(d) if d.len() == data_size as usize => d,
                    _ => bail!("JP2: problem with reading JPEG 2000 box, stream error"),
                };
                match typ {
                    JP2_JP => self.read_jp(data)?,
                    JP2_FTYP => self.read_ftyp(data)?,
                    JP2_JP2H => self.read_jp2h(data)?,
                    _ => self.read_img_box(typ, data)?,
                }
            } else {
                if self.state & STATE_SIGNATURE == 0 {
                    bail!("JP2: malformed JP2 file format: first box must be the signature box");
                }
                if self.state & STATE_FILE_TYPE == 0 {
                    bail!("JP2: malformed JP2 file format: second box must be the file type box");
                }
                self.state |= STATE_UNKNOWN;
                if stream.skip(u64::from(data_size)) != i64::from(data_size) {
                    if self.state & STATE_CODESTREAM != 0 {
                        return Ok(());
                    }
                    bail!("JP2: problem with skipping JPEG 2000 box, stream error");
                }
            }
        }
        Ok(())
    }

    fn read_img_box(&mut self, typ: u32, d: &[u8]) -> Result<()> {
        match typ {
            JP2_IHDR => self.read_ihdr(d),
            JP2_COLR => self.read_colr(d),
            JP2_BPCC => self.read_bpcc(d),
            JP2_PCLR => self.read_pclr(d),
            JP2_CMAP => self.read_cmap(d),
            JP2_CDEF => self.read_cdef(d),
            _ => Ok(()),
        }
    }

    fn read_jp(&mut self, d: &[u8]) -> Result<()> {
        if self.state != STATE_NONE {
            bail!("JP2: the signature box must be first");
        }
        if d.len() != 4 {
            bail!("JP2: error with JP signature box size");
        }
        if read_be(d, 0, 4) != 0x0d0a_870a {
            bail!("JP2: error with JP signature box");
        }
        self.state |= STATE_SIGNATURE;
        Ok(())
    }

    fn read_ftyp(&mut self, d: &[u8]) -> Result<()> {
        if self.state != STATE_SIGNATURE {
            bail!("JP2: the file type box must come right after the signature box");
        }
        if d.len() < 8 {
            bail!("JP2: error with FTYP box size");
        }
        if (d.len() - 8) & 3 != 0 {
            bail!("JP2: error with FTYP box size");
        }
        self.state |= STATE_FILE_TYPE;
        Ok(())
    }

    fn read_jp2h(&mut self, d: &[u8]) -> Result<()> {
        if self.state & STATE_FILE_TYPE != STATE_FILE_TYPE {
            bail!("JP2: the file type box must come before the JP2 header box");
        }
        let mut size = d.len() as u32;
        let mut p = 0usize;
        let mut has_ihdr = false;
        while size > 0 {
            if size < 8 {
                bail!("JP2: cannot handle box sizes higher than 2^32");
            }
            let mut length = read_be(d, p, 4);
            let typ = read_be(d, p + 4, 4);
            let mut box_size = 8u32;
            if length == 1 {
                if size < 16 {
                    bail!("JP2: cannot handle XL box of less than 16 bytes");
                }
                if read_be(d, p + 8, 4) != 0 {
                    bail!("JP2: cannot handle box sizes higher than 2^32");
                }
                box_size += 8;
                length = read_be(d, p + 12, 4);
                if length == 0 {
                    bail!("JP2: cannot handle box of undefined sizes");
                }
            } else if length == 0 {
                bail!("JP2: cannot handle box of undefined sizes");
            }
            if length < box_size {
                bail!("JP2: box length is inconsistent");
            }
            if length > size {
                bail!("JP2: stream error while reading JP2 header box: box length is inconsistent");
            }
            let start = p + box_size as usize;
            let end = p + length as usize;
            if is_img_box(typ) {
                self.read_img_box(typ, &d[start..end])?;
            }
            if typ == JP2_IHDR {
                has_ihdr = true;
            }
            p = end;
            size -= length;
        }
        if !has_ihdr {
            bail!("JP2: stream error while reading JP2 header box: no ihdr box");
        }
        self.state |= STATE_HEADER;
        self.has_jp2h = true;
        Ok(())
    }

    fn read_ihdr(&mut self, d: &[u8]) -> Result<()> {
        if self.comps_read {
            return Ok(());
        }
        if d.len() != 14 {
            bail!("JP2: bad image header box (bad size)");
        }
        self.h = read_be(d, 0, 4);
        self.w = read_be(d, 4, 4);
        self.numcomps = read_be(d, 8, 2);
        if self.h < 1 || self.w < 1 || self.numcomps < 1 {
            bail!("JP2: wrong values for width, height or number of components");
        }
        if self.numcomps > 16384 {
            bail!("JP2: invalid number of components");
        }
        self.comps_read = true;
        self.has_ihdr = true;
        Ok(())
    }

    fn read_bpcc(&mut self, d: &[u8]) -> Result<()> {
        let numcomps = if self.comps_read { self.numcomps } else { 0 };
        if d.len() as u32 != numcomps {
            bail!("JP2: bad BPCC header box (bad size)");
        }
        Ok(())
    }

    fn read_colr(&mut self, d: &[u8]) -> Result<()> {
        if d.len() < 3 {
            bail!("JP2: bad COLR header box (bad size)");
        }
        if self.has_colr {
            return Ok(());
        }
        let meth = d[0];
        if meth == 1 {
            if d.len() < 7 {
                bail!("JP2: bad COLR header box (bad size)");
            }
            self.enumcs = read_be(d, 3, 4);
            if self.enumcs == 14 {
                // CIELab: OpenJPEG keeps its parameters as a pseudo profile of length 0.
                self.icc = None;
            }
            self.has_colr = true;
        } else if meth == 2 {
            let icc_len = d.len() - 3;
            if icc_len == 0 {
                bail!("JP2: not enough memory for the ICC profile");
            }
            self.icc = Some(d[3..].to_vec());
            self.has_colr = true;
        }
        Ok(())
    }

    fn read_pclr(&mut self, d: &[u8]) -> Result<()> {
        if self.pclr.is_some() {
            bail!("JP2: only one PCLR box is allowed");
        }
        if d.len() < 3 {
            bail!("JP2: bad PCLR header box (bad size)");
        }
        let nr_entries = read_be(d, 0, 2) as u16;
        if nr_entries == 0 || nr_entries > 1024 {
            bail!("JP2: invalid PCLR box, reports {nr_entries} entries");
        }
        let nr_channels = d[2];
        if nr_channels == 0 {
            bail!("JP2: invalid PCLR box, reports 0 palette columns");
        }
        if d.len() < 3 + nr_channels as usize {
            bail!("JP2: bad PCLR header box (bad size)");
        }
        let mut channel_size = Vec::with_capacity(nr_channels as usize);
        let mut channel_sign = Vec::with_capacity(nr_channels as usize);
        for i in 0..nr_channels as usize {
            let v = d[3 + i];
            channel_size.push((v & 0x7f) + 1);
            channel_sign.push(u8::from(v & 0x80 != 0));
        }
        let mut entries = Vec::with_capacity(nr_entries as usize * nr_channels as usize);
        let mut p = 3 + nr_channels as usize;
        let mut ok = true;
        'outer: for _ in 0..nr_entries {
            for &cs in channel_size.iter() {
                let bytes = ((cs as usize + 7) >> 3).min(4);
                if d.len() < p + bytes {
                    ok = false;
                    break 'outer;
                }
                entries.push(read_be(d, p, bytes));
                p += bytes;
            }
        }
        self.pclr = Some(Pclr { entries, channel_size, channel_sign, nr_entries, nr_channels, cmap: None });
        if !ok {
            bail!("JP2: bad PCLR header box (bad size)");
        }
        Ok(())
    }

    fn read_cmap(&mut self, d: &[u8]) -> Result<()> {
        let Some(pclr) = self.pclr.as_mut() else {
            bail!("JP2: need to read a PCLR box before the CMAP box");
        };
        if pclr.cmap.is_some() {
            bail!("JP2: only one CMAP box is allowed");
        }
        let n = pclr.nr_channels as usize;
        if d.len() < n * 4 {
            bail!("JP2: insufficient data for CMAP box");
        }
        let cmap = (0..n)
            .map(|i| CmapComp {
                cmp: read_be(d, 4 * i, 2) as u16,
                mtyp: d[4 * i + 2],
                pcol: d[4 * i + 3],
            })
            .collect();
        pclr.cmap = Some(cmap);
        Ok(())
    }

    fn read_cdef(&mut self, d: &[u8]) -> Result<()> {
        if self.cdef.is_some() {
            bail!("JP2: duplicate CDEF box");
        }
        if d.len() < 2 {
            bail!("JP2: insufficient data for CDEF box");
        }
        let n = read_be(d, 0, 2) as u16;
        if n == 0 {
            bail!("JP2: number of channel description is equal to zero in CDEF box");
        }
        if d.len() < 2 + n as usize * 6 {
            bail!("JP2: insufficient data for CDEF box");
        }
        let info = (0..n as usize)
            .map(|i| CdefInfo {
                cn: read_be(d, 2 + 6 * i, 2) as u16,
                typ: read_be(d, 4 + 6 * i, 2) as u16,
                asoc: read_be(d, 6 + 6 * i, 2) as u16,
            })
            .collect();
        self.cdef = Some(info);
        Ok(())
    }

    /// `opj_jp2_check_color`.
    fn check_color(&mut self, image: &Image) -> Result<()> {
        let numcomps = image.comps.len() as u32;
        if let Some(info) = &self.cdef {
            let mut nr_channels = numcomps;
            if let Some(p) = self.pclr.as_ref().filter(|p| p.cmap.is_some()) {
                nr_channels = u32::from(p.nr_channels);
            }
            for c in info {
                if u32::from(c.cn) >= nr_channels {
                    bail!("JP2: invalid component index {} (>= {nr_channels})", c.cn);
                }
                if c.asoc == 65535 {
                    continue;
                }
                if c.asoc > 0 && u32::from(c.asoc - 1) >= nr_channels {
                    bail!("JP2: invalid component index {} (>= {nr_channels})", c.asoc - 1);
                }
            }
            while nr_channels > 0 {
                if !info.iter().any(|c| u32::from(c.cn) == nr_channels - 1) {
                    bail!("JP2: incomplete channel definitions");
                }
                nr_channels -= 1;
            }
        }
        if let Some(p) = self.pclr.as_mut() {
            let n = p.nr_channels as usize;
            if let Some(cmap) = p.cmap.as_mut() {
                let mut sane = true;
                for c in cmap.iter() {
                    if u32::from(c.cmp) >= numcomps {
                        sane = false;
                    }
                }
                let mut usage = vec![false; n];
                for (i, c) in cmap.iter().enumerate() {
                    let (mtyp, pcol) = (c.mtyp, c.pcol as usize);
                    // Same order of checks as OpenJPEG (pcol is checked before indexing).
                    if (mtyp != 0 && mtyp != 1)
                        || pcol >= n
                        || (usage[pcol] && mtyp == 1)
                        || (mtyp == 0 && pcol != 0)
                        || (mtyp == 1 && pcol != i)
                    {
                        sane = false;
                    } else {
                        usage[pcol] = true;
                    }
                }
                for (i, c) in cmap.iter().enumerate() {
                    if !usage[i] && c.mtyp != 0 {
                        sane = false;
                    }
                }
                if sane && numcomps == 1 && usage.iter().any(|u| !u) {
                    for (i, c) in cmap.iter_mut().enumerate() {
                        c.mtyp = 1;
                        c.pcol = i as u8;
                    }
                }
                if !sane {
                    bail!("JP2: invalid component mapping");
                }
            }
        }
        Ok(())
    }

    /// `opj_jp2_apply_pclr`.
    fn apply_pclr(&self, image: &mut Image) -> Result<()> {
        let p = self.pclr.as_ref().expect("checked by caller");
        let cmap = p.cmap.as_ref().expect("checked by caller");
        let n = p.nr_channels as usize;
        for c in cmap {
            if image.comps[c.cmp as usize].data.is_empty() {
                bail!("JP2: image component {} has no data", c.cmp);
            }
        }
        let old = std::mem::take(&mut image.comps);
        let top_k = i32::from(p.nr_entries) - 1;
        let mut new = Vec::with_capacity(n);
        for (i, c) in cmap.iter().enumerate() {
            let src = &old[c.cmp as usize];
            let mut comp = super::Component {
                dx: src.dx,
                dy: src.dy,
                w: src.w,
                h: src.h,
                x0: src.x0,
                y0: src.y0,
                prec: u32::from(p.channel_size[i]),
                sgnd: p.channel_sign[i] != 0,
                alpha: src.alpha,
                data: Vec::new(),
            };
            let max = src.w as usize * src.h as usize;
            let s = &src.data[..max.min(src.data.len())];
            comp.data = if c.mtyp == 0 {
                s.to_vec()
            } else {
                let pcol = c.pcol as usize;
                s.iter()
                    .map(|&v| {
                        let k = v.clamp(0, top_k) as usize;
                        p.entries[k * n + pcol] as i32
                    })
                    .collect()
            };
            new.push(comp);
        }
        image.comps = new;
        Ok(())
    }

    /// `opj_jp2_apply_cdef`.
    fn apply_cdef(&mut self, image: &mut Image) {
        let Some(mut info) = self.cdef.take() else {
            return;
        };
        let numcomps = image.comps.len();
        for i in 0..info.len() {
            let asoc = info[i].asoc;
            let cn = info[i].cn as usize;
            if cn >= numcomps {
                continue;
            }
            if asoc == 0 || asoc == 65535 {
                image.comps[cn].alpha = info[i].typ;
                continue;
            }
            let acn = (asoc - 1) as usize;
            if acn >= numcomps {
                continue;
            }
            if cn != acn && info[i].typ == 0 {
                image.comps.swap(cn, acn);
                for later in info.iter_mut().skip(i + 1) {
                    if later.cn as usize == cn {
                        later.cn = acn as u16;
                    } else if later.cn as usize == acn {
                        later.cn = cn as u16;
                    }
                }
            }
            image.comps[cn].alpha = info[i].typ;
        }
    }
}

fn is_img_box(typ: u32) -> bool {
    matches!(typ, JP2_IHDR | JP2_COLR | JP2_BPCC | JP2_PCLR | JP2_CMAP | JP2_CDEF)
}

/// Decodes a JP2 file: header boxes, codestream, colour post-processing and the box reading
/// OpenJPEG's `opj_end_decompress` does after the codestream.
pub(super) fn decode_jp2(data: &[u8], max_pixels: u64) -> Result<Image> {
    let mut stream = Stream::new(data);
    let mut jp2 = Jp2::default();
    jp2.read_header_procedure(&mut stream)?;
    if !jp2.has_jp2h {
        bail!("JP2: JP2H box missing, required");
    }
    if !jp2.has_ihdr {
        bail!("JP2: IHDR box missing, required");
    }
    let mut cs = Codestream::new(max_pixels);
    cs.ihdr_w = jp2.w;
    cs.ihdr_h = jp2.h;
    cs.read_header(&mut stream)?;
    let color_space = match jp2.enumcs {
        16 => ColorSpace::Srgb,
        17 => ColorSpace::Gray,
        18 => ColorSpace::Sycc,
        24 => ColorSpace::Eycc,
        12 => ColorSpace::Cmyk,
        _ => ColorSpace::Unknown,
    };
    let icc = jp2.icc.take();
    let mut image = cs.decode(&mut stream)?;
    image.color_space = color_space;
    image.icc = icc;
    // opj_jp2_apply_color_postprocessing
    jp2.check_color(&image)?;
    if let Some(p) = &jp2.pclr {
        if p.cmap.is_none() {
            jp2.pclr = None;
        } else {
            jp2.apply_pclr(&mut image)?;
        }
    }
    if jp2.cdef.is_some() {
        jp2.apply_cdef(&mut image);
    }
    // opj_jp2_end_decompress
    jp2.read_header_procedure(&mut stream)?;
    Ok(image)
}
