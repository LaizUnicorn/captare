//! Still pictures that Captare's viewer can't draw itself (AVIF, HEIC/HEIF, JPEG XL,
//! JPEG 2000), decoded to BGRA by the system's own codecs, in place of FFmpeg (which read them
//! as a one-picture video and turned them upright).
//!
//! - Windows: WIC, so whatever image extensions are installed (HEIF and AV1 Video Extensions
//!   for HEIC and AVIF, the JPEG XL extension, built into newer Windows). Windows has no
//!   JPEG 2000 decoder. The orientation WIC reports (`System.Photo.Orientation`) is applied.
//! - Linux: libheif (HEIC, HEIF, AVIF), libjxl (JPEG XL) and libopenjp2 (JPEG 2000), loaded at
//!   run time, each optional: a missing one only means that kind of picture can't be shown.
//!   libheif and libjxl apply the file's own rotation and mirroring.
//!
//! Every size is checked against the caller's limit before any picture memory is taken.

use std::path::Path;

use anyhow::{Result, bail};

/// A decoded picture: width, height and its pixels as BGRA (straight alpha), upright.
pub type Decoded = (u32, u32, Vec<u8>);

/// Decode the first picture of `path`, refusing pictures of more than `max_pixels` pixels.
pub fn decode(path: &Path, max_pixels: u64) -> Result<Decoded> {
    #[cfg(windows)]
    {
        // JPEG 2000: Windows has no decoder, captare-media has OpenJPEG built in.
        #[cfg(feature = "worker")]
        if let Some(format) = jp2_format(path)
            && let Some(api) = jp2::built_in()
        {
            return jp2::decode(&api, path, max_pixels, format);
        }
        wic::decode(path, max_pixels)
    }
    #[cfg(target_os = "linux")]
    {
        linux::decode(path, max_pixels)
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        let _ = (path, max_pixels);
        bail!("pictures like this can't be decoded on this system")
    }
}

/// OpenJPEG's codec format for a JP2 or J2K file, by its first bytes.
#[cfg(all(windows, feature = "worker"))]
fn jp2_format(path: &Path) -> Option<std::ffi::c_int> {
    use std::io::Read;
    let mut head = [0u8; 12];
    std::fs::File::open(path).ok()?.read_exact(&mut head).ok()?;
    if head.starts_with(b"\0\0\0\x0cjP  \r\n\x87\n") {
        Some(jp2::CODEC_JP2)
    } else if head.starts_with(&[0xff, 0x4f, 0xff, 0x51]) {
        Some(jp2::CODEC_J2K)
    } else {
        None
    }
}

/// The bytes a `w`x`h` BGRA picture takes, once it is known to be within the limit.
fn checked(w: u32, h: u32, max_pixels: u64) -> Result<usize> {
    if w == 0 || h == 0 {
        bail!("the picture has no size");
    }
    let px = w as u64 * h as u64;
    if px > max_pixels {
        bail!("the picture is too large: {w}x{h} (at most {max_pixels} pixels)");
    }
    usize::try_from(px * 4).map_err(|_| anyhow::anyhow!("the picture is too large: {w}x{h}"))
}

/// A zeroed buffer of `len` bytes, or an error instead of an abort when memory is short.
fn buffer(len: usize) -> Result<Vec<u8>> {
    let mut v = Vec::new();
    v.try_reserve_exact(len).map_err(|_| anyhow::anyhow!("not enough memory for the picture"))?;
    v.resize(len, 0);
    Ok(v)
}

#[cfg_attr(not(windows), allow(dead_code))]
fn ext(path: &Path) -> String {
    path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase()
}

#[cfg(windows)]
mod wic {
    use std::path::Path;

    use anyhow::{Context, Result, anyhow, bail};
    use windows::Win32::Foundation::{GENERIC_READ, WINCODEC_ERR_COMPONENTINITIALIZEFAILURE, WINCODEC_ERR_COMPONENTNOTFOUND};
    use windows::Win32::Graphics::Imaging::*;
    use windows::Win32::System::Com::StructuredStorage::{PROPVARIANT, PropVariantClear};
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx};
    use windows::Win32::System::Variant::VT_UI2;
    use windows::core::{HSTRING, Interface, w};

    use super::{Decoded, buffer, checked, ext};

    pub(super) fn factory() -> Result<IWICImagingFactory> {
        // SAFETY: COM start-up for this thread (an apartment already chosen is kept), then
        // WIC's factory, an in-process COM object.
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).context("Windows Imaging Component did not start")
        }
    }

    /// What Windows needs to read this kind of picture.
    fn missing(path: &Path) -> anyhow::Error {
        let (kind, need) = match ext(path).as_str() {
            "avif" => ("AVIF", "the AV1 Video Extension and the HEIF Image Extensions"),
            "heic" | "heif" => ("HEIF", "the HEIF Image Extensions and the HEVC Video Extensions"),
            "jxl" => ("JPEG XL", "the JPEG XL Image Extension"),
            "jp2" => return anyhow!("Windows has no decoder for JPEG 2000 pictures"),
            _ => ("these", "a decoder"),
        };
        anyhow!("Windows can't read {kind} pictures: they need {need} from the Microsoft Store")
    }

    pub fn decode(path: &Path, max_pixels: u64) -> Result<Decoded> {
        let f = factory()?;
        let abs = std::path::absolute(path)?;
        // SAFETY: a WIC call on the factory it made.
        let dec = match unsafe { f.CreateDecoderFromFilename(&HSTRING::from(abs.as_os_str()), None, GENERIC_READ, WICDecodeMetadataCacheOnDemand) } {
            Ok(d) => d,
            // Not there, or registered without its parts (the JPEG XL decoder of a Windows
            // that lacks the extension).
            Err(e) if e.code() == WINCODEC_ERR_COMPONENTNOTFOUND || e.code() == WINCODEC_ERR_COMPONENTINITIALIZEFAILURE => return Err(missing(path)),
            Err(e) => return Err(anyhow!(e).context("Windows can't read this picture")),
        };
        let (w, h, mut px) = decode_with(&f, &dec, max_pixels)?;
        super::heif_colour::correct(path, &mut px);
        Ok((w, h, px))
    }

    /// Decode a picture held in memory (the probes of [`super::heif_colour`]), as WIC does it.
    pub(super) fn decode_bytes(bytes: &[u8], max_pixels: u64) -> Result<Decoded> {
        let f = factory()?;
        // SAFETY: WIC calls on objects it made; `bytes` outlives the stream and decoder.
        unsafe {
            let stream = f.CreateStream()?;
            stream.InitializeFromMemory(bytes)?;
            let dec = f.CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand)?;
            decode_with(&f, &dec, max_pixels)
        }
    }

    fn decode_with(f: &IWICImagingFactory, dec: &IWICBitmapDecoder, max_pixels: u64) -> Result<Decoded> {
        // SAFETY: WIC calls on objects it made; the buffer handed to CopyPixels is as large as
        // the stride and height given with it.
        unsafe {
            let frame = dec.GetFrame(0).map_err(|e| anyhow!(e).context("the picture can't be read"))?;
            let (mut w, mut h) = (0u32, 0u32);
            frame.GetSize(&mut w, &mut h)?;
            checked(w, h, max_pixels)?;
            let mut src: IWICBitmapSource = frame.cast()?;
            let turn = transform(orientation(&frame));
            if turn != WICBitmapTransformRotate0 {
                let r = f.CreateBitmapFlipRotator()?;
                r.Initialize(&src, turn)?;
                src = r.cast()?;
            }
            let conv = f.CreateFormatConverter()?;
            conv.Initialize(&src, &GUID_WICPixelFormat32bppBGRA, WICBitmapDitherTypeNone, None::<&IWICPalette>, 0.0, WICBitmapPaletteTypeCustom)?;
            conv.GetSize(&mut w, &mut h)?;
            let len = checked(w, h, max_pixels)?;
            if u32::try_from(len).is_err() {
                bail!("the picture is too large: {w}x{h}");
            }
            let mut px = buffer(len)?;
            conv.CopyPixels(std::ptr::null(), w * 4, &mut px).map_err(|e| anyhow!(e).context("the picture can't be decoded"))?;
            Ok((w, h, px))
        }
    }

    /// The EXIF-style orientation (1-8) WIC reports for the picture; 1 when it has none.
    fn orientation(frame: &IWICBitmapFrameDecode) -> u16 {
        // SAFETY: the PROPVARIANT is WIC's to fill and is cleared after it is read.
        unsafe {
            let Ok(q) = frame.GetMetadataQueryReader() else { return 1 };
            let mut v = PROPVARIANT::default();
            if q.GetMetadataByName(w!("System.Photo.Orientation"), &mut v).is_err() {
                return 1;
            }
            let o = if v.Anonymous.Anonymous.vt == VT_UI2 { v.Anonymous.Anonymous.Anonymous.uiVal } else { 1 };
            let _ = PropVariantClear(&mut v);
            o
        }
    }

    /// What turns a picture with orientation `o` upright.
    pub(super) fn transform(o: u16) -> WICBitmapTransformOptions {
        let flip = WICBitmapTransformFlipHorizontal.0;
        WICBitmapTransformOptions(match o {
            2 => flip,
            3 => WICBitmapTransformRotate180.0,
            4 => WICBitmapTransformFlipVertical.0,
            // WIC flips first, then turns clockwise.
            5 => WICBitmapTransformRotate270.0 | flip,
            6 => WICBitmapTransformRotate90.0,
            7 => WICBitmapTransformRotate90.0 | flip,
            8 => WICBitmapTransformRotate270.0,
            _ => 0,
        })
    }
}

/// WIC's AV1 and HEVC decoders don't always use the colour matrix FFmpeg uses (this Windows
/// decodes every 8-bit AVIF as BT.709, and HEIF with an unspecified matrix as BT.709 where
/// FFmpeg and libheif take BT.601). The file's colour signalling is read here the way FFmpeg
/// reads it ([`crate::colour`]: the AV1 sequence header or HEVC SPS, the `colr` box where the
/// codec says nothing), WIC's own choice is found once per process by decoding a tiny built-in
/// picture of known Y'CbCr (so a Windows that fixes this isn't corrected twice), and where the
/// two differ the pixels are turned back into Y'CbCr with WIC's matrix and out again with the
/// file's.
#[cfg(windows)]
mod heif_colour {
    use std::path::Path;
    use std::sync::OnceLock;

    use crate::colour::{Av1Decoder, ContainerColour, stream_colour_with};
    use crate::types::{Codec, Rational, Track, TrackKind};

    /// The largest file read for its colour signalling.
    const MAX_FILE: u64 = 256 << 20;

    /// A Y'CbCr matrix: Kr and Kb, or identity (GBR).
    #[derive(Debug, Clone, Copy, PartialEq)]
    pub(super) enum Matrix {
        Ycc(f32, f32),
        Identity,
    }

    /// The matrix swscale uses for an `AVColorSpace` (unspecified: BT.601, its default).
    pub(super) fn matrix(code: u8) -> Option<Matrix> {
        Some(match code {
            0 => Matrix::Identity,
            1 => Matrix::Ycc(0.2126, 0.0722),
            2 | 5 | 6 => Matrix::Ycc(0.299, 0.114),
            4 => Matrix::Ycc(0.30, 0.11),
            7 => Matrix::Ycc(0.212, 0.087),
            9 | 10 => Matrix::Ycc(0.2627, 0.0593),
            _ => return None,
        })
    }

    /// What a HEIF file's primary picture is coded with, and how its colour is signalled.
    pub(super) struct Info {
        pub av1: bool,
        /// av1C or hvcC.
        pub config: Vec<u8>,
        /// The `colr` nclx box: matrix and full range.
        pub nclx: Option<(u16, bool)>,
        /// The coded picture's bytes (the first tile of a grid).
        pub data: Vec<u8>,
        pub high_bit_depth: bool,
        pub monochrome: bool,
    }

    struct Bx<'a> {
        kind: [u8; 4],
        body: &'a [u8],
    }

    fn be(d: &[u8], o: usize, n: usize) -> Option<u64> {
        let b = d.get(o..o.checked_add(n)?)?;
        Some(b.iter().fold(0u64, |v, x| v << 8 | *x as u64))
    }

    fn boxes(mut d: &[u8]) -> Vec<Bx<'_>> {
        let mut v = Vec::new();
        while d.len() >= 8 {
            let (mut size, kind) = (be(d, 0, 4).unwrap_or(0), [d[4], d[5], d[6], d[7]]);
            let mut head = 8;
            if size == 1 {
                let Some(large) = be(d, 8, 8) else { break };
                (size, head) = (large, 16);
            } else if size == 0 {
                size = d.len() as u64;
            }
            if size < head as u64 || size > d.len() as u64 {
                break;
            }
            v.push(Bx { kind, body: &d[head..size as usize] });
            d = &d[size as usize..];
        }
        v
    }

    fn child<'a>(list: &'a [Bx<'a>], kind: &[u8; 4]) -> Option<&'a Bx<'a>> {
        list.iter().find(|b| &b.kind == kind)
    }

    pub(super) fn info(file: &[u8]) -> Option<Info> {
        let top = boxes(file);
        let meta = child(&top, b"meta")?.body.get(4..)?;
        let meta = boxes(meta);
        let pitm = child(&meta, b"pitm")?.body;
        let primary = if pitm.first()? == &0 { be(pitm, 4, 2)? } else { be(pitm, 4, 4)? } as u32;
        // Item types (infe version 2 / 3).
        let iinf = child(&meta, b"iinf")?.body;
        let skip = if iinf.first()? == &0 { 6 } else { 8 };
        let mut types = Vec::new();
        for infe in boxes(iinf.get(skip..)?).iter().filter(|b| &b.kind == b"infe") {
            let d = infe.body;
            let (id, at) = match d.first()? {
                2 => (be(d, 4, 2)? as u32, 8),
                3 => (be(d, 4, 4)? as u32, 10),
                _ => continue,
            };
            types.push((id, d.get(at..at + 4)?.to_vec()));
        }
        let type_of = |id: u32| types.iter().find(|t| t.0 == id).map(|t| t.1.as_slice());
        // A grid: its first tile (iref dimg) carries the codec configuration.
        let mut coded = primary;
        if type_of(primary) == Some(b"grid") {
            let iref = child(&meta, b"iref")?.body;
            let wide = iref.first()? != &0;
            let n = if wide { 4 } else { 2 };
            let tile = boxes(iref.get(4..)?).into_iter().find(|r| &r.kind == b"dimg" && be(r.body, 0, n) == Some(primary as u64))?;
            coded = be(tile.body, n + 2, n)? as u32;
        }
        let av1 = match type_of(coded)? {
            b"av01" => true,
            b"hvc1" => false,
            _ => return None,
        };
        // Properties of an item, in ipma order.
        let iprp = boxes(child(&meta, b"iprp")?.body);
        let ipco = boxes(child(&iprp, b"ipco")?.body);
        let ipma = child(&iprp, b"ipma")?.body;
        let props = |item: u32| -> Vec<&Bx<'_>> {
            let mut out = Vec::new();
            let (version, flags) = (ipma.first().copied().unwrap_or(0), be(ipma, 1, 3).unwrap_or(0));
            let Some(count) = be(ipma, 4, 4) else { return out };
            let mut o = 8;
            for _ in 0..count {
                let id_len = if version < 1 { 2 } else { 4 };
                let (Some(id), Some(n)) = (be(ipma, o, id_len), be(ipma, o + id_len, 1)) else { break };
                o += id_len + 1;
                let size = if flags & 1 != 0 { 2 } else { 1 };
                for _ in 0..n {
                    let Some(v) = be(ipma, o, size) else { break };
                    o += size;
                    let index = (v & if size == 2 { 0x7fff } else { 0x7f }) as usize;
                    if id == item as u64 && index > 0 && let Some(p) = ipco.get(index - 1) {
                        out.push(p);
                    }
                }
            }
            out
        };
        let (pp, cp) = (props(primary), props(coded));
        let config = cp.iter().find(|p| &p.kind == if av1 { b"av1C" } else { b"hvcC" })?.body.to_vec();
        let nclx = pp.iter().chain(cp.iter()).filter(|p| &p.kind == b"colr" && p.body.get(..4) == Some(b"nclx")).find_map(|p| Some((be(p.body, 8, 2)? as u16, p.body.get(10)? & 0x80 != 0)));
        let (high_bit_depth, monochrome) = if av1 {
            let b = *config.get(2)?;
            (b & 0x60 != 0, b & 0x10 != 0)
        } else {
            (config.get(21)? & 7 != 0, config.get(16)? & 3 == 0)
        };
        Some(Info { av1, config, nclx, data: item_data(file, &meta, coded).unwrap_or_default(), high_bit_depth, monochrome })
    }

    /// An item's bytes from `iloc` (in the file or in `idat`).
    fn item_data(file: &[u8], meta: &[Bx<'_>], item: u32) -> Option<Vec<u8>> {
        let d = child(meta, b"iloc")?.body;
        let v = *d.first()?;
        let (off_size, len_size) = ((d.get(4)? >> 4) as usize, (d.get(4)? & 15) as usize);
        let (base_size, index_size) = ((d.get(5)? >> 4) as usize, if v >= 1 { (d.get(5)? & 15) as usize } else { 0 });
        let (count, mut o) = if v < 2 { (be(d, 6, 2)?, 8) } else { (be(d, 6, 4)?, 10) };
        for _ in 0..count {
            let id = if v < 2 { be(d, o, 2)? } else { be(d, o, 4)? };
            o += if v < 2 { 2 } else { 4 };
            let method = if v >= 1 {
                o += 2;
                be(d, o - 2, 2)? & 15
            } else {
                0
            };
            o += 2;
            let base = if base_size > 0 { be(d, o, base_size)? } else { 0 };
            o += base_size;
            let extents = be(d, o, 2)?;
            o += 2;
            let mut out = Vec::new();
            for _ in 0..extents {
                o += index_size;
                let off = if off_size > 0 { be(d, o, off_size)? } else { 0 };
                o += off_size;
                let len = if len_size > 0 { be(d, o, len_size)? } else { 0 };
                o += len_size;
                if id == item as u64 {
                    out.push((base + off, len));
                }
            }
            if id == item as u64 {
                let source = match method {
                    0 => file,
                    1 => child(meta, b"idat")?.body,
                    _ => return None,
                };
                let mut data = Vec::new();
                for (at, len) in out {
                    let at = usize::try_from(at).ok()?;
                    let end = if len == 0 { source.len() } else { at.checked_add(usize::try_from(len).ok()?)? };
                    data.extend_from_slice(source.get(at..end)?);
                }
                return Some(data);
            }
        }
        None
    }

    /// FFmpeg's matrix and range for the file's primary picture.
    fn ffmpeg_colour(i: &Info) -> crate::colour::Colour {
        let track = Track {
            codec: if i.av1 { Codec::Av1 } else { Codec::Hevc },
            kind: TrackKind::Video { width: 0, height: 0, frame_rate: None },
            time_base: Rational::new(1, 1),
            extradata: i.config.clone(),
            duration: None,
            codec_tag: String::new(),
        };
        // mov_read_colr: codes without a name become unspecified.
        let container = ContainerColour { matrix: i.nclx.map(|(m, _)| if m < 18 { m as u8 } else { 2 }), full_range: i.nclx.map(|n| n.1), chroma_loc: None };
        stream_colour_with(&track, (!i.data.is_empty()).then_some(&i.data[..]), &container, Av1Decoder::Libdav1d)
    }

    /// A built-in picture of one colour with known Y'CbCr, tagged as `tagged` (an AVColorSpace).
    struct Probe {
        file: &'static [u8],
        ycc: [u32; 3],
        bits: u32,
        full: bool,
    }

    // Made by the `make_probes` test: 64x64 of RGB (230, 40, 40).
    /// 8-bit 4:4:4 AVIF, BT.601 full range (libaom through FFmpeg).
    const AV1_8: Probe = Probe { file: include_bytes!("still-probes/av1-8.avif"), ycc: [97, 95, 223], bits: 8, full: true };
    /// 10-bit 4:4:4 AVIF, BT.601 limited range.
    const AV1_10: Probe = Probe { file: include_bytes!("still-probes/av1-10.avif"), ycc: [397, 399, 846], bits: 10, full: false };
    /// HEIF from WIC's own encoder: BT.709 values, full range, matrix unspecified.
    const HEVC_UNSPECIFIED: Probe = Probe { file: include_bytes!("still-probes/hevc-unspecified.heic"), ycc: [80, 106, 223], bits: 8, full: true };

    /// Y'CbCr to RGB (0-1) with `m`; Cb and Cr centred on 0.
    fn to_rgb(m: Matrix, y: f32, cb: f32, cr: f32) -> [f32; 3] {
        match m {
            Matrix::Ycc(kr, kb) => {
                let (r, b) = (y + 2.0 * (1.0 - kr) * cr, y + 2.0 * (1.0 - kb) * cb);
                [r, (y - kr * r - kb * b) / (1.0 - kr - kb), b]
            }
            // GBR: the "Cb" plane is blue, "Cr" red, with no centre.
            Matrix::Identity => [cr + 0.5, y, cb + 0.5],
        }
    }

    fn to_ycc(m: Matrix, [r, g, b]: [f32; 3]) -> [f32; 3] {
        match m {
            Matrix::Ycc(kr, kb) => {
                let y = kr * r + (1.0 - kr - kb) * g + kb * b;
                [y, (b - y) / (2.0 * (1.0 - kb)), (r - y) / (2.0 * (1.0 - kr))]
            }
            Matrix::Identity => [g, b - 0.5, r - 0.5],
        }
    }

    /// Which of BT.601 and BT.709 WIC decoded `p` with (as an AVColorSpace: 6 or 1); `None`
    /// when it can't read it or the colour matches neither.
    fn seen(p: &Probe) -> Option<u8> {
        let (_, _, px) = super::wic::decode_bytes(p.file, 1 << 20).ok()?;
        let at = (32 * 64 + 32) * 4;
        let got = [px.get(at + 2)?, px.get(at + 1)?, px.get(at)?].map(|v| *v as f32);
        let s = (1u32 << (p.bits - 8)) as f32;
        let [y, cb, cr] = p.ycc.map(|v| v as f32);
        let max = ((1u32 << p.bits) - 1) as f32;
        let (y, cb, cr) = if p.full { (y / max, (cb - 128.0 * s) / max, (cr - 128.0 * s) / max) } else { ((y - 16.0 * s) / (219.0 * s), (cb - 128.0 * s) / (224.0 * s), (cr - 128.0 * s) / (224.0 * s)) };
        [6u8, 1].into_iter().find(|&code| {
            let want = to_rgb(matrix(code).unwrap(), y, cb, cr).map(|v| (v.clamp(0.0, 1.0) * 255.0).round());
            want.iter().zip(&got).all(|(a, b)| (a - b).abs() <= 4.0)
        })
    }

    /// Each probe is decoded at most once per process.
    fn seen_once(cell: &'static OnceLock<Option<u8>>, p: &Probe) -> Option<u8> {
        *cell.get_or_init(|| {
            let s = seen(p);
            log::debug!("WIC decodes the colour probe of {} bytes as {s:?}", p.file.len());
            s
        })
    }

    /// The matrix WIC used for a picture like `i`, when it isn't the one FFmpeg uses.
    fn wic_matrix(i: &Info, file_matrix: u8) -> Option<Matrix> {
        static AV1_8_SEEN: OnceLock<Option<u8>> = OnceLock::new();
        static AV1_10_SEEN: OnceLock<Option<u8>> = OnceLock::new();
        static HEVC_SEEN: OnceLock<Option<u8>> = OnceLock::new();
        let used = if i.av1 {
            // The probe is BT.601: WIC either follows the file (and leaves it be) or uses
            // BT.709 whatever the file says.
            let (cell, probe) = if i.high_bit_depth { (&AV1_10_SEEN, &AV1_10) } else { (&AV1_8_SEEN, &AV1_8) };
            (seen_once(cell, probe)? == 1).then_some(1)?
        } else {
            // Only the unspecified matrix is known to differ.
            if file_matrix != 2 {
                return None;
            }
            seen_once(&HEVC_SEEN, &HEVC_UNSPECIFIED)?
        };
        let (used, want) = (matrix(used)?, matrix(file_matrix)?);
        (used != want).then_some(used)
    }

    /// Re-do WIC's colour conversion of `path`'s pixels with FFmpeg's matrix, where they differ.
    pub(super) fn correct(path: &Path, px: &mut [u8]) {
        let Ok(meta) = std::fs::metadata(path) else { return };
        if meta.len() > MAX_FILE {
            return;
        }
        let Ok(file) = std::fs::read(path) else { return };
        if file.get(4..8) != Some(b"ftyp") {
            return;
        }
        let Some(i) = info(&file) else { return };
        if i.monochrome {
            return;
        }
        let c = ffmpeg_colour(&i);
        // GBR (identity) WIC reads right itself (measured on 8-bit AVIF).
        if matrix(c.matrix).is_none_or(|m| m == Matrix::Identity) {
            return;
        }
        let Some(want) = matrix(c.matrix) else { return };
        let Some(used) = wic_matrix(&i, c.matrix) else { return };
        log::debug!("re-doing WIC's colours of {:?} with matrix {} (WIC used {used:?})", path.extension(), c.matrix);
        convert(px, used, want);
    }

    /// RGB decoded with `from` to RGB decoded with `to`, from the same Y'CbCr. The range
    /// cancels out: WIC keeps the file's.
    pub(super) fn convert(px: &mut [u8], from: Matrix, to: Matrix) {
        for p in px.as_chunks_mut::<4>().0 {
            let rgb = [p[2], p[1], p[0]].map(|v| v as f32 / 255.0);
            let [y, cb, cr] = to_ycc(from, rgb);
            let [r, g, b] = to_rgb(to, y, cb, cr).map(|v| (v.clamp(0.0, 1.0) * 255.0).round() as u8);
            (p[0], p[1], p[2]) = (b, g, r);
        }
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use std::ffi::{CStr, CString, c_char, c_int, c_void};
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;
    use std::ptr::null_mut;

    use anyhow::{Context, Result, anyhow, bail};
    use libloading::Library;

    use super::{Decoded, buffer, checked};

    pub fn decode(path: &Path, max_pixels: u64) -> Result<Decoded> {
        let mut head = [0u8; 12];
        let n = {
            use std::io::Read;
            let mut f = std::fs::File::open(path).with_context(|| format!("{} can't be opened", path.display()))?;
            let mut n = 0;
            while n < head.len() {
                match f.read(&mut head[n..])? {
                    0 => break,
                    k => n += k,
                }
            }
            n
        };
        let head = &head[..n];
        if head.starts_with(&[0xff, 0x0a]) || head.starts_with(b"\0\0\0\x0cJXL \r\n\x87\n") {
            jxl(path, max_pixels)
        } else if head.starts_with(b"\0\0\0\x0cjP  \r\n\x87\n") {
            jp2(path, max_pixels, super::jp2::CODEC_JP2)
        } else if head.starts_with(&[0xff, 0x4f, 0xff, 0x51]) {
            jp2(path, max_pixels, super::jp2::CODEC_J2K)
        } else if head.get(4..8) == Some(b"ftyp") {
            heif(path, max_pixels)
        } else {
            bail!("this is not an AVIF, HEIF, JPEG XL or JPEG 2000 picture")
        }
    }

    /// The first of `names` that loads.
    fn load(names: &[&str], need: &str) -> Result<Library> {
        for n in names {
            // SAFETY: loading a system codec library; its initialisers are its own.
            if let Ok(l) = unsafe { Library::new(n) } {
                return Ok(l);
            }
        }
        bail!("{need} (not found: {})", names.join(", "))
    }

    /// Look up `name` in `lib` as a function of type `T`.
    ///
    /// SAFETY (for callers): `T` must be the C signature the library documents for `name`.
    unsafe fn sym<T: Copy>(lib: &Library, name: &str) -> Result<T> {
        // SAFETY: see above.
        unsafe { lib.get::<T>(name.as_bytes()).map(|s| *s).map_err(|_| anyhow!("{name} is missing from the codec library")) }
    }

    /// Runs its closure when dropped: frees what a C library handed out, on every way out.
    struct Free<F: FnMut()>(F);
    impl<F: FnMut()> Drop for Free<F> {
        fn drop(&mut self) {
            (self.0)()
        }
    }

    fn c_path(path: &Path) -> Result<CString> {
        CString::new(path.as_os_str().as_bytes()).context("the file name holds a NUL")
    }

    // ---- libheif: HEIC, HEIF, AVIF ----

    #[repr(C)]
    struct HeifError {
        code: c_int,
        subcode: c_int,
        message: *const c_char,
    }

    type P = *mut c_void;
    const HEIF_COLORSPACE_RGB: c_int = 1;
    const HEIF_CHROMA_INTERLEAVED_RGBA: c_int = 11;
    const HEIF_CHANNEL_INTERLEAVED: c_int = 10;

    fn heif_ok(e: HeifError, what: &str) -> Result<()> {
        if e.code == 0 {
            return Ok(());
        }
        let msg = if e.message.is_null() { String::new() } else { unsafe { CStr::from_ptr(e.message) }.to_string_lossy().trim().to_string() };
        bail!("{what}: {msg} (libheif error {}.{})", e.code, e.subcode)
    }

    fn heif(path: &Path, max_pixels: u64) -> Result<Decoded> {
        let lib = load(&["libheif.so.1"], "HEIF and AVIF pictures need libheif")?;
        let file = c_path(path)?;
        // SAFETY: libheif 1.x's stable C API, used as documented; everything it hands out is
        // released by the guards below, in reverse order.
        unsafe {
            if let Ok(init) = sym::<unsafe extern "C" fn(P) -> HeifError>(&lib, "heif_init") {
                heif_ok(init(null_mut()), "libheif did not start")?;
            }
            let context_alloc: unsafe extern "C" fn() -> P = sym(&lib, "heif_context_alloc")?;
            let context_free: unsafe extern "C" fn(P) = sym(&lib, "heif_context_free")?;
            let read_from_file: unsafe extern "C" fn(P, *const c_char, P) -> HeifError = sym(&lib, "heif_context_read_from_file")?;
            let primary: unsafe extern "C" fn(P, *mut P) -> HeifError = sym(&lib, "heif_context_get_primary_image_handle")?;
            let handle_release: unsafe extern "C" fn(P) = sym(&lib, "heif_image_handle_release")?;
            let handle_width: unsafe extern "C" fn(P) -> c_int = sym(&lib, "heif_image_handle_get_width")?;
            let handle_height: unsafe extern "C" fn(P) -> c_int = sym(&lib, "heif_image_handle_get_height")?;
            let decode_image: unsafe extern "C" fn(P, *mut P, c_int, c_int, P) -> HeifError = sym(&lib, "heif_decode_image")?;
            let image_release: unsafe extern "C" fn(P) = sym(&lib, "heif_image_release")?;
            let image_width: unsafe extern "C" fn(P, c_int) -> c_int = sym(&lib, "heif_image_get_width")?;
            let image_height: unsafe extern "C" fn(P, c_int) -> c_int = sym(&lib, "heif_image_get_height")?;
            let plane: unsafe extern "C" fn(P, c_int, *mut c_int) -> *const u8 = sym(&lib, "heif_image_get_plane_readonly")?;

            let ctx = context_alloc();
            if ctx.is_null() {
                bail!("libheif did not start");
            }
            let _ctx = Free(|| context_free(ctx));
            heif_ok(read_from_file(ctx, file.as_ptr(), null_mut()), "the picture can't be read")?;
            let mut handle: P = null_mut();
            heif_ok(primary(ctx, &mut handle), "the picture can't be read")?;
            if handle.is_null() {
                bail!("the file holds no picture");
            }
            let _handle = Free(|| handle_release(handle));
            let (w, h) = (handle_width(handle), handle_height(handle));
            checked(w.max(0) as u32, h.max(0) as u32, max_pixels)?;
            let mut img: P = null_mut();
            // No options: libheif applies the file's rotation and mirroring (irot, imir).
            heif_ok(decode_image(handle, &mut img, HEIF_COLORSPACE_RGB, HEIF_CHROMA_INTERLEAVED_RGBA, null_mut()), "the picture can't be decoded")?;
            if img.is_null() {
                bail!("the picture can't be decoded");
            }
            let _img = Free(|| image_release(img));
            let (w, h) = (image_width(img, HEIF_CHANNEL_INTERLEAVED), image_height(img, HEIF_CHANNEL_INTERLEAVED));
            let (w, h) = (u32::try_from(w).unwrap_or(0), u32::try_from(h).unwrap_or(0));
            let len = checked(w, h, max_pixels)?;
            let mut stride: c_int = 0;
            let src = plane(img, HEIF_CHANNEL_INTERLEAVED, &mut stride);
            let row = w as usize * 4;
            if src.is_null() || (stride as usize) < row || stride < 0 {
                bail!("libheif gave no pixels");
            }
            let mut px = buffer(len)?;
            for (y, out) in px.chunks_exact_mut(row).enumerate() {
                let line = std::slice::from_raw_parts(src.add(y * stride as usize), row);
                for (o, i) in out.as_chunks_mut::<4>().0.iter_mut().zip(line.as_chunks::<4>().0) {
                    o.copy_from_slice(&[i[2], i[1], i[0], i[3]]);
                }
            }
            Ok((w, h, px))
        }
    }

    // ---- libjxl: JPEG XL ----

    const JXL_DEC_SUCCESS: c_int = 0;
    const JXL_DEC_ERROR: c_int = 1;
    const JXL_DEC_NEED_MORE_INPUT: c_int = 2;
    const JXL_DEC_NEED_IMAGE_OUT_BUFFER: c_int = 5;
    const JXL_DEC_BASIC_INFO: c_int = 0x40;
    const JXL_DEC_COLOR_ENCODING: c_int = 0x100;
    const JXL_DEC_FULL_IMAGE: c_int = 0x1000;
    const JXL_TYPE_UINT8: u32 = 2;

    #[repr(C)]
    struct JxlPixelFormat {
        num_channels: u32,
        data_type: u32,
        endianness: u32,
        align: usize,
    }

    /// The largest JPEG XL file read: the whole file is handed to the decoder at once.
    const MAX_JXL_FILE: u64 = 1 << 30;

    fn jxl(path: &Path, max_pixels: u64) -> Result<Decoded> {
        let names = ["libjxl.so.0.11", "libjxl.so.0.10", "libjxl.so.0.9", "libjxl.so.0.8", "libjxl.so.0.7", "libjxl.so.0.6", "libjxl.so.1", "libjxl.so"];
        let lib = load(&names, "JPEG XL pictures need libjxl")?;
        let len = std::fs::metadata(path)?.len();
        if len > MAX_JXL_FILE {
            bail!("the file is too large");
        }
        let data = std::fs::read(path)?;
        // SAFETY: libjxl's C decoder API as documented; the decoder is destroyed on every way
        // out, and the output buffer outlives it being used.
        unsafe {
            let create: unsafe extern "C" fn(P) -> P = sym(&lib, "JxlDecoderCreate")?;
            let destroy: unsafe extern "C" fn(P) = sym(&lib, "JxlDecoderDestroy")?;
            let subscribe: unsafe extern "C" fn(P, c_int) -> c_int = sym(&lib, "JxlDecoderSubscribeEvents")?;
            let set_input: unsafe extern "C" fn(P, *const u8, usize) -> c_int = sym(&lib, "JxlDecoderSetInput")?;
            let close_input: Option<unsafe extern "C" fn(P)> = sym(&lib, "JxlDecoderCloseInput").ok();
            let process: unsafe extern "C" fn(P) -> c_int = sym(&lib, "JxlDecoderProcessInput")?;
            let basic_info: unsafe extern "C" fn(P, *mut u8) -> c_int = sym(&lib, "JxlDecoderGetBasicInfo")?;
            let out_size: unsafe extern "C" fn(P, *const JxlPixelFormat, *mut usize) -> c_int = sym(&lib, "JxlDecoderImageOutBufferSize")?;
            let set_out: unsafe extern "C" fn(P, *const JxlPixelFormat, *mut u8, usize) -> c_int = sym(&lib, "JxlDecoderSetImageOutBuffer")?;
            // Optional: lossy (XYB) pictures then come out as sRGB, as FFmpeg's libjxl
            // decoder asked for.
            let srgb: Option<unsafe extern "C" fn(*mut u8, c_int)> = sym(&lib, "JxlColorEncodingSetToSRGB").ok();
            let preferred: Option<unsafe extern "C" fn(P, *const u8) -> c_int> = sym(&lib, "JxlDecoderSetPreferredColorProfile").ok();

            let dec = create(null_mut());
            if dec.is_null() {
                bail!("libjxl did not start");
            }
            let _dec = Free(|| destroy(dec));
            if subscribe(dec, JXL_DEC_BASIC_INFO | JXL_DEC_COLOR_ENCODING | JXL_DEC_FULL_IMAGE) != JXL_DEC_SUCCESS {
                bail!("libjxl did not start");
            }
            if set_input(dec, data.as_ptr(), data.len()) != JXL_DEC_SUCCESS {
                bail!("libjxl did not take the file");
            }
            if let Some(close) = close_input {
                close(dec);
            }
            let format = JxlPixelFormat { num_channels: 4, data_type: JXL_TYPE_UINT8, endianness: 0, align: 0 };
            let (mut w, mut h, mut gray) = (0u32, 0u32, false);
            let mut px: Vec<u8> = Vec::new();
            loop {
                match process(dec) {
                    JXL_DEC_BASIC_INFO => {
                        // JxlBasicInfo is about 200 bytes; xsize, ysize and
                        // num_color_channels are at fixed places at its start.
                        let mut info = [0u32; 256];
                        if basic_info(dec, info.as_mut_ptr().cast()) != JXL_DEC_SUCCESS {
                            bail!("the picture can't be read");
                        }
                        (w, h, gray) = (info[1], info[2], info[13] == 1);
                        checked(w, h, max_pixels)?;
                    }
                    JXL_DEC_COLOR_ENCODING => {
                        if let (Some(srgb), Some(preferred)) = (srgb, preferred) {
                            let mut enc = [0u64; 64];
                            srgb(enc.as_mut_ptr().cast(), c_int::from(gray));
                            // Refused for pictures not stored as XYB: they keep their own.
                            let _ = preferred(dec, enc.as_ptr().cast());
                        }
                    }
                    JXL_DEC_NEED_IMAGE_OUT_BUFFER => {
                        let len = checked(w, h, max_pixels)?;
                        let mut size = 0usize;
                        if out_size(dec, &format, &mut size) != JXL_DEC_SUCCESS || size != len {
                            bail!("the picture can't be decoded");
                        }
                        px = buffer(len)?;
                        if set_out(dec, &format, px.as_mut_ptr(), px.len()) != JXL_DEC_SUCCESS {
                            bail!("the picture can't be decoded");
                        }
                    }
                    // The first picture is enough (an animation shows its first).
                    JXL_DEC_FULL_IMAGE if !px.is_empty() => break,
                    JXL_DEC_SUCCESS | JXL_DEC_FULL_IMAGE => bail!("the file holds no picture"),
                    JXL_DEC_NEED_MORE_INPUT => bail!("the file is cut off"),
                    JXL_DEC_ERROR => bail!("the picture is damaged"),
                    other => bail!("libjxl stopped unexpectedly ({other})"),
                }
            }
            for p in px.as_chunks_mut::<4>().0 {
                p.swap(0, 2);
            }
            Ok((w, h, px))
        }
    }

    // ---- libopenjp2: JPEG 2000 ----

    fn jp2(path: &Path, max_pixels: u64, codec_format: c_int) -> Result<Decoded> {
        let lib = load(&["libopenjp2.so.7"], "JPEG 2000 pictures need libopenjp2")?;
        // SAFETY: the types are OpenJPEG 2.x's documented signatures; `lib` outlives `api`.
        let api = unsafe {
            super::jp2::Opj {
                stream_default_create: sym(&lib, "opj_stream_default_create")?,
                stream_set_read_function: sym(&lib, "opj_stream_set_read_function")?,
                stream_set_skip_function: sym(&lib, "opj_stream_set_skip_function")?,
                stream_set_seek_function: sym(&lib, "opj_stream_set_seek_function")?,
                stream_set_user_data: sym(&lib, "opj_stream_set_user_data")?,
                stream_set_user_data_length: sym(&lib, "opj_stream_set_user_data_length")?,
                stream_destroy: sym(&lib, "opj_stream_destroy")?,
                create_decompress: sym(&lib, "opj_create_decompress")?,
                destroy_codec: sym(&lib, "opj_destroy_codec")?,
                set_default_decoder_parameters: sym(&lib, "opj_set_default_decoder_parameters")?,
                setup_decoder: sym(&lib, "opj_setup_decoder")?,
                set_error_handler: sym(&lib, "opj_set_error_handler")?,
                set_warning_handler: sym(&lib, "opj_set_warning_handler")?,
                set_info_handler: sym(&lib, "opj_set_info_handler")?,
                read_header: sym(&lib, "opj_read_header")?,
                decode: sym(&lib, "opj_decode")?,
                end_decompress: sym(&lib, "opj_end_decompress")?,
                image_destroy: sym(&lib, "opj_image_destroy")?,
            }
        };
        super::jp2::decode(&api, path, max_pixels, codec_format)
    }
}

/// JPEG 2000 through OpenJPEG 2.x: the system's libopenjp2 on Linux, the copy built into
/// captare-media (third_party/codecs/openjpeg) on Windows. The file is read into memory and
/// handed over through OpenJPEG's stream callbacks (its own file stream opens paths with the
/// ANSI code page on Windows).
#[cfg(any(target_os = "linux", all(windows, feature = "worker")))]
mod jp2 {
    use std::ffi::{CStr, c_char, c_int, c_void};
    use std::path::Path;
    use std::ptr::null_mut;

    use anyhow::{Result, anyhow, bail};

    use super::{Decoded, buffer, checked};

    type P = *mut c_void;
    pub(super) const CODEC_J2K: c_int = 0;
    pub(super) const CODEC_JP2: c_int = 2;
    const CLRSPC_UNSPECIFIED: c_int = 0;
    const CLRSPC_SRGB: c_int = 1;
    const CLRSPC_GRAY: c_int = 2;
    const CLRSPC_SYCC: c_int = 3;
    /// The largest file read (the whole file is held in memory).
    const MAX_FILE: u64 = 1 << 30;

    type Handler = unsafe extern "C" fn(*const c_char, P);
    type ReadFn = unsafe extern "C" fn(P, usize, P) -> usize;
    type SkipFn = unsafe extern "C" fn(i64, P) -> i64;
    type SeekFn = unsafe extern "C" fn(i64, P) -> c_int;
    type FreeFn = unsafe extern "C" fn(P);

    /// The OpenJPEG functions used, with openjpeg.h's signatures (structures as pointers).
    pub(super) struct Opj {
        pub stream_default_create: unsafe extern "C" fn(c_int) -> P,
        pub stream_set_read_function: unsafe extern "C" fn(P, ReadFn),
        pub stream_set_skip_function: unsafe extern "C" fn(P, SkipFn),
        pub stream_set_seek_function: unsafe extern "C" fn(P, SeekFn),
        pub stream_set_user_data: unsafe extern "C" fn(P, P, Option<FreeFn>),
        pub stream_set_user_data_length: unsafe extern "C" fn(P, u64),
        pub stream_destroy: unsafe extern "C" fn(P),
        pub create_decompress: unsafe extern "C" fn(c_int) -> P,
        pub destroy_codec: unsafe extern "C" fn(P),
        pub set_default_decoder_parameters: unsafe extern "C" fn(P),
        pub setup_decoder: unsafe extern "C" fn(P, P) -> c_int,
        pub set_error_handler: unsafe extern "C" fn(P, Handler, P) -> c_int,
        pub set_warning_handler: unsafe extern "C" fn(P, Handler, P) -> c_int,
        pub set_info_handler: unsafe extern "C" fn(P, Handler, P) -> c_int,
        pub read_header: unsafe extern "C" fn(P, P, *mut P) -> c_int,
        pub decode: unsafe extern "C" fn(P, P, P) -> c_int,
        pub end_decompress: unsafe extern "C" fn(P, P) -> c_int,
        pub image_destroy: unsafe extern "C" fn(P),
    }

    /// The copy built into captare-media, when third_party/codecs/openjpeg was there.
    #[cfg(windows)]
    pub(super) fn built_in() -> Option<Opj> {
        captare_codecs::openjpeg::api().map(|a| Opj {
            stream_default_create: a.stream_default_create,
            stream_set_read_function: a.stream_set_read_function,
            stream_set_skip_function: a.stream_set_skip_function,
            stream_set_seek_function: a.stream_set_seek_function,
            stream_set_user_data: a.stream_set_user_data,
            stream_set_user_data_length: a.stream_set_user_data_length,
            stream_destroy: a.stream_destroy,
            create_decompress: a.create_decompress,
            destroy_codec: a.destroy_codec,
            set_default_decoder_parameters: a.set_default_decoder_parameters,
            setup_decoder: a.setup_decoder,
            set_error_handler: a.set_error_handler,
            set_warning_handler: a.set_warning_handler,
            set_info_handler: a.set_info_handler,
            read_header: a.read_header,
            decode: a.decode,
            end_decompress: a.end_decompress,
            image_destroy: a.image_destroy,
        })
    }

    /// The file being read, for the stream callbacks.
    struct Mem {
        data: Vec<u8>,
        pos: usize,
    }

    unsafe extern "C" fn mem_read(buf: P, n: usize, user: P) -> usize {
        // SAFETY: `user` is the Mem handed to opj_stream_set_user_data; `buf` holds `n` bytes.
        let m = unsafe { &mut *user.cast::<Mem>() };
        let left = m.data.len() - m.pos;
        if left == 0 {
            return usize::MAX;
        }
        let k = n.min(left);
        unsafe { std::ptr::copy_nonoverlapping(m.data.as_ptr().add(m.pos), buf.cast::<u8>(), k) };
        m.pos += k;
        k
    }

    unsafe extern "C" fn mem_skip(n: i64, user: P) -> i64 {
        // SAFETY: as in mem_read.
        let m = unsafe { &mut *user.cast::<Mem>() };
        let to = (m.pos as i64).saturating_add(n).clamp(0, m.data.len() as i64);
        let moved = to - m.pos as i64;
        m.pos = to as usize;
        if moved == 0 && n != 0 { -1 } else { moved }
    }

    unsafe extern "C" fn mem_seek(to: i64, user: P) -> c_int {
        // SAFETY: as in mem_read.
        let m = unsafe { &mut *user.cast::<Mem>() };
        if to < 0 || to as u64 > m.data.len() as u64 {
            return 0;
        }
        m.pos = to as usize;
        1
    }

    /// Runs its closure when dropped: frees what OpenJPEG handed out, on every way out.
    struct Free<F: FnMut()>(F);
    impl<F: FnMut()> Drop for Free<F> {
        fn drop(&mut self) {
            (self.0)()
        }
    }

    /// opj_image_comp_t (OpenJPEG 2.x).
    #[repr(C)]
    struct OpjComp {
        dx: u32,
        dy: u32,
        w: u32,
        h: u32,
        x0: u32,
        y0: u32,
        prec: u32,
        bpp: u32,
        sgnd: u32,
        resno_decoded: u32,
        factor: u32,
        data: *mut i32,
        alpha: u16,
    }

    /// opj_image_t (OpenJPEG 2.x).
    #[repr(C)]
    struct OpjImage {
        x0: u32,
        y0: u32,
        x1: u32,
        y1: u32,
        numcomps: u32,
        color_space: c_int,
        comps: *mut OpjComp,
        icc_profile_buf: *mut u8,
        icc_profile_len: u32,
    }

    unsafe extern "C" fn opj_quiet(_msg: *const c_char, _data: P) {}

    unsafe extern "C" fn opj_error(msg: *const c_char, data: P) {
        if !msg.is_null() && !data.is_null() {
            // SAFETY: `data` is the String handed to opj_set_error_handler below.
            let last = unsafe { &mut *data.cast::<String>() };
            *last = unsafe { CStr::from_ptr(msg) }.to_string_lossy().trim().to_string();
        }
    }

    pub(super) fn decode(api: &Opj, path: &Path, max_pixels: u64, codec_format: c_int) -> Result<Decoded> {
        if std::fs::metadata(path)?.len() > MAX_FILE {
            bail!("the file is too large");
        }
        let mut mem = Box::new(Mem { data: std::fs::read(path)?, pos: 0 });
        let len = mem.data.len() as u64;
        // SAFETY: OpenJPEG 2.x's C API as documented; codec, stream and image are destroyed on
        // every way out (the stream before `mem`, which it reads), and the components are read
        // only within the sizes OpenJPEG gives.
        unsafe {
            let stream = (api.stream_default_create)(1);
            if stream.is_null() {
                bail!("libopenjp2 did not start");
            }
            let _stream = Free(|| (api.stream_destroy)(stream));
            (api.stream_set_read_function)(stream, mem_read);
            (api.stream_set_skip_function)(stream, mem_skip);
            (api.stream_set_seek_function)(stream, mem_seek);
            (api.stream_set_user_data)(stream, (&mut *mem as *mut Mem).cast(), None);
            (api.stream_set_user_data_length)(stream, len);
            let codec = (api.create_decompress)(codec_format);
            if codec.is_null() {
                bail!("libopenjp2 did not start");
            }
            let _codec = Free(|| (api.destroy_codec)(codec));
            let mut last = Box::new(String::new());
            let last_ptr: P = (&mut *last as *mut String).cast();
            (api.set_error_handler)(codec, opj_error, last_ptr);
            (api.set_warning_handler)(codec, opj_quiet, null_mut());
            (api.set_info_handler)(codec, opj_quiet, null_mut());
            // opj_dparameters_t is about 8.3 KB (two 4096-byte file names).
            let mut params = vec![0u64; 4096];
            (api.set_default_decoder_parameters)(params.as_mut_ptr().cast());
            if (api.setup_decoder)(codec, params.as_mut_ptr().cast()) == 0 {
                bail!("libopenjp2 did not start");
            }
            let fail = |what: &str, last: &String| if last.is_empty() { anyhow!("{what}") } else { anyhow!("{what}: {last}") };
            let mut image: P = null_mut();
            let header = (api.read_header)(stream, codec, &mut image);
            let _image = Free(|| {
                if !image.is_null() {
                    (api.image_destroy)(image)
                }
            });
            if header == 0 || image.is_null() {
                return Err(fail("the picture can't be read", &last));
            }
            {
                let img = &*image.cast::<OpjImage>();
                let (w, h) = (img.x1.saturating_sub(img.x0), img.y1.saturating_sub(img.y0));
                checked(w, h, max_pixels)?;
            }
            if (api.decode)(codec, stream, image) == 0 || (api.end_decompress)(codec, stream) == 0 {
                return Err(fail("the picture is damaged", &last));
            }
            to_bgra(&*image.cast::<OpjImage>(), max_pixels)
        }
    }

    /// A component's value at full-size `(x, y)`, as 0-255.
    ///
    /// SAFETY: `c.data` holds `c.w * c.h` values (checked by the caller).
    unsafe fn sample(c: &OpjComp, x: u32, y: u32, dx0: u32, dy0: u32) -> i32 {
        let cx = ((x as u64 * dx0 as u64) / c.dx.max(1) as u64).min(c.w as u64 - 1) as usize;
        let cy = ((y as u64 * dy0 as u64) / c.dy.max(1) as u64).min(c.h as u64 - 1) as usize;
        // SAFETY: within w*h, see above.
        let mut v = unsafe { *c.data.add(cy * c.w as usize + cx) } as i64;
        if c.sgnd != 0 {
            v += 1 << (c.prec.clamp(1, 31) - 1);
        }
        let prec = c.prec.clamp(1, 31);
        let v = if prec > 8 { (v + (1 << (prec - 9))) >> (prec - 8) } else { (v * 255) / ((1 << prec) - 1) };
        v.clamp(0, 255) as i32
    }

    unsafe fn to_bgra(img: &OpjImage, max_pixels: u64) -> Result<Decoded> {
        let n = img.numcomps as usize;
        if n == 0 || img.comps.is_null() {
            bail!("the picture has no colour");
        }
        // SAFETY: OpenJPEG's image holds `numcomps` components.
        let comps = unsafe { std::slice::from_raw_parts(img.comps, n) };
        for c in comps {
            if c.data.is_null() || c.w == 0 || c.h == 0 {
                bail!("the picture was not decoded");
            }
        }
        let first = &comps[0];
        let (w, h) = (first.w, first.h);
        let len = checked(w, h, max_pixels)?;
        let ycc = n >= 3
            && (img.color_space == CLRSPC_SYCC
                || (img.color_space == CLRSPC_UNSPECIFIED && (comps[1].dx > first.dx || comps[1].dy > first.dy)));
        if !(matches!(img.color_space, CLRSPC_UNSPECIFIED | CLRSPC_SRGB | CLRSPC_GRAY | CLRSPC_SYCC) || img.color_space < 0) {
            bail!("JPEG 2000 pictures in this colour space can't be shown");
        }
        let gray = n < 3;
        let alpha = if gray { comps.get(1) } else { comps.get(3) };
        let mut px = buffer(len)?;
        let (dx0, dy0) = (first.dx.max(1), first.dy.max(1));
        for y in 0..h {
            for x in 0..w {
                // SAFETY: every component's data is non-null and w*h long (OpenJPEG's own).
                let (r, g, b) = unsafe {
                    if gray {
                        let v = sample(first, x, y, dx0, dy0);
                        (v, v, v)
                    } else if ycc {
                        let (yy, cb, cr) = (sample(first, x, y, dx0, dy0) as f32, sample(&comps[1], x, y, dx0, dy0) as f32 - 128.0, sample(&comps[2], x, y, dx0, dy0) as f32 - 128.0);
                        let c = |v: f32| v.round().clamp(0.0, 255.0) as i32;
                        (c(yy + 1.402 * cr), c(yy - 0.344136 * cb - 0.714136 * cr), c(yy + 1.772 * cb))
                    } else {
                        (sample(first, x, y, dx0, dy0), sample(&comps[1], x, y, dx0, dy0), sample(&comps[2], x, y, dx0, dy0))
                    }
                };
                let a = alpha.map_or(255, |c| unsafe { sample(c, x, y, dx0, dy0) });
                let o = (y as usize * w as usize + x as usize) * 4;
                px[o..o + 4].copy_from_slice(&[b as u8, g as u8, r as u8, a as u8]);
            }
        }
        Ok((w, h, px))
    }
}

#[cfg(test)]
mod tests {
    //! Pictures are made with the reference FFmpeg (`CAPTARE_REF_FFMPEG`) and, on Windows,
    //! with WIC's own HEIF and JPEG XL encoders, then decoded here and compared with FFmpeg's
    //! decode of the same file. `CAPTARE_STILL_SAMPLES` names a folder to keep them in (or,
    //! where FFmpeg isn't, to take them from: the Linux run uses the Windows run's samples).
    //! Without either, the tests say so and pass.

    use super::*;
    use std::path::PathBuf;
    use std::process::Command;

    const W: u32 = 97;
    const H: u32 = 61;

    /// A smooth picture with solid blocks and a varying alpha, as BGRA.
    fn source(alpha: bool) -> Vec<u8> {
        let mut v = Vec::new();
        for y in 0..H {
            for x in 0..W {
                let (mut r, mut g, mut b) = ((x * 255 / (W - 1)) as u8, (y * 255 / (H - 1)) as u8, 160u8);
                if (8..32).contains(&x) && (8..24).contains(&y) {
                    (r, g, b) = (230, 40, 40);
                }
                if (56..88).contains(&x) && (32..56).contains(&y) {
                    (r, g, b) = (30, 60, 220);
                }
                let a = if alpha { (64 + (x + y) * 191 / (W + H - 2)) as u8 } else { 255 };
                v.extend_from_slice(&[b, g, r, a]);
            }
        }
        v
    }

    fn ffmpeg() -> Option<PathBuf> {
        std::env::var_os("CAPTARE_REF_FFMPEG").map(PathBuf::from).filter(|p| p.is_file())
    }

    fn run(cmd: &mut Command) -> bool {
        let out = cmd.output().expect("start the reference FFmpeg");
        if !out.status.success() {
            eprintln!("{}", String::from_utf8_lossy(&out.stderr).lines().rev().take(4).collect::<Vec<_>>().join(" | "));
        }
        out.status.success()
    }

    /// FFmpeg's decode of `file` (stream 0) as BGRA; with `alpha_stream`, the alpha taken from
    /// that stream (AVIF keeps its alpha as a second picture).
    fn ffmpeg_decode(ff: &Path, file: &Path, alpha_stream: Option<u32>, rotate: bool) -> Option<Vec<u8>> {
        let raw = file.with_extension("ffmpeg.bgra");
        let mut c = Command::new(ff);
        c.args(["-hide_banner", "-loglevel", "error", "-y"]);
        if !rotate {
            c.arg("-noautorotate");
        }
        c.arg("-i").arg(file).args(["-map", "0:v:0", "-frames:v", "1", "-f", "rawvideo", "-pix_fmt", "bgra"]).arg(&raw);
        if !run(&mut c) {
            return None;
        }
        let mut px = std::fs::read(&raw).ok()?;
        if let Some(s) = alpha_stream {
            let a = file.with_extension("ffmpeg.gray");
            let mut c = Command::new(ff);
            c.args(["-hide_banner", "-loglevel", "error", "-y", "-i"]).arg(file).args(["-map", &format!("0:v:{s}"), "-frames:v", "1", "-f", "rawvideo", "-pix_fmt", "gray"]).arg(&a);
            if !run(&mut c) {
                return None;
            }
            let a = std::fs::read(&a).ok()?;
            for (p, a) in px.as_chunks_mut::<4>().0.iter_mut().zip(a) {
                p[3] = a;
            }
        }
        Some(px)
    }

    struct Sample {
        name: &'static str,
        /// What the decode is compared with: FFmpeg's decode, or the source when FFmpeg
        /// can't read it.
        against: &'static str,
        /// Largest difference allowed in any channel, and in the mean.
        max: u8,
        mean: f64,
        /// Where Windows is known to decode it differently from FFmpeg, and how: reported,
        /// not failed.
        windows_gap: Option<&'static str>,
        /// The same for Linux.
        linux_gap: Option<&'static str>,
    }

    // 4:2:0 pictures differ most at the sharp edges, where each decoder fills in the colour
    // its own way (FFmpeg's scaler, WIC's, libheif's): a large largest difference, a small mean.
    const SAMPLES: &[Sample] = &[
        // BT.601, as libavif writes by default and phones use. Odd-sized 4:2:0 pictures leave
        // the last colour column and row to each decoder's taste (FFmpeg and libheif differ
        // by a mean of 2.5 there, libheif being nearer the source).
        Sample { name: "yuv420.avif", against: "ffmpeg", max: 150, mean: 3.0, windows_gap: Some("WIC shifts odd-sized 4:2:0 pictures by a pixel"), linux_gap: None },
        Sample { name: "yuv444-10bit.avif", against: "ffmpeg", max: 4, mean: 1.0, windows_gap: None, linux_gap: None },
        Sample { name: "bt709.avif", against: "ffmpeg", max: 150, mean: 3.0, windows_gap: Some("WIC shifts odd-sized 4:2:0 pictures by a pixel"), linux_gap: None },
        Sample { name: "alpha.avif", against: "ffmpeg", max: 150, mean: 3.0, windows_gap: Some("WIC shows no AVIF alpha (FFmpeg's pictures pipe showed none either); WIC shifts odd-sized 4:2:0 pictures by a pixel"), linux_gap: None },
        Sample { name: "rotated.avif", against: "ffmpeg", max: 150, mean: 3.0, windows_gap: Some("WIC shifts odd-sized 4:2:0 pictures by a pixel"), linux_gap: None },
        // "even-": the source's top left 96x60 (the others are 97x61).
        Sample { name: "even-yuv420.avif", against: "ffmpeg", max: 140, mean: 1.5, windows_gap: None, linux_gap: None },
        // Corrected from WIC's 8-bit RGB: rounded twice, and colours WIC clipped don't come back.
        Sample { name: "even-yuv420-tv.avif", against: "ffmpeg", max: 140, mean: 1.6, windows_gap: None, linux_gap: None },
        Sample { name: "even-bt709.avif", against: "ffmpeg", max: 140, mean: 1.5, windows_gap: None, linux_gap: None },
        Sample { name: "even-identity.avif", against: "ffmpeg", max: 6, mean: 1.0, windows_gap: None, linux_gap: None },
        Sample { name: "even-bt709-10bit.avif", against: "ffmpeg", max: 6, mean: 1.0, windows_gap: None, linux_gap: None },
        Sample { name: "even-yuv444.avif", against: "ffmpeg", max: 20, mean: 0.5, windows_gap: None, linux_gap: None },
        Sample { name: "rgb-lossless.jp2", against: "ffmpeg", max: 0, mean: 0.0, windows_gap: None, linux_gap: None },
        Sample { name: "rgba-lossless.jp2", against: "ffmpeg", max: 0, mean: 0.0, windows_gap: None, linux_gap: None },
        Sample { name: "yuv420.jp2", against: "ffmpeg", max: 140, mean: 1.5, windows_gap: None, linux_gap: Some("FFmpeg writes limited-range YCbCr into JPEG 2000 and reads all of it as limited; the standard's sYCC, as openjpeg reads it, is full range") },
        // WIC's encoder writes BT.709 and leaves the matrix unspecified. FFmpeg crops its
        // odd-sized HEIF to an even size, so that one is compared with the source instead.
        Sample { name: "wic.heic", against: "source", max: 140, mean: 3.0, windows_gap: Some("the source is BT.709 in a file with an unspecified matrix, read as BT.601 as FFmpeg does; and WIC shifts odd-sized 4:2:0 pictures by a pixel"), linux_gap: Some("the source is BT.709 in a file with an unspecified matrix; libheif, like FFmpeg, reads it as BT.601") },
        Sample { name: "even-wic.heic", against: "ffmpeg", max: 140, mean: 1.5, windows_gap: None, linux_gap: None },
        // Made with libjxl (lossless; "oriented-": EXIF orientation 6, turned clockwise).
        Sample { name: "lossless-alpha.jxl", against: "source", max: 0, mean: 0.0, windows_gap: None, linux_gap: None },
        Sample { name: "oriented-lossless.jxl", against: "source", max: 0, mean: 0.0, windows_gap: None, linux_gap: None },
    ];

    /// The folder with the samples and their references: made here when FFmpeg is there.
    fn samples() -> Option<(PathBuf, Option<tempfile::TempDir>)> {
        let keep = std::env::var_os("CAPTARE_STILL_SAMPLES").map(PathBuf::from);
        let ff = ffmpeg();
        if ff.is_none() && !keep.as_ref().is_some_and(|k| k.join("source.bgra").is_file()) {
            return None;
        }
        let (dir, tmp) = match keep {
            Some(k) => {
                std::fs::create_dir_all(&k).unwrap();
                (k, None)
            }
            None => {
                let t = tempfile::tempdir().unwrap();
                (t.path().to_path_buf(), Some(t))
            }
        };
        if let Some(ff) = ff {
            make(&ff, &dir);
        }
        // JPEG XL samples come from libjxl's own encoder (FFmpeg here has none, and WIC's
        // won't start outside an app package); the Windows run then reads them too.
        #[cfg(target_os = "linux")]
        if let Err(e) = jxl_samples(&dir) {
            eprintln!("no libjxl samples: {e:#}");
        }
        Some((dir, tmp))
    }

    fn make(ff: &Path, dir: &Path) {
        let src = dir.join("source.bgra");
        std::fs::write(&src, source(false)).unwrap();
        let src_a = dir.join("source-alpha.bgra");
        std::fs::write(&src_a, source(true)).unwrap();
        let size = format!("{W}x{H}");
        let enc = |input: &Path, out: &str, args: &[&str], pre: &[&str]| {
            let mut c = Command::new(ff);
            c.args(["-hide_banner", "-loglevel", "error", "-y", "-f", "rawvideo", "-pix_fmt", "bgra", "-s", &size]).args(pre).arg("-i").arg(input).args(args).arg(dir.join(out));
            run(&mut c);
        };
        // Tagged as libavif and phones tag their pictures: sRGB primaries and transfer.
        let aom = ["-c:v", "libaom-av1", "-still-picture", "1", "-crf", "12"];
        let srgb = ["-vf", "setparams=color_primaries=bt709:color_trc=iec61966-2-1"];
        enc(&src, "yuv420.avif", &[&srgb[..], &aom[..], &["-pix_fmt", "yuv420p", "-color_range", "pc", "-colorspace", "smpte170m"]].concat(), &[]);
        enc(&src, "yuv444-10bit.avif", &[&srgb[..], &aom[..], &["-pix_fmt", "yuv444p10le", "-color_range", "tv", "-colorspace", "smpte170m"]].concat(), &[]);
        enc(&src, "even-yuv420.avif", &[&["-vf", "setparams=color_primaries=bt709:color_trc=iec61966-2-1,crop=96:60:0:0"][..], &aom[..], &["-pix_fmt", "yuv420p", "-color_range", "pc", "-colorspace", "smpte170m"]].concat(), &[]);
        enc(&src, "even-yuv420-tv.avif", &[&["-vf", "setparams=color_primaries=bt709:color_trc=iec61966-2-1,crop=96:60:0:0"][..], &aom[..], &["-pix_fmt", "yuv420p", "-color_range", "tv", "-colorspace", "smpte170m"]].concat(), &[]);
        enc(&src, "even-yuv444.avif", &[&["-vf", "setparams=color_primaries=bt709:color_trc=iec61966-2-1,crop=96:60:0:0"][..], &aom[..], &["-pix_fmt", "yuv444p", "-color_range", "pc", "-colorspace", "smpte170m"]].concat(), &[]);
        enc(&src, "even-bt709.avif", &[&["-vf", "setparams=color_primaries=bt709:color_trc=iec61966-2-1,crop=96:60:0:0"][..], &aom[..], &["-pix_fmt", "yuv420p", "-color_range", "pc", "-colorspace", "bt709"]].concat(), &[]);
        enc(&src, "even-identity.avif", &[&["-vf", "setparams=color_primaries=bt709:color_trc=iec61966-2-1,crop=96:60:0:0"][..], &aom[..], &["-pix_fmt", "gbrp"]].concat(), &[]);
        enc(&src, "even-bt709-10bit.avif", &[&["-vf", "setparams=color_primaries=bt709:color_trc=iec61966-2-1,crop=96:60:0:0"][..], &aom[..], &["-pix_fmt", "yuv444p10le", "-color_range", "tv", "-colorspace", "bt709"]].concat(), &[]);
        enc(&src, "bt709.avif", &[&srgb[..], &aom[..], &["-pix_fmt", "yuv420p", "-color_range", "pc", "-colorspace", "bt709"]].concat(), &[]);
        enc(&src_a, "alpha.avif", &[&["-filter_complex", "[0:v]setparams=color_primaries=bt709:color_trc=iec61966-2-1:colorspace=smpte170m:range=pc,format=yuv420p[c];[0:v]alphaextract,setparams=colorspace=smpte170m:range=pc,format=gray[a]", "-map", "[c]", "-map", "[a]"][..], &aom[..]].concat(), &[]);
        enc(&src, "rgb-lossless.jp2", &["-c:v", "jpeg2000", "-pix_fmt", "rgb24", "-pred", "dwt53"], &[]);
        enc(&src_a, "rgba-lossless.jp2", &["-c:v", "jpeg2000", "-pix_fmt", "rgba", "-pred", "dwt53"], &[]);
        enc(&src, "yuv420.jp2", &["-c:v", "jpeg2000", "-pix_fmt", "yuv420p"], &[]);
        // A rotated AVIF: FFmpeg's muxer writes no `irot`, so one is put in by hand.
        if let Ok(plain) = std::fs::read(dir.join("yuv420.avif"))
            && let Some(rotated) = with_irot(&plain, 1)
        {
            std::fs::write(dir.join("rotated.avif"), rotated).unwrap();
        }
        #[cfg(windows)]
        {
            let heif = windows::Win32::Graphics::Imaging::GUID_ContainerFormatHeif;
            for (prefix, (w, h)) in [("", (W, H)), ("even-", (W - 1, H - 1))] {
                let px = crop(&source(false), w, h);
                if let Err(e) = wic_encode(heif, &px, w, h, &dir.join(format!("{prefix}wic.heic"))) {
                    eprintln!("no HEIC sample: WIC can't write HEIF here ({e:#})");
                }
            }
        }
        // FFmpeg's decodes, kept beside each sample as `<name>.ref` (stream 0, upright).
        for s in SAMPLES.iter().filter(|s| s.against == "ffmpeg") {
            let file = dir.join(s.name);
            if !file.is_file() {
                continue;
            }
            let alpha = (s.name == "alpha.avif").then_some(1);
            if let Some(px) = ffmpeg_decode(ff, &file, alpha, true) {
                std::fs::write(dir.join(format!("{}.ref", s.name)), px).unwrap();
            }
        }
        for f in std::fs::read_dir(dir).unwrap().flatten() {
            let n = f.file_name().to_string_lossy().into_owned();
            if n.contains(".ffmpeg.") {
                let _ = std::fs::remove_file(f.path());
            }
        }
    }

    /// `avif` with an `irot` property (`turns` x 90 degrees anticlockwise) on its primary item.
    fn with_irot(avif: &[u8], turns: u8) -> Option<Vec<u8>> {
        let be32 = |d: &[u8], o: usize| d.get(o..o + 4).map(|b| u32::from_be_bytes(b.try_into().unwrap()) as usize);
        // Top-level boxes: ftyp, meta, mdat (FFmpeg's order).
        let mut top = Vec::new();
        let mut o = 0;
        while o + 8 <= avif.len() {
            let s = be32(avif, o)?;
            top.push((o, s, &avif[o + 4..o + 8]));
            o += s.max(8);
        }
        let &(meta, meta_len, _) = top.iter().find(|b| b.2 == b"meta")?;
        let mdat = top.iter().find(|b| b.2 == b"mdat")?.0;
        if mdat < meta {
            return None;
        }
        let children = |from: usize, to: usize| {
            let mut v = Vec::new();
            let mut o = from;
            while o + 8 <= to {
                let s = be32(avif, o).unwrap_or(0);
                if s < 8 {
                    break;
                }
                v.push((o, s, avif[o + 4..o + 8].to_vec()));
                o += s;
            }
            v
        };
        let in_meta = children(meta + 12, meta + meta_len);
        let &(iprp, iprp_len, _) = &in_meta.iter().find(|b| b.2 == b"iprp")?.clone();
        let iloc = in_meta.iter().find(|b| b.2 == b"iloc")?.0;
        let in_iprp = children(iprp + 8, iprp + iprp_len);
        let &(ipco, ipco_len, _) = &in_iprp.iter().find(|b| b.2 == b"ipco")?.clone();
        let &(ipma, _, _) = &in_iprp.iter().find(|b| b.2 == b"ipma")?.clone();
        let props = children(ipco + 8, ipco + ipco_len).len();
        // ipma: version 0, flags 0 (7-bit indices), one entry: item id u16, count u8, indices.
        if avif[ipma + 8] != 0 || avif[ipma + 11] & 1 != 0 || be32(avif, ipma + 12)? != 1 {
            return None;
        }
        let count_at = ipma + 18;
        let mut out = avif.to_vec();
        // Inserted bytes: the irot box at the end of ipco, one index at the end of ipma.
        let irot = [0, 0, 0, 9, b'i', b'r', b'o', b't', turns & 3];
        let index = 0x80 | (props as u8 + 1); // essential
        let ipma_end = ipma + be32(avif, ipma)?;
        out.insert(ipma_end, index);
        out[count_at] += 1;
        out.splice(ipco + ipco_len..ipco + ipco_len, irot);
        let grow = |out: &mut Vec<u8>, at: usize, by: usize| {
            let v = be32(out, at).unwrap() + by;
            out[at..at + 4].copy_from_slice(&(v as u32).to_be_bytes());
        };
        // ipma itself now starts 9 bytes later, behind the irot box.
        grow(&mut out, ipma + 9, 1);
        grow(&mut out, ipco, 9);
        grow(&mut out, iprp, 10);
        grow(&mut out, meta, 10);
        // iloc offsets point into mdat, which moved by 10 bytes (iloc comes before iprp).
        if iloc > iprp {
            return None;
        }
        let v = out[iloc + 8];
        let (off_size, len_size, base_size) = ((out[iloc + 12] >> 4) as usize, (out[iloc + 12] & 15) as usize, (out[iloc + 13] >> 4) as usize);
        let index_size = if v >= 1 { (out[iloc + 13] & 15) as usize } else { 0 };
        let mut p = iloc + 14;
        let items = if v < 2 { u16::from_be_bytes([out[p], out[p + 1]]) as usize } else { be32(&out, p)? };
        p += if v < 2 { 2 } else { 4 };
        let bump = |out: &mut Vec<u8>, at: usize, size: usize| match size {
            4 => grow(out, at, 10),
            8 => {
                let v = u64::from_be_bytes(out[at..at + 8].try_into().unwrap()) + 10;
                out[at..at + 8].copy_from_slice(&v.to_be_bytes());
            }
            _ => {}
        };
        for _ in 0..items {
            p += if v < 2 { 2 } else { 4 };
            let construction = if v >= 1 { (u16::from_be_bytes([out[p], out[p + 1]]) & 15) as u8 } else { 0 };
            if v >= 1 {
                p += 2;
            }
            p += 2; // data_reference_index
            if construction == 0 {
                bump(&mut out, p, base_size);
            }
            let base = base_size;
            p += base;
            let extents = u16::from_be_bytes([out[p], out[p + 1]]) as usize;
            p += 2;
            for _ in 0..extents {
                p += index_size;
                if construction == 0 && base == 0 {
                    bump(&mut out, p, off_size);
                }
                p += off_size + len_size;
            }
        }
        Some(out)
    }

    /// The top left `w`x`h` of a BGRA picture `W` wide.
    fn crop(px: &[u8], w: u32, h: u32) -> Vec<u8> {
        px.as_chunks::<{ W as usize * 4 }>().0.iter().take(h as usize).flat_map(|row| &row[..w as usize * 4]).copied().collect()
    }

    /// Rotate a BGRA picture 90 degrees anticlockwise (what `irot` 1 asks for).
    fn rotate_ccw(px: &[u8], w: u32, h: u32) -> Vec<u8> {
        let mut out = vec![0u8; px.len()];
        // Output is h wide, w high: out(x, y) = in(w - 1 - y, x).
        for y in 0..w {
            for x in 0..h {
                let i = ((x * w + (w - 1 - y)) * 4) as usize;
                let o = ((y * h + x) * 4) as usize;
                out[o..o + 4].copy_from_slice(&px[i..i + 4]);
            }
        }
        out
    }

    /// Rotate a BGRA picture 90 degrees clockwise (EXIF orientation 6).
    fn rotate_cw(px: &[u8], w: u32, h: u32) -> Vec<u8> {
        let mut out = vec![0u8; px.len()];
        // Output is h wide, w high: out(x, y) = in(y, h - 1 - x).
        for y in 0..w {
            for x in 0..h {
                let i = (((h - 1 - x) * w + y) * 4) as usize;
                let o = ((y * h + x) * 4) as usize;
                out[o..o + 4].copy_from_slice(&px[i..i + 4]);
            }
        }
        out
    }

    /// Lossless JPEG XL samples from libjxl's encoder (in the same library as its decoder).
    #[cfg(target_os = "linux")]
    fn jxl_samples(dir: &Path) -> Result<()> {
        use std::ffi::c_int;
        type P = *mut std::ffi::c_void;
        let names = ["libjxl.so.0.11", "libjxl.so.0.10", "libjxl.so.0.9", "libjxl.so.0.8", "libjxl.so.0.7"];
        // SAFETY: loading the system's libjxl.
        let lib = names.iter().find_map(|n| unsafe { libloading::Library::new(n) }.ok()).ok_or_else(|| anyhow::anyhow!("libjxl is not installed"))?;
        // SAFETY: libjxl's documented encoder API; JxlBasicInfo and JxlColorEncoding get
        // buffers larger than they are, filled by libjxl's own initialisers.
        unsafe {
            macro_rules! f {
                ($name:literal: $t:ty) => {
                    *lib.get::<$t>(concat!($name, "\0").as_bytes())?
                };
            }
            let create = f!("JxlEncoderCreate": unsafe extern "C" fn(P) -> P);
            let destroy = f!("JxlEncoderDestroy": unsafe extern "C" fn(P));
            let init_info = f!("JxlEncoderInitBasicInfo": unsafe extern "C" fn(*mut u32));
            let set_info = f!("JxlEncoderSetBasicInfo": unsafe extern "C" fn(P, *const u32) -> c_int);
            let srgb = f!("JxlColorEncodingSetToSRGB": unsafe extern "C" fn(*mut u64, c_int));
            let set_colour = f!("JxlEncoderSetColorEncoding": unsafe extern "C" fn(P, *const u64) -> c_int);
            let settings = f!("JxlEncoderFrameSettingsCreate": unsafe extern "C" fn(P, P) -> P);
            let lossless = f!("JxlEncoderSetFrameLossless": unsafe extern "C" fn(P, c_int) -> c_int);
            #[repr(C)]
            struct JxlPixelFormat {
                num_channels: u32,
                data_type: u32,
                endianness: u32,
                align: usize,
            }
            let add = f!("JxlEncoderAddImageFrame": unsafe extern "C" fn(P, *const JxlPixelFormat, *const u8, usize) -> c_int);
            let close = f!("JxlEncoderCloseInput": unsafe extern "C" fn(P));
            let output = f!("JxlEncoderProcessOutput": unsafe extern "C" fn(P, *mut *mut u8, *mut usize) -> c_int);
            for (name, alpha, orientation) in [("lossless-alpha.jxl", true, 1u32), ("oriented-lossless.jxl", false, 6)] {
                let enc = create(std::ptr::null_mut());
                anyhow::ensure!(!enc.is_null(), "JxlEncoderCreate failed");
                let r = (|| -> Result<Vec<u8>> {
                    let mut info = [0u32; 256];
                    init_info(info.as_mut_ptr());
                    // xsize, ysize, bits_per_sample, uses_original_profile, orientation,
                    // num_color_channels, num_extra_channels, alpha_bits.
                    (info[1], info[2], info[3], info[9], info[12], info[13]) = (W, H, 8, 1, orientation, 3);
                    (info[14], info[15]) = if alpha { (1, 8) } else { (0, 0) };
                    anyhow::ensure!(set_info(enc, info.as_ptr()) == 0, "JxlEncoderSetBasicInfo failed");
                    let mut colour = [0u64; 64];
                    srgb(colour.as_mut_ptr(), 0);
                    anyhow::ensure!(set_colour(enc, colour.as_ptr()) == 0, "JxlEncoderSetColorEncoding failed");
                    let fs = settings(enc, std::ptr::null_mut());
                    anyhow::ensure!(!fs.is_null() && lossless(fs, 1) == 0, "lossless settings failed");
                    // RGBA as libjxl takes it (the source is BGRA).
                    let mut px = source(alpha);
                    for p in px.as_chunks_mut::<4>().0 {
                        p.swap(0, 2);
                    }
                    let (channels, rgb) = if alpha { (4u32, px) } else { (3, px.as_chunks::<4>().0.iter().flat_map(|p| [p[0], p[1], p[2]]).collect()) };
                    // UINT8, native endianness, no row alignment.
                    let format = JxlPixelFormat { num_channels: channels, data_type: 2, endianness: 0, align: 0 };
                    anyhow::ensure!(add(fs, &format, rgb.as_ptr(), rgb.len()) == 0, "JxlEncoderAddImageFrame failed");
                    close(enc);
                    let mut out = vec![0u8; 1 << 16];
                    let mut used = 0;
                    loop {
                        let mut next = out.as_mut_ptr().add(used);
                        let mut avail = out.len() - used;
                        let st = output(enc, &mut next, &mut avail);
                        used = out.len() - avail;
                        match st {
                            0 => break,
                            2 => out.resize(out.len() * 2, 0),
                            _ => anyhow::bail!("JxlEncoderProcessOutput failed"),
                        }
                    }
                    out.truncate(used);
                    Ok(out)
                })();
                destroy(enc);
                std::fs::write(dir.join(name), r?)?;
            }
        }
        Ok(())
    }

    /// Makes the probe pictures `still-probes/` holds (run by hand with CAPTARE_REF_FFMPEG and
    /// CAPTARE_STILL_PROBES set; `--ignored`): 64x64 of one colour, whose Y'CbCr FFmpeg then
    /// reads back for the constants in `wic_colour`.
    #[cfg(windows)]
    #[test]
    #[ignore]
    fn make_probes() {
        let (Some(ff), Some(dir)) = (ffmpeg(), std::env::var_os("CAPTARE_STILL_PROBES").map(PathBuf::from)) else { return };
        std::fs::create_dir_all(&dir).unwrap();
        let (r, g, b) = (230u8, 40u8, 40u8);
        let px: Vec<u8> = (0..64 * 64).flat_map(|_| [b, g, r, 255]).collect();
        let raw = dir.join("probe.bgra");
        std::fs::write(&raw, &px).unwrap();
        let tags = "setparams=color_primaries=bt709:color_trc=iec61966-2-1";
        for (name, fmt, range) in [("av1-8.avif", "yuv444p", "pc"), ("av1-10.avif", "yuv444p10le", "tv")] {
            assert!(run(Command::new(&ff).args(["-hide_banner", "-loglevel", "error", "-y", "-f", "rawvideo", "-pix_fmt", "bgra", "-s", "64x64", "-i"]).arg(&raw).args(["-vf", tags, "-c:v", "libaom-av1", "-still-picture", "1", "-crf", "4", "-pix_fmt", fmt, "-color_range", range, "-colorspace", "smpte170m"]).arg(dir.join(name))));
        }
        wic_encode(windows::Win32::Graphics::Imaging::GUID_ContainerFormatHeif, &px, 64, 64, &dir.join("hevc-unspecified.heic")).unwrap();
        let _ = std::fs::remove_file(&raw);
        for name in ["av1-8.avif", "av1-10.avif", "hevc-unspecified.heic"] {
            let out = dir.join(format!("{name}.yuv"));
            assert!(run(Command::new(&ff).args(["-hide_banner", "-loglevel", "error", "-y", "-i"]).arg(dir.join(name)).args(["-frames:v", "1", "-f", "rawvideo"]).arg(&out)));
            let y = std::fs::read(&out).unwrap();
            let _ = std::fs::remove_file(&out);
            // The planes' first samples (one colour throughout).
            let wide = name.contains("-10");
            let chroma = if name.ends_with(".heic") { 32 * 32 } else { 64 * 64 };
            let s = if wide { 2 } else { 1 };
            let read = |o: usize| if wide { u16::from_le_bytes([y[o], y[o + 1]]) as u32 } else { y[o] as u32 };
            eprintln!("{name}: Y {} Cb {} Cr {} ({} bytes)", read(0), read(64 * 64 * s), read((64 * 64 + chroma) * s), std::fs::metadata(dir.join(name)).unwrap().len());
        }
    }

    #[cfg(windows)]
    fn wic_encode(container: windows::core::GUID, bgra: &[u8], w: u32, h: u32, path: &Path) -> Result<()> {
        use anyhow::Context as _;
        use windows::Win32::Foundation::GENERIC_WRITE;
        use windows::Win32::Graphics::Imaging::*;
        let f = wic::factory()?;
        let _ = std::fs::remove_file(path);
        // SAFETY: WIC calls on objects it made, with buffers of the sizes given.
        let r = unsafe {
            (|| -> Result<()> {
                let stream = f.CreateStream()?;
                stream.InitializeFromFilename(&windows::core::HSTRING::from(path.as_os_str()), GENERIC_WRITE.0)?;
                let enc = f.CreateEncoder(&container, std::ptr::null()).context("no encoder")?;
                enc.Initialize(&stream, WICBitmapEncoderNoCache).context("encoder start")?;
                let mut frame = None;
                let mut bag = None;
                enc.CreateNewFrame(&mut frame, &mut bag).context("new frame")?;
                let frame = frame.context("no frame")?;
                frame.Initialize(bag.as_ref()).context("frame start")?;
                frame.SetSize(w, h)?;
                let mut format = GUID_WICPixelFormat32bppBGRA;
                frame.SetPixelFormat(&mut format).context("pixel format")?;
                let bitmap = f.CreateBitmapFromMemory(w, h, &GUID_WICPixelFormat32bppBGRA, w * 4, bgra)?;
                frame.WriteSource(&bitmap, std::ptr::null()).context("pixels")?;
                frame.Commit().context("frame commit")?;
                enc.Commit().context("commit")?;
                Ok(())
            })()
        };
        if r.is_err() {
            let _ = std::fs::remove_file(path);
        }
        r
    }

    fn diff(a: &[u8], b: &[u8]) -> (u8, f64) {
        let max = a.iter().zip(b).map(|(x, y)| x.abs_diff(*y)).max().unwrap_or(0);
        let mean = a.iter().zip(b).map(|(x, y)| x.abs_diff(*y) as f64).sum::<f64>() / a.len().max(1) as f64;
        (max, mean)
    }

    /// "Not installed here" errors: the test notes them instead of failing.
    fn unavailable(e: &anyhow::Error) -> bool {
        let s = format!("{e:#}");
        s.contains(" need ") || s.contains("Windows can't read") || s.contains("Windows has no decoder")
    }

    /// One test for everything made from the samples, so they are made once.
    #[test]
    fn samples_decode_like_ffmpeg_and_bad_ones_are_refused() {
        let Some((dir, _tmp)) = samples() else {
            eprintln!("skipped: set CAPTARE_REF_FFMPEG (or CAPTARE_STILL_SAMPLES to a folder of samples)");
            return;
        };
        compare(&dir);
        refuse(&dir);
    }

    fn compare(dir: &Path) {
        let src = std::fs::read(dir.join("source.bgra")).unwrap();
        let src_a = std::fs::read(dir.join("source-alpha.bgra")).unwrap();
        let mut failed = Vec::new();
        eprintln!("{:<20} {:<9} {:>9} {:>4} {:>6}  note", "sample", "against", "size", "max", "mean");
        for s in SAMPLES {
            let file = dir.join(s.name);
            if !file.is_file() {
                eprintln!("{:<20} no sample (it couldn't be made here)", s.name);
                continue;
            }
            let (sw, sh) = if s.name.starts_with("even-") { (W - 1, H - 1) } else { (W, H) };
            let reference = match s.against {
                "ffmpeg" => match std::fs::read(dir.join(format!("{}.ref", s.name))) {
                    Ok(r) => r,
                    Err(_) => {
                        eprintln!("{:<20} no FFmpeg decode to compare with", s.name);
                        continue;
                    }
                },
                _ => {
                    let px = crop(if s.name.contains("alpha") { &src_a } else { &src }, sw, sh);
                    if s.name.starts_with("oriented-") { rotate_cw(&px, sw, sh) } else { px }
                }
            };
            match decode(&file, 1 << 24) {
                Ok((w, h, px)) => {
                    // Kept for comparing one system's decode with another's.
                    if std::env::var_os("CAPTARE_STILL_SAMPLES").is_some() {
                        let _ = std::fs::write(dir.join(format!("{}.{}.bgra", s.name, std::env::consts::OS)), &px);
                    }
                    let (ew, eh) = if s.name.starts_with("rotated") || s.name.starts_with("oriented-") { (sh, sw) } else { (sw, sh) };
                    if (w, h) != (ew, eh) || px.len() != reference.len() {
                        eprintln!("{:<20} {:<9} {:>9} size differs from {ew}x{eh} (or the reference's {} bytes)", s.name, s.against, format!("{w}x{h}"), reference.len());
                        failed.push(s.name);
                        continue;
                    }
                    let (max, mean) = diff(&px, &reference);
                    let gap = if cfg!(windows) { s.windows_gap } else { s.linux_gap };
                    let ok = max <= s.max && mean <= s.mean;
                    let per: Vec<String> = (0..4).map(|c| {
                        let (a, b): (Vec<u8>, Vec<u8>) = px.iter().zip(&reference).skip(c).step_by(4).map(|(a, b)| (*a, *b)).unzip();
                        let (m, n) = diff(&a, &b);
                        format!("{}{m}/{n:.2}", ["B", "G", "R", "A"][c])
                    }).collect();
                    eprintln!("{:<20} {:<9} {:>9} {:>4} {:>6.3}  {} ({})", s.name, s.against, format!("{w}x{h}"), max, mean, if ok { "ok" } else { gap.unwrap_or("TOO DIFFERENT") }, per.join(" "));
                    if !ok && gap.is_none() {
                        failed.push(s.name);
                    }
                }
                Err(e) if unavailable(&e) => eprintln!("{:<20} not decodable here: {e:#}", s.name),
                Err(e) => {
                    eprintln!("{:<20} FAILED: {e:#}", s.name);
                    failed.push(s.name);
                }
            }
        }
        // The rotated AVIF must be the plain one turned, not just the same size.
        if let (Ok(plain), Ok(turned)) = (decode(&dir.join("yuv420.avif"), 1 << 24), decode(&dir.join("rotated.avif"), 1 << 24)) {
            assert_eq!(rotate_ccw(&plain.2, plain.0, plain.1), turned.2, "irot is applied once, anticlockwise");
        }
        assert!(failed.is_empty(), "decoded differently: {failed:?}");
    }

    fn refuse(dir: &Path) {
        let scratch = tempfile::tempdir().unwrap();
        for s in SAMPLES {
            let file = dir.join(s.name);
            let Ok(data) = std::fs::read(&file) else { continue };
            match decode(&file, 1000) {
                Err(e) if unavailable(&e) => continue,
                Err(e) => assert!(format!("{e:#}").contains("too large"), "{}: {e:#}", s.name),
                Ok(_) => panic!("{}: a picture over the limit was decoded", s.name),
            }
            // Cut off, and with the middle overwritten.
            let cut = scratch.path().join(format!("cut-{}", s.name));
            std::fs::write(&cut, &data[..data.len() / 2]).unwrap();
            let mut bad = data.clone();
            let (mid, n) = (bad.len() / 3, bad.len() / 3);
            for (i, b) in bad[mid..].iter_mut().enumerate().take(n) {
                *b = (i as u8).wrapping_mul(73) ^ 0x5a;
            }
            let broken = scratch.path().join(format!("broken-{}", s.name));
            std::fs::write(&broken, &bad).unwrap();
            for f in [&cut, &broken] {
                match decode(f, 1 << 24) {
                    Err(e) => eprintln!("{}: refused: {e:#}", f.file_name().unwrap().to_string_lossy()),
                    // Some decoders show what they could read of a damaged picture.
                    Ok((w, h, px)) => {
                        assert_eq!(px.len(), w as usize * h as usize * 4);
                        eprintln!("{}: decoded what could be read ({w}x{h})", f.file_name().unwrap().to_string_lossy());
                    }
                }
            }
        }
        let junk = scratch.path().join("junk.avif");
        std::fs::write(&junk, b"\0\0\0\x18ftypavif\0\0\0\0garbage!").unwrap();
        assert!(decode(&junk, 1 << 24).is_err());
        let empty = scratch.path().join("empty.jxl");
        std::fs::write(&empty, b"").unwrap();
        assert!(decode(&empty, 1 << 24).is_err());
    }

    /// WIC's orientation (here from a JPEG's EXIF, which WIC reports the same way as HEIF's)
    /// turns the picture as FFmpeg's autorotate would.
    #[cfg(windows)]
    #[test]
    fn exif_orientation_is_applied() {
        let Some(ff) = ffmpeg() else {
            eprintln!("skipped: set CAPTARE_REF_FFMPEG");
            return;
        };
        let t = tempfile::tempdir().unwrap();
        let src = t.path().join("source.bgra");
        std::fs::write(&src, source(false)).unwrap();
        let jpg = t.path().join("plain.jpg");
        assert!(run(Command::new(&ff).args(["-hide_banner", "-loglevel", "error", "-y", "-f", "rawvideo", "-pix_fmt", "bgra", "-s", &format!("{W}x{H}"), "-i"]).arg(&src).args(["-q:v", "2"]).arg(&jpg)));
        let plain = std::fs::read(&jpg).unwrap();
        let (_, _, upright) = decode(&jpg, 1 << 24).unwrap();
        for o in 1u8..=8 {
            // An APP1 Exif segment with one IFD entry: Orientation (0x0112), SHORT, `o`.
            let mut app1 = b"Exif\0\0II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0".to_vec();
            app1.extend_from_slice(&[o, 0, 0, 0, 0, 0, 0, 0]);
            let mut file = plain[..2].to_vec();
            file.extend_from_slice(&[0xff, 0xe1]);
            file.extend_from_slice(&((app1.len() + 2) as u16).to_be_bytes());
            file.extend_from_slice(&app1);
            file.extend_from_slice(&plain[2..]);
            let p = t.path().join(format!("o{o}.jpg"));
            std::fs::write(&p, &file).unwrap();
            let (w, h, px) = decode(&p, 1 << 24).unwrap();
            // What each orientation must look like, from the upright decode.
            let at = |x: u32, y: u32| -> [u8; 4] {
                let (sx, sy) = match o {
                    2 => (W - 1 - x, y),
                    3 => (W - 1 - x, H - 1 - y),
                    4 => (x, H - 1 - y),
                    5 => (y, x),
                    6 => (y, H - 1 - x),
                    7 => (W - 1 - y, H - 1 - x),
                    8 => (W - 1 - y, x),
                    _ => (x, y),
                };
                let i = ((sy * W + sx) * 4) as usize;
                upright[i..i + 4].try_into().unwrap()
            };
            let (ew, eh) = if o >= 5 { (H, W) } else { (W, H) };
            assert_eq!((w, h), (ew, eh), "orientation {o}");
            let mut want = Vec::new();
            for y in 0..h {
                for x in 0..w {
                    want.extend_from_slice(&at(x, y));
                }
            }
            let (max, mean) = diff(&px, &want);
            eprintln!("orientation {o}: {w}x{h}, max {max}, mean {mean:.3}");
            assert!(mean < 1.0, "orientation {o}: mean difference {mean}");
        }
    }
}
