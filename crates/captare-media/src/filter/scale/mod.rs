//! Scaling and pixel format conversion, as libswscale does it.
//!
//! Follows FFmpeg's libswscale: utils.c (`sws_init_single_context`: scaler choice, chroma
//! subsampling and position decisions, the x86 filter alignment), swscale.c (`ff_swscale`:
//! the horizontal pass into 15-bit lines, then the vertical pass per output row,
//! `hScale8To15_c`, `hScale16To15_c`), input.c (BGRA -> Y/UV/A, NV12 chroma), vscale.c and
//! output.c (see `output.rs`), swscale_unscaled.c (plain copies and the planar <-> NV12
//! repacks) and graph.c (which colour matrices and chroma positions the legacy scaler is
//! given), plus libavfilter/vf_scale.c and scale_eval.c for the `W:-2` size rules.
//!
//! The defaults are the ones ffmpeg uses when nothing is set: bicubic, BT.601 coefficients,
//! limited (TV) range YUV, centred chroma. The reference is the x86-64 ffmpeg build with its
//! default CPU flags, whose vertical scalers for planar YUV and packed BGRA from subsampled
//! chroma round differently from the C code; `output.rs` reproduces them.
//!
//! Rust port of FFmpeg (LGPL-2.1-or-later), see NOTICE.

mod fast;
mod init;
mod output;
#[cfg(test)]
mod tests;

use std::ops::Range;

use anyhow::{Result, bail, ensure};

use crate::types::{PixelFormat, VideoFrame};
use init::{FilterBank, Yuv2Rgb};
use output::PackedRow;

/// The scaling kernel (swscale's `flags`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Filter {
    /// `bicubic` (B = 0, C = 0.6): swscale's default.
    Bicubic,
    /// `lanczos` (3 lobes).
    Lanczos,
    /// `bilinear`.
    Bilinear,
    /// `neighbor`.
    Point,
}

/// Where chroma samples sit relative to luma (AVChromaLocation), for 4:2:0 pictures.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ChromaLoc {
    /// Not signalled: treated as centred, as swscale does.
    #[default]
    Unspecified,
    /// MPEG-2 / H.264 default: co-sited horizontally, centred vertically.
    Left,
    /// MPEG-1 / JPEG: centred both ways.
    Center,
    /// Co-sited both ways.
    TopLeft,
    Top,
    BottomLeft,
    Bottom,
}

impl ChromaLoc {
    /// `av_chroma_location_enum_to_pos()`: x and y in 1/256 of a chroma sample.
    fn pos(self) -> (i32, i32) {
        match self {
            ChromaLoc::Unspecified | ChromaLoc::Center => (128, 128),
            ChromaLoc::Left => (0, 128),
            ChromaLoc::TopLeft => (0, 0),
            ChromaLoc::Top => (128, 0),
            ChromaLoc::BottomLeft => (0, 256),
            ChromaLoc::Bottom => (128, 256),
        }
    }

    /// From an `AVChromaLocation` value (1 left ... 6 bottom; anything else unspecified).
    pub fn from_av(v: u8) -> ChromaLoc {
        match v {
            1 => ChromaLoc::Left,
            2 => ChromaLoc::Center,
            3 => ChromaLoc::TopLeft,
            4 => ChromaLoc::Top,
            5 => ChromaLoc::BottomLeft,
            6 => ChromaLoc::Bottom,
            _ => ChromaLoc::Unspecified,
        }
    }
}

/// YUV <-> RGB coefficients.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ColorMatrix {
    /// BT.601 (also what swscale uses for unspecified matrices).
    #[default]
    Bt601,
    Bt709,
    Fcc,
    Smpte240m,
    Bt2020,
}

impl ColorMatrix {
    /// The coefficients swscale picks for an `AVColorSpace` value (`sws_getCoefficients`):
    /// BT.601 for unspecified and every matrix it has no own table for.
    pub fn from_av(v: u8) -> ColorMatrix {
        match v {
            0 | 1 => ColorMatrix::Bt709,
            4 => ColorMatrix::Fcc,
            7 => ColorMatrix::Smpte240m,
            9 | 10 => ColorMatrix::Bt2020,
            _ => ColorMatrix::Bt601,
        }
    }

    fn coeffs(self) -> &'static [i64; 4] {
        match self {
            ColorMatrix::Bt601 => &init::COEFFS_BT601,
            ColorMatrix::Bt709 => &init::COEFFS_BT709,
            ColorMatrix::Fcc => &init::COEFFS_FCC,
            ColorMatrix::Smpte240m => &init::COEFFS_SMPTE240M,
            ColorMatrix::Bt2020 => &init::COEFFS_BT2020,
        }
    }
}

/// Settings beyond the sizes, formats and kernel.
#[derive(Debug, Clone, Copy, Default)]
pub struct ScaleOptions {
    /// Chroma siting of a 4:2:0 source.
    pub src_chroma_loc: ChromaLoc,
    /// Chroma siting written into a 4:2:0 destination.
    pub dst_chroma_loc: ChromaLoc,
    /// Matrix of the YUV side (source or destination). RGB -> RGB scaling always goes
    /// through BT.601, as swscale does for `gbr` on both sides.
    pub matrix: ColorMatrix,
    /// The YUV source is full (PC/JPEG) range. Only for YUV -> BGRA; YUV output is limited.
    pub src_full_range: bool,
    /// Worker threads; 0 picks from the machine for large pictures.
    pub threads: usize,
    /// BGRA output as swscale computes RGB24 (alpha 255): the x86 build has no MMXEXT
    /// packed writer for RGB24, so half-chroma rows always go through the C table writers
    /// (`yuv2rgb24_{X,2,1}_c`); the unscaled 4:2:0 converter (`ff_yuv_420_rgb24_ssse3`)
    /// rounds as its RGB32 sibling does.
    pub rgb24: bool,
    /// YUV to YUV where both sides are full range (the range isn't converted). Only matters
    /// for the luma of sources deeper than 8 bits copied at their own size.
    pub full_to_full: bool,
}

fn ceil_rshift(v: u32, s: u32) -> u32 {
    (v + (1 << s) - 1) >> s
}

/// How BGRA output gets its chroma.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Packed {
    /// Full-width chroma (`SWS_FULL_CHR_H_INT`), C writers.
    Full,
    /// Half-width chroma through the x86 MMXEXT writers (C for the last two rows).
    HalfMmx,
    /// Half-width chroma through the C table writers.
    HalfC,
}

#[derive(Debug, Clone)]
enum Mode {
    Copy,
    /// Planes of the same layout brought to 8 bits with an ordered dither
    /// (`planarCopyWrapper`); whether the luma is full range.
    Dither(bool),
    Yuv420pToNv12,
    Nv12ToYuv420p,
    /// swscale's special unscaled YUV 4:2:0 and 4:2:2 -> RGB converter
    /// (`ff_yuv2rgb_get_func_ptr`), and how far the chroma rows are halved.
    YuvToBgra(Box<Yuv2Rgb>, u32),
    General(Box<Plan>),
}

#[derive(Debug, Clone)]
struct Plan {
    chr_src_hsub: u32,
    chr_src_w: usize,
    chr_src_h: usize,
    chr_dst_vsub: u32,
    chr_dst_w: usize,
    chr_dst_h: usize,
    hlum: FilterBank,
    hchr: FilterBank,
    vlum: FilterBank,
    vchr: FilterBank,
    rgb2yuv: [i32; 9],
    yuv2rgb: Option<Yuv2Rgb>,
    need_alpha: bool,
    packed: Packed,
    /// Planar YUV output uses the x86 `yuv2yuvX` vertical scaler.
    mmx_vfilter: bool,
    /// Filters that copy their input (same size and position): cheaper loops.
    hlum_id: bool,
    hchr_id: bool,
    /// BGRA in, YUV out, luma unscaled: luma goes straight from pixels to bytes.
    fused_luma: bool,
    /// Gray in (always full range to swscale), limited range YUV out.
    gray_to_limited: bool,
}

/// A configured conversion from one picture size and format to another.
#[derive(Debug, Clone)]
pub struct Scaler {
    src_w: u32,
    src_h: u32,
    src_fmt: PixelFormat,
    dst_w: u32,
    dst_h: u32,
    dst_fmt: PixelFormat,
    threads: usize,
    mode: Mode,
}

impl Scaler {
    /// With ffmpeg's defaults: BT.601, limited range YUV, centred chroma.
    pub fn new(
        src_w: u32,
        src_h: u32,
        src_fmt: PixelFormat,
        dst_w: u32,
        dst_h: u32,
        dst_fmt: PixelFormat,
        filter: Filter,
    ) -> Result<Scaler> {
        Scaler::with_options(src_w, src_h, src_fmt, dst_w, dst_h, dst_fmt, filter, ScaleOptions::default())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn with_options(
        src_w: u32,
        src_h: u32,
        src_fmt: PixelFormat,
        dst_w: u32,
        dst_h: u32,
        dst_fmt: PixelFormat,
        filter: Filter,
        opts: ScaleOptions,
    ) -> Result<Scaler> {
        ensure!(src_w > 0 && src_h > 0 && dst_w > 0 && dst_h > 0, "{src_w}x{src_h} -> {dst_w}x{dst_h} is invalid scaling dimension");
        ensure!(src_w < 1 << 16 && src_h < 1 << 16 && dst_w < 1 << 16 && dst_h < 1 << 16, "picture too large");
        ensure!(matches!(dst_fmt, PixelFormat::Bgra | PixelFormat::Yuv420p | PixelFormat::Nv12 | PixelFormat::Yuv444p), "{dst_fmt:?} is not a format to convert to");
        ensure!((8..=14).contains(&src_fmt.depth()) && (src_fmt.depth() == 8 || dst_fmt != PixelFormat::Nv12), "{src_fmt:?} to {dst_fmt:?} is not supported");
        let gray = matches!(src_fmt, PixelFormat::Gray { .. });
        let src_yuv = src_fmt != PixelFormat::Bgra && !gray;
        let dst_yuv = dst_fmt != PixelFormat::Bgra;
        if opts.src_full_range && src_yuv && dst_yuv {
            bail!("full range YUV to YUV is not supported");
        }
        let threads = if opts.threads > 0 {
            opts.threads
        } else {
            std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1).min(16)
        };
        let unscaled = src_w == dst_w && src_h == dst_h;
        let mode = if unscaled && src_fmt == dst_fmt && !(src_yuv && opts.src_full_range) {
            Mode::Copy
        } else if unscaled && src_yuv && src_fmt.depth() > 8 && dst_fmt == PixelFormat::yuv(src_fmt.chroma().0 as u8, src_fmt.chroma().1 as u8, 8) {
            Mode::Dither(opts.full_to_full)
        } else if unscaled && src_fmt == PixelFormat::Yuv420p && dst_fmt == PixelFormat::Nv12 {
            Mode::Yuv420pToNv12
        } else if unscaled && src_fmt == PixelFormat::Nv12 && dst_fmt == PixelFormat::Yuv420p {
            Mode::Nv12ToYuv420p
        } else if unscaled && (src_fmt == PixelFormat::Yuv420p || src_fmt == PixelFormat::yuv(1, 0, 8)) && dst_fmt == PixelFormat::Bgra && dst_h & 1 == 0 {
            let table = opts.matrix.coeffs();
            Mode::YuvToBgra(Box::new(Yuv2Rgb::new(table, opts.src_full_range)), src_fmt.chroma().1)
        } else {
            Mode::General(Box::new(Plan::new(src_w, src_h, src_fmt, dst_w, dst_h, dst_fmt, filter, &opts)?))
        };
        Ok(Scaler { src_w, src_h, src_fmt, dst_w, dst_h, dst_fmt, threads, mode })
    }

    pub fn src_size(&self) -> (u32, u32) {
        (self.src_w, self.src_h)
    }

    pub fn src_format(&self) -> PixelFormat {
        self.src_fmt
    }

    pub fn dst_size(&self) -> (u32, u32) {
        (self.dst_w, self.dst_h)
    }

    pub fn dst_format(&self) -> PixelFormat {
        self.dst_fmt
    }

    /// Converts one picture; the result keeps the source's `pts`.
    pub fn run(&self, src: &VideoFrame) -> Result<VideoFrame> {
        ensure!(
            src.format == self.src_fmt && src.width == self.src_w && src.height == self.src_h,
            "scaler set up for {:?} {}x{}, got {:?} {}x{}",
            self.src_fmt,
            self.src_w,
            self.src_h,
            src.format,
            src.width,
            src.height
        );
        let s = SrcView::new(src)?;
        let mut out = alloc_frame(self.dst_fmt, self.dst_w, self.dst_h, src.pts);
        match &self.mode {
            Mode::Copy => {
                for p in 0..out.planes.len() {
                    let (w, h) = self.dst_fmt.plane_bytes(self.dst_w, self.dst_h, p);
                    for y in 0..h {
                        out.planes[p][y * out.strides[p]..y * out.strides[p] + w].copy_from_slice(s.row(p, y, w));
                    }
                }
            }
            Mode::Dither(full) => {
                let shift = self.src_fmt.depth() as u32 - 8;
                for p in 0..out.planes.len() {
                    let (w, h) = self.dst_fmt.plane_bytes(self.dst_w, self.dst_h, p);
                    let stride = out.strides[p];
                    par_rows(self.workers(w * h), h, &mut out.planes[p], stride, |rows, o| {
                        for (k, y) in rows.enumerate() {
                            output::dither_copy(s.row(p, y, w * 2), shift, y, *full && p == 0, &mut o[k * stride..k * stride + w]);
                        }
                    });
                }
            }
            Mode::Yuv420pToNv12 => {
                let (w, h) = PixelFormat::Yuv420p.plane_bytes(self.src_w, self.src_h, 0);
                for y in 0..h {
                    out.planes[0][y * out.strides[0]..y * out.strides[0] + w].copy_from_slice(s.row(0, y, w));
                }
                let (cw, ch) = PixelFormat::Yuv420p.plane_bytes(self.src_w, self.src_h, 1);
                for y in 0..ch {
                    let (u, v) = (s.row(1, y, cw), s.row(2, y, cw));
                    let d = &mut out.planes[1][y * out.strides[1]..y * out.strides[1] + 2 * cw];
                    for i in 0..cw {
                        d[2 * i] = u[i];
                        d[2 * i + 1] = v[i];
                    }
                }
            }
            Mode::Nv12ToYuv420p => {
                let (w, h) = PixelFormat::Nv12.plane_bytes(self.src_w, self.src_h, 0);
                for y in 0..h {
                    out.planes[0][y * out.strides[0]..y * out.strides[0] + w].copy_from_slice(s.row(0, y, w));
                }
                let (cw2, ch) = PixelFormat::Nv12.plane_bytes(self.src_w, self.src_h, 1);
                let cw = cw2 / 2;
                let (s1, s2) = (out.strides[1], out.strides[2]);
                let (pu, pv) = out.planes.split_at_mut(2);
                for y in 0..ch {
                    let uv = s.row(1, y, cw2);
                    for i in 0..cw {
                        pu[1][y * s1 + i] = uv[2 * i];
                        pv[0][y * s2 + i] = uv[2 * i + 1];
                    }
                }
            }
            &Mode::YuvToBgra(ref c, down) => {
                let (w, h) = (self.dst_w as usize, self.dst_h as usize);
                let cw = w.div_ceil(2);
                let stride = out.strides[0];
                let n = self.workers(w * h);
                par_rows(n, h, &mut out.planes[0], stride, |rows, o| {
                    for (k, y) in rows.enumerate() {
                        let d = &mut o[k * stride..k * stride + w * 4];
                        let (py, pu, pv) = (s.row(0, y, w), s.row(1, y >> down, cw), s.row(2, y >> down, cw));
                        if w >= 16 {
                            output::yuv420_bgra_ssse3(c, py, pu, pv, d);
                        } else {
                            output::yuv420_bgra_c(c, py, pu, pv, d);
                        }
                    }
                });
            }
            Mode::General(plan) if fast::applies(plan, self.dst_fmt) => {
                let n = self.workers(self.dst_w as usize * self.dst_h as usize);
                fast::run(plan, &s, &mut out, n);
            }
            Mode::General(plan) => self.run_general(plan, &s, &mut out),
        }
        Ok(out)
    }

    fn workers(&self, pixels: usize) -> usize {
        if pixels < 1 << 18 { 1 } else { self.threads.min(pixels >> 17).max(1) }
    }

    fn run_general(&self, p: &Plan, s: &SrcView, out: &mut VideoFrame) {
        let (sw, sh) = (self.src_w as usize, self.src_h as usize);
        let (dw, dh) = (self.dst_w as usize, self.dst_h as usize);
        let src_rgb = self.src_fmt == PixelFormat::Bgra;
        // The depth of sources above 8 bits.
        let deep = if self.src_fmt.depth() > 8 { self.src_fmt.depth() as u32 } else { 0 };

        // Horizontal pass: every source row into 15-bit lines of the destination width.
        let mut lum = if p.fused_luma { Vec::new() } else { vec![0i16; sh * dw] };
        let mut alpha = if p.need_alpha { vec![0i16; sh * dw] } else { Vec::new() };
        let mut chr_u = vec![0i16; p.chr_src_h * p.chr_dst_w];
        let mut chr_v = vec![0i16; p.chr_src_h * p.chr_dst_w];
        let n = self.workers(sh * sw.max(dw));
        let lum_rows = if p.fused_luma { 0 } else { sh };
        par_rows(n, lum_rows, &mut lum, dw, |rows, out| {
            let mut tmp = LineTmp::new(sw);
            for (k, y) in rows.enumerate() {
                let d = &mut out[k * dw..(k + 1) * dw];
                if src_rgb {
                    bgra_to_y(s.row(0, y, sw * 4), &p.rgb2yuv, tmp.i16_line(sw));
                    if p.hlum_id {
                        hscale16_identity(&tmp.i16s[..sw], d);
                    } else {
                        hscale16(tmp.i16_padded(sw, &p.hlum), &p.hlum, d);
                    }
                } else if deep > 0 {
                    wide_line(s.row(0, y, sw * 2), deep, tmp.i16_line(sw));
                    fast::hscale(tmp.i16_padded(sw, &p.hlum), &p.hlum, d, deep - 1);
                } else {
                    hscale8(tmp.u8_padded(s.row(0, y, sw), &p.hlum), &p.hlum, d);
                }
                if p.gray_to_limited {
                    luma_to_limited(d);
                }
            }
        });
        if p.need_alpha {
            par_rows(n, sh, &mut alpha, dw, |rows, out| {
                let mut tmp = LineTmp::new(sw);
                for (k, y) in rows.enumerate() {
                    bgra_to_a(s.row(0, y, sw * 4), tmp.i16_line(sw));
                    hscale16(tmp.i16_padded(sw, &p.hlum), &p.hlum, &mut out[k * dw..(k + 1) * dw]);
                }
            });
        }
        let cdw = p.chr_dst_w;
        let csw = p.chr_src_w;
        {
            let n = self.workers(p.chr_src_h * csw.max(cdw) * 2);
            par_rows2(n, p.chr_src_h, &mut chr_u, &mut chr_v, cdw, |rows, ou, ov| {
                let mut tmp = LineTmp::new(csw);
                let mut tmp2 = LineTmp::new(csw);
                for (k, y) in rows.enumerate() {
                    let (du, dv) = (&mut ou[k * cdw..(k + 1) * cdw], &mut ov[k * cdw..(k + 1) * cdw]);
                    match self.src_fmt {
                        PixelFormat::Bgra => {
                            let row = s.row(0, y, sw * 4);
                            if p.hchr_id && p.chr_src_hsub == 1 {
                                // Pair chroma straight into the 15-bit lines.
                                bgra_to_uv_half(row, &p.rgb2yuv, du, dv);
                                for x in du.iter_mut().chain(dv.iter_mut()) {
                                    *x = ((*x as u16 as i32) << 1).min(32767) as i16;
                                }
                                continue;
                            }
                            let (lu, lv) = (tmp.i16_line(csw), tmp2.i16_line(csw));
                            if p.chr_src_hsub == 1 {
                                bgra_to_uv_half(row, &p.rgb2yuv, lu, lv);
                            } else {
                                bgra_to_uv(row, &p.rgb2yuv, lu, lv);
                            }
                            if p.hchr_id {
                                hscale16_identity(&tmp.i16s[..csw], du);
                                hscale16_identity(&tmp2.i16s[..csw], dv);
                            } else {
                                hscale16(tmp.i16_padded(csw, &p.hchr), &p.hchr, du);
                                hscale16(tmp2.i16_padded(csw, &p.hchr), &p.hchr, dv);
                            }
                        }
                        PixelFormat::Nv12 => {
                            let uv = s.row(1, y, csw * 2);
                            let lu = tmp.u8_line(csw);
                            for i in 0..csw {
                                lu[i] = uv[2 * i];
                            }
                            let lv = tmp2.u8_line(csw);
                            for i in 0..csw {
                                lv[i] = uv[2 * i + 1];
                            }
                            hscale8(tmp.u8_self_padded(csw, &p.hchr), &p.hchr, du);
                            hscale8(tmp2.u8_self_padded(csw, &p.hchr), &p.hchr, dv);
                        }
                        // No chroma: the middle.
                        PixelFormat::Gray { .. } => {
                            du.fill(1 << 14);
                            dv.fill(1 << 14);
                        }
                        _ if deep > 0 => {
                            for (plane, t, d) in [(1, &mut tmp, du), (2, &mut tmp2, dv)] {
                                wide_line(s.row(plane, y, csw * 2), deep, t.i16_line(csw));
                                fast::hscale(t.i16_padded(csw, &p.hchr), &p.hchr, d, deep - 1);
                            }
                        }
                        PixelFormat::Yuv420p | PixelFormat::Yuv444p | PixelFormat::Yuv { .. } => {
                            hscale8(tmp.u8_padded(s.row(1, y, csw), &p.hchr), &p.hchr, du);
                            hscale8(tmp2.u8_padded(s.row(2, y, csw), &p.hchr), &p.hchr, dv);
                        }
                    }
                }
            });
        }

        // Vertical pass.
        let n = self.workers(dh * dw);
        match self.dst_fmt {
            PixelFormat::Bgra => {
                let c = p.yuv2rgb.as_ref().expect("yuv2rgb tables");
                let stride = out.strides[0];
                par_rows(n, dh, &mut out.planes[0], stride, |rows, o| {
                    for (k, y) in rows.enumerate() {
                        let cy = y >> p.chr_dst_vsub;
                        let lum_l = lines(&lum, dw, &p.vlum, sh, y);
                        let u_l = lines(&chr_u, cdw, &p.vchr, p.chr_src_h, cy);
                        let v_l = lines(&chr_v, cdw, &p.vchr, p.chr_src_h, cy);
                        let a_l = if p.need_alpha { Some(lines(&alpha, dw, &p.vlum, sh, y)) } else { None };
                        let row = PackedRow {
                            lum_filter: p.vlum.taps(y),
                            lum: &lum_l,
                            chr_filter: p.vchr.taps(cy),
                            u: &u_l,
                            v: &v_l,
                            alpha: a_l.as_deref(),
                        };
                        let d = &mut o[k * stride..k * stride + dw * 4];
                        match p.packed {
                            Packed::Full => output::bgra_full(c, &row, d),
                            Packed::HalfMmx if y + 2 < dh => output::bgra_half_mmx(c, &row, d),
                            Packed::HalfMmx | Packed::HalfC => output::bgra_half_c(c, &row, d),
                        }
                    }
                });
            }
            _ => {
                let mmx = p.mmx_vfilter;
                // Sources above 8 bits are dithered, V with the pattern moved by three.
                let dith = |y: usize, moved: usize| if deep > 0 { output::dither_row(y, moved) } else { output::PLAIN };
                let stride = out.strides[0];
                par_rows(n, dh, &mut out.planes[0], stride, |rows, o| {
                    for (k, y) in rows.enumerate() {
                        let d = &mut o[k * stride..k * stride + dw];
                        if p.fused_luma {
                            bgra_to_y8(s.row(0, y, sw * 4), &p.rgb2yuv, d);
                            continue;
                        }
                        let f = p.vlum.taps(y);
                        let l = lines(&lum, dw, &p.vlum, sh, y);
                        let di = dith(y, 0);
                        if f.len() == 1 {
                            output::plane1(l[0], d, &di);
                        } else if mmx && y + 2 < dh {
                            output::plane_x_mmx(f, &l, d, &di);
                        } else {
                            output::plane_x_c(f, &l, d, &di);
                        }
                    }
                });
                let cn = self.workers(p.chr_dst_h * cdw * 2);
                if self.dst_fmt == PixelFormat::Nv12 {
                    let stride = out.strides[1];
                    par_rows(cn, p.chr_dst_h, &mut out.planes[1], stride, |rows, o| {
                        for (k, cy) in rows.enumerate() {
                            let u_l = lines(&chr_u, cdw, &p.vchr, p.chr_src_h, cy);
                            let v_l = lines(&chr_v, cdw, &p.vchr, p.chr_src_h, cy);
                            output::nv12_cx(p.vchr.taps(cy), &u_l, &v_l, &mut o[k * stride..k * stride + 2 * cdw]);
                        }
                    });
                } else {
                    let (s1, s2) = (out.strides[1], out.strides[2]);
                    let (a, b) = out.planes.split_at_mut(2);
                    let (pu, pv) = (&mut a[1], &mut b[0]);
                    let vsub = p.chr_dst_vsub;
                    for (plane, buf, st, moved) in [(pu, &chr_u, s1, 0), (pv, &chr_v, s2, 3)] {
                        par_rows(cn, p.chr_dst_h, plane, st, |rows, o| {
                            for (k, cy) in rows.enumerate() {
                                let d = &mut o[k * st..k * st + cdw];
                                let f = p.vchr.taps(cy);
                                let l = lines(buf, cdw, &p.vchr, p.chr_src_h, cy);
                                let di = dith(cy, moved);
                                if f.len() == 1 {
                                    output::plane1(l[0], d, &di);
                                } else if mmx && (cy << vsub) + 2 < dh {
                                    output::plane_x_mmx(f, &l, d, &di);
                                } else {
                                    output::plane_x_c(f, &l, d, &di);
                                }
                            }
                        });
                    }
                }
            }
        }
    }
}

impl Plan {
    #[allow(clippy::too_many_arguments)]
    fn new(
        src_w: u32,
        src_h: u32,
        src_fmt: PixelFormat,
        dst_w: u32,
        dst_h: u32,
        dst_fmt: PixelFormat,
        filter: Filter,
        opts: &ScaleOptions,
    ) -> Result<Plan> {
        let src_rgb = src_fmt == PixelFormat::Bgra;
        let dst_rgb = dst_fmt == PixelFormat::Bgra;
        let gray = matches!(src_fmt, PixelFormat::Gray { .. });
        let (mut chr_src_hsub, chr_src_vsub) = src_fmt.chroma();
        let (mut chr_dst_hsub, chr_dst_vsub) = dst_fmt.chroma();

        // RGB output: full chroma interpolation for odd widths and for sources without
        // subsampled chroma, else chroma for pairs of pixels.
        let mut full_chr_h_int = false;
        if dst_rgb && (dst_w & 1 == 1 || (chr_src_hsub == 0 && chr_src_vsub == 0)) {
            full_chr_h_int = true;
        }
        if dst_rgb && !full_chr_h_int {
            chr_dst_hsub = 1;
        }
        // RGB input: chroma from pairs of pixels when the output does not need more.
        if src_rgb && src_w & 1 == 0 && (dst_w >> chr_dst_hsub) <= (src_w >> 1) {
            chr_src_hsub = 1;
        }
        let chr_src_w = ceil_rshift(src_w, chr_src_hsub);
        let chr_src_h = ceil_rshift(src_h, chr_src_vsub);
        let chr_dst_w = ceil_rshift(dst_w, chr_dst_hsub);
        let chr_dst_h = ceil_rshift(dst_h, chr_dst_vsub);

        let inc = |s: u32, d: u32| -> i64 { (((s as i64) << 16) + (d as i64 >> 1)) / d as i64 };
        let (lum_x_inc, lum_y_inc) = (inc(src_w, dst_w), inc(src_h, dst_h));
        let (chr_x_inc, chr_y_inc) = (inc(chr_src_w, chr_dst_w), inc(chr_src_h, chr_dst_h));
        for v in [lum_x_inc, lum_y_inc, chr_x_inc, chr_y_inc] {
            ensure!((10..=i32::MAX as i64).contains(&v), "scaling ratio out of range");
        }

        // Chroma positions as graph.c hands them over: from the chroma location for
        // subsampled formats, -513 (none) otherwise.
        let chr_pos = |fmt: PixelFormat, loc: ChromaLoc| -> (i32, i32) {
            let (sx, sy) = fmt.chroma();
            let (x, y) = loc.pos();
            (if sx > 0 { x * ((1 << sx) - 1) } else { -513 }, if sy > 0 { y * ((1 << sy) - 1) } else { -513 })
        };
        let (src_h_pos, src_v_pos) = chr_pos(src_fmt, opts.src_chroma_loc);
        let (dst_h_pos, dst_v_pos) = chr_pos(dst_fmt, opts.dst_chroma_loc);

        let luma_pos = init::local_pos(0, 0);
        let hlum = init::init_filter(lum_x_inc, src_w as i32, dst_w as i32, 4, 1 << 14, filter, luma_pos, luma_pos)?;
        let hchr = init::init_filter(
            chr_x_inc,
            chr_src_w as i32,
            chr_dst_w as i32,
            4,
            1 << 14,
            filter,
            init::local_pos(chr_src_hsub, src_h_pos),
            init::local_pos(chr_dst_hsub, dst_h_pos),
        )?;
        let vlum = init::init_filter(lum_y_inc, src_h as i32, dst_h as i32, 2, 1 << 12, filter, luma_pos, luma_pos)?;
        let vchr = init::init_filter(
            chr_y_inc,
            chr_src_h as i32,
            chr_dst_h as i32,
            2,
            1 << 12,
            filter,
            init::local_pos(chr_src_vsub, src_v_pos),
            init::local_pos(chr_dst_vsub, dst_v_pos),
        )?;

        let yuv_coeffs = *opts.matrix.coeffs();
        // gbr on both sides selects row 0 of ff_yuv2rgb_coeffs, which is BT.601.
        let rgb2yuv = init::rgb2yuv_table(if dst_rgb { &init::COEFFS_BT601 } else { &yuv_coeffs });
        let yuv2rgb = if dst_rgb {
            let (table, full) = if src_rgb { (&init::COEFFS_BT601, false) } else { (&yuv_coeffs, opts.src_full_range || gray) };
            Some(Yuv2Rgb::new(table, full))
        } else {
            None
        };
        let (hlum_id, hchr_id) = (hlum.is_identity(1 << 14), hchr.is_identity(1 << 14));
        let fused_luma = src_rgb && !dst_rgb && hlum_id && vlum.is_identity(1 << 12);
        let packed = if full_chr_h_int {
            Packed::Full
        } else if dst_w >= 8 && !opts.rgb24 {
            Packed::HalfMmx
        } else {
            Packed::HalfC
        };
        Ok(Plan {
            chr_src_hsub,
            chr_src_w: chr_src_w as usize,
            chr_src_h: chr_src_h as usize,
            chr_dst_vsub,
            chr_dst_w: chr_dst_w as usize,
            chr_dst_h: chr_dst_h as usize,
            hlum,
            hchr,
            vlum,
            vchr,
            rgb2yuv,
            yuv2rgb,
            need_alpha: src_rgb && dst_rgb,
            packed,
            mmx_vfilter: matches!(dst_fmt, PixelFormat::Yuv420p | PixelFormat::Yuv444p),
            hlum_id,
            hchr_id,
            fused_luma,
            gray_to_limited: gray && !dst_rgb,
        })
    }
}

/// The source lines output row `row` of a vertical filter reads.
fn lines<'a>(buf: &'a [i16], width: usize, f: &FilterBank, src_rows: usize, row: usize) -> Vec<&'a [i16]> {
    let first = f.pos[row] as i64;
    (0..f.size)
        .map(|j| {
            let y = (first + j as i64).clamp(0, src_rows as i64 - 1) as usize;
            &buf[y * width..(y + 1) * width]
        })
        .collect()
}

/// Read access to a source picture's rows.
struct SrcView<'a> {
    planes: Vec<&'a [u8]>,
    strides: Vec<usize>,
}

impl<'a> SrcView<'a> {
    fn new(f: &'a VideoFrame) -> Result<SrcView<'a>> {
        let n = f.format.planes();
        ensure!(f.planes.len() >= n && f.strides.len() >= n, "{:?} frame needs {n} planes", f.format);
        for p in 0..n {
            let (w, h) = f.format.plane_bytes(f.width, f.height, p);
            ensure!(f.strides[p] >= w, "plane {p} stride {} below {w}", f.strides[p]);
            ensure!(f.planes[p].len() >= (h - 1) * f.strides[p] + w, "plane {p} too short");
        }
        Ok(SrcView { planes: f.planes[..n].iter().map(|p| p.as_slice()).collect(), strides: f.strides[..n].to_vec() })
    }

    #[inline]
    fn row(&self, p: usize, y: usize, w: usize) -> &'a [u8] {
        let o = y * self.strides[p];
        &self.planes[p][o..o + w]
    }
}

/// A tightly packed picture.
fn alloc_frame(f: PixelFormat, w: u32, h: u32, pts: i64) -> VideoFrame {
    let n = f.planes();
    let mut planes = Vec::with_capacity(n);
    let mut strides = Vec::with_capacity(n);
    for p in 0..n {
        let (bw, bh) = f.plane_bytes(w, h, p);
        planes.push(vec![0u8; bw * bh]);
        strides.push(bw);
    }
    VideoFrame { format: f, width: w, height: h, planes, strides, pts }
}

/// Scratch input lines, padded so that a filter may read past the end (with zero taps).
struct LineTmp {
    u8s: Vec<u8>,
    i16s: Vec<i16>,
}

impl LineTmp {
    fn new(w: usize) -> LineTmp {
        LineTmp { u8s: vec![0; w + 64], i16s: vec![0; w + 64] }
    }

    fn grow_u8(&mut self, n: usize) {
        if self.u8s.len() < n {
            self.u8s.resize(n, 0);
        }
    }

    fn grow_i16(&mut self, n: usize) {
        if self.i16s.len() < n {
            self.i16s.resize(n, 0);
        }
    }

    fn i16_line(&mut self, w: usize) -> &mut [i16] {
        self.grow_i16(w);
        &mut self.i16s[..w]
    }

    fn u8_line(&mut self, w: usize) -> &mut [u8] {
        self.grow_u8(w);
        &mut self.u8s[..w]
    }

    /// The `w` samples written through `i16_line`, plus zero padding the filter may touch.
    fn i16_padded(&mut self, w: usize, f: &FilterBank) -> &[i16] {
        let need = filter_reach(f).max(w);
        self.grow_i16(need);
        self.i16s[w..need].fill(0);
        &self.i16s[..need]
    }

    fn u8_self_padded(&mut self, w: usize, f: &FilterBank) -> &[u8] {
        let need = filter_reach(f).max(w);
        self.grow_u8(need);
        self.u8s[w..need].fill(0);
        &self.u8s[..need]
    }

    /// `src` itself when the filter stays inside it, else a padded copy.
    fn u8_padded<'b>(&'b mut self, src: &'b [u8], f: &FilterBank) -> &'b [u8] {
        let need = filter_reach(f);
        if need <= src.len() {
            return src;
        }
        self.grow_u8(need);
        self.u8s[..src.len()].copy_from_slice(src);
        self.u8s[src.len()..need].fill(0);
        &self.u8s[..need]
    }
}

/// How far into the input line a filter reads.
fn filter_reach(f: &FilterBank) -> usize {
    f.pos.last().map(|&p| p as usize + f.size).unwrap_or(0).max(f.pos.iter().map(|&p| p as usize + f.size).max().unwrap_or(0))
}

/// A row of samples above 8 bits (below 32768: signed and unsigned agree).
fn wide_line(src: &[u8], depth: u32, dst: &mut [i16]) {
    let most = (1u16 << depth) - 1;
    for (d, s) in dst.iter_mut().zip(src.as_chunks::<2>().0) {
        *d = u16::from_le_bytes(*s).min(most) as i16;
    }
}

/// `lumRangeFromJpeg_c` for 8-bit output: full range luma as 15-bit lines to limited range.
fn luma_to_limited(line: &mut [i16]) {
    // `solve_range_convert`: 0..255 to 16..235.
    const SRC_SHIFT: u32 = 7;
    const TOTAL: u32 = 14 + SRC_SHIFT;
    const COEFF: i32 = ((((219u64 << TOTAL) / 255) + (1 << SRC_SHIFT) - 1) >> SRC_SHIFT) as i32;
    const OFFSET: i32 = ((235i64 << TOTAL) - ((255i64 << SRC_SHIFT) * COEFF as i64) + (1 << 13)) as i32;
    for v in line {
        *v = ((*v as i32 * COEFF + OFFSET) >> 14) as i16;
    }
}

/// `hScale8To15_c` (the SIMD versions give the same values).
fn hscale8(src: &[u8], f: &FilterBank, dst: &mut [i16]) {
    let wide: Vec<i16> = src.iter().map(|&x| x as i16).collect();
    fast::hscale(&wide, f, dst, 7);
}

/// `hScale16To15_c` for RGB sources (shift 13). The C code reads the input as unsigned;
/// every line swscale feeds it here (Y, U, V << 6 and A << 6 | A >> 2) is below 32768, so
/// signed and unsigned reads agree.
fn hscale16(src: &[i16], f: &FilterBank, dst: &mut [i16]) {
    debug_assert!(src.iter().all(|&x| x >= 0));
    fast::hscale(src, f, dst, 13);
}

/// `bgr32ToY_c` for AV_PIX_FMT_RGB32 (BGRA in memory): Y << 6.
fn bgra_to_y(src: &[u8], t: &[i32; 9], dst: &mut [i16]) {
    let (ry, gy, by) = (t[init::RY], t[init::GY], t[init::BY]);
    for (d, px) in dst.iter_mut().zip(src.as_chunks::<4>().0.iter()) {
        let (b, g, r) = (px[0] as i32, px[1] as i32, px[2] as i32);
        *d = ((ry * r + gy * g + by * b + (32 << 14) + (1 << 8)) >> 9) as i16;
    }
}

/// `hScale16To15_c` with a one-tap unit filter.
fn hscale16_identity(src: &[i16], dst: &mut [i16]) {
    for (d, &x) in dst.iter_mut().zip(src) {
        *d = ((x as u16 as i32) << 1).min(32767) as i16;
    }
}

/// `bgr32ToY_c`, unit horizontal filter and `yuv2plane1_8_c` in one step.
fn bgra_to_y8(src: &[u8], t: &[i32; 9], dst: &mut [u8]) {
    let (ry, gy, by) = (t[init::RY], t[init::GY], t[init::BY]);
    for (d, px) in dst.iter_mut().zip(src.as_chunks::<4>().0.iter()) {
        let (b, g, r) = (px[0] as i32, px[1] as i32, px[2] as i32);
        let y14 = (ry * r + gy * g + by * b + (32 << 14) + (1 << 8)) >> 9;
        let y15 = (y14 << 1).min(32767);
        *d = ((y15 + 64) >> 7).clamp(0, 255) as u8;
    }
}

/// `bgr32ToUV_c`.
fn bgra_to_uv(src: &[u8], t: &[i32; 9], du: &mut [i16], dv: &mut [i16]) {
    let (ru, gu, bu, rv, gv, bv) = (t[init::RU], t[init::GU], t[init::BU], t[init::RV], t[init::GV], t[init::BV]);
    for ((u, v), px) in du.iter_mut().zip(dv.iter_mut()).zip(src.as_chunks::<4>().0.iter()) {
        let (b, g, r) = (px[0] as i32, px[1] as i32, px[2] as i32);
        *u = ((ru * r + gu * g + bu * b + (256 << 14) + (1 << 8)) >> 9) as i16;
        *v = ((rv * r + gv * g + bv * b + (256 << 14) + (1 << 8)) >> 9) as i16;
    }
}

/// `bgr32ToUV_half_c`: chroma of pixel pairs.
fn bgra_to_uv_half(src: &[u8], t: &[i32; 9], du: &mut [i16], dv: &mut [i16]) {
    let (ru, gu, bu, rv, gv, bv) = (t[init::RU], t[init::GU], t[init::BU], t[init::RV], t[init::GV], t[init::BV]);
    for ((u, v), px) in du.iter_mut().zip(dv.iter_mut()).zip(src.as_chunks::<8>().0.iter()) {
        let b = px[0] as i32 + px[4] as i32;
        let g = px[1] as i32 + px[5] as i32;
        let r = px[2] as i32 + px[6] as i32;
        *u = ((ru * r + gu * g + bu * b + (256 << 15) + (1 << 9)) >> 10) as i16;
        *v = ((rv * r + gv * g + bv * b + (256 << 15) + (1 << 9)) >> 10) as i16;
    }
}

/// `rgbaToA_c`.
fn bgra_to_a(src: &[u8], dst: &mut [i16]) {
    for (d, px) in dst.iter_mut().zip(src.as_chunks::<4>().0.iter()) {
        let a = px[3] as i16;
        *d = (a << 6) | (a >> 2);
    }
}

/// Runs `f` over `rows` rows of `buf` (`stride` elements each), split over `n` threads.
fn par_rows<T: Send, F>(n: usize, rows: usize, buf: &mut [T], stride: usize, f: F)
where
    F: Fn(Range<usize>, &mut [T]) + Sync,
{
    if n <= 1 || rows < 2 {
        f(0..rows, &mut buf[..rows * stride]);
        return;
    }
    let per = rows.div_ceil(n);
    std::thread::scope(|sc| {
        let f = &f;
        let mut rest = &mut buf[..rows * stride];
        let mut y = 0;
        while y < rows {
            let take = per.min(rows - y);
            let (chunk, tail) = rest.split_at_mut(take * stride);
            rest = tail;
            let r = y..y + take;
            sc.spawn(move || f(r, chunk));
            y += take;
        }
    });
}

/// `par_rows` over two buffers with the same layout.
fn par_rows2<T: Send, F>(n: usize, rows: usize, a: &mut [T], b: &mut [T], stride: usize, f: F)
where
    F: Fn(Range<usize>, &mut [T], &mut [T]) + Sync,
{
    if n <= 1 || rows < 2 {
        f(0..rows, &mut a[..rows * stride], &mut b[..rows * stride]);
        return;
    }
    let per = rows.div_ceil(n);
    std::thread::scope(|sc| {
        let f = &f;
        let (mut ra, mut rb) = (&mut a[..rows * stride], &mut b[..rows * stride]);
        let mut y = 0;
        while y < rows {
            let take = per.min(rows - y);
            let (ca, ta) = ra.split_at_mut(take * stride);
            let (cb, tb) = rb.split_at_mut(take * stride);
            ra = ta;
            rb = tb;
            let r = y..y + take;
            sc.spawn(move || f(r, ca, cb));
            y += take;
        }
    });
}

/// The other side of `scale=W:H` when one of them is negative (vf_scale / scale_eval.c):
/// `-1` keeps the aspect ratio, `-n` also makes it divisible by n (`-2`: even); 0 is the
/// input size. Square pixels assumed.
pub fn scaled_size(src_w: u32, src_h: u32, w: i32, h: i32) -> (u32, u32) {
    let (iw, ih) = (src_w as i64, src_h as i64);
    let mut w = if w == 0 { iw } else { w as i64 };
    let mut h = if h == 0 { ih } else { h as i64 };
    let factor_w = if w < -1 { -w } else { 1 };
    let factor_h = if h < -1 { -h } else { 1 };
    if w < 0 && h < 0 {
        w = iw;
        h = ih;
    }
    if w < 0 {
        w = crate::types::rescale(h, iw, ih * factor_w) * factor_w;
    }
    if h < 0 {
        h = crate::types::rescale(w, ih, iw * factor_h) * factor_h;
    }
    (w.max(1) as u32, h.max(1) as u32)
}

/// `scale=trunc(iw/2)*2:trunc(ih/2)*2`.
pub fn even_size(w: u32, h: u32) -> (u32, u32) {
    ((w / 2 * 2).max(2), (h / 2 * 2).max(2))
}

/// Swaps B and R in place: BGRA output turned into RGBA (swscale's RGBA writers are the
/// same arithmetic with the channels in the other order).
pub fn bgra_to_rgba(pixels: &mut [u8]) {
    for px in pixels.as_chunks_mut::<4>().0.iter_mut() {
        px.swap(0, 2);
    }
}
