//! Comparisons with the reference ffmpeg on identical raw input.

use super::*;
use crate::filter::reftool::{self, RefFfmpeg};

fn fmt_name(f: PixelFormat) -> &'static str {
    match f {
        PixelFormat::Bgra => "bgra",
        PixelFormat::Yuv420p => "yuv420p",
        PixelFormat::Nv12 => "nv12",
        PixelFormat::Yuv444p => "yuv444p",
        PixelFormat::Yuv { h: 1, v: 1, depth: 10 } => "yuv420p10le",
        PixelFormat::Yuv { h: 1, v: 1, depth: 12 } => "yuv420p12le",
        PixelFormat::Yuv { h: 0, v: 0, depth: 10 } => "yuv444p10le",
        PixelFormat::Yuv { h: 1, v: 0, depth: 8 } => "yuv422p",
        PixelFormat::Yuv { h: 1, v: 0, depth: 10 } => "yuv422p10le",
        PixelFormat::Yuv { h: 0, v: 1, depth: 8 } => "yuv440p",
        PixelFormat::Gray { depth: 8 } => "gray",
        PixelFormat::Gray { depth: 10 } => "gray10le",
        f => panic!("{f:?}"),
    }
}

/// A tightly packed frame from raw bytes in ffmpeg's rawvideo layout.
fn frame_from_raw(f: PixelFormat, w: u32, h: u32, raw: &[u8]) -> VideoFrame {
    let mut fr = alloc_frame(f, w, h, 0);
    let mut o = 0;
    for p in fr.planes.iter_mut() {
        let n = p.len();
        p.copy_from_slice(&raw[o..o + n]);
        o += n;
    }
    assert_eq!(o, raw.len(), "raw size for {f:?} {w}x{h}");
    fr
}

fn raw_of(fr: &VideoFrame) -> Vec<u8> {
    fr.planes.concat()
}

/// A source picture from one of ffmpeg's test sources, converted by ffmpeg to `f`.
fn source(ff: &RefFfmpeg, src: &str, f: PixelFormat, w: u32, h: u32) -> VideoFrame {
    // Some sources round odd sizes down: make an even picture and crop it.
    let lavfi = format!("{src}=s={}x{}", w + (w & 1), h + (h & 1));
    let crop = format!("format={},crop={w}:{h}:0:0:exact=1", fmt_name(f));
    let raw = ff.run(&["-f", "lavfi", "-i", &lavfi, "-frames:v", "1", "-vf", &crop, "-f", "rawvideo", "-pix_fmt", fmt_name(f), "-"]);
    let mut fr = frame_from_raw(f, w, h, &raw);
    if f == PixelFormat::Bgra {
        // Give alpha some structure so the alpha path is exercised.
        for y in 0..h as usize {
            for x in 0..w as usize {
                fr.planes[0][(y * w as usize + x) * 4 + 3] = ((x * 7 + y * 3) & 255) as u8 | 0x10;
            }
        }
    }
    fr
}

struct Diff {
    max: u8,
    hist: [usize; 4],
    total: usize,
}

fn diff(a: &[u8], b: &[u8]) -> Diff {
    assert_eq!(a.len(), b.len(), "output sizes differ");
    let mut d = Diff { max: 0, hist: [0; 4], total: a.len() };
    for (&x, &y) in a.iter().zip(b) {
        let e = x.abs_diff(y);
        d.max = d.max.max(e);
        d.hist[(e as usize).min(3)] += 1;
    }
    d
}

/// Runs ffmpeg with `vf` on `src` and returns its raw output in `dst_fmt`.
fn ffmpeg_out(ff: &RefFfmpeg, src: &VideoFrame, vf: Option<&str>, dst_fmt: PixelFormat) -> Vec<u8> {
    let input = ff.file("in.raw", &raw_of(src));
    let size = format!("{}x{}", src.width, src.height);
    let mut args = vec!["-f", "rawvideo", "-pix_fmt", fmt_name(src.format), "-s", &size, "-i", &input];
    if let Some(vf) = vf {
        args.extend(["-vf", vf]);
    }
    args.extend(["-f", "rawvideo", "-pix_fmt", fmt_name(dst_fmt), "-"]);
    ff.run(&args)
}

/// Compares one conversion; returns the difference summary line.
#[allow(clippy::too_many_arguments)]
fn check(
    ff: &RefFfmpeg,
    src: &VideoFrame,
    dst_w: u32,
    dst_h: u32,
    dst_fmt: PixelFormat,
    filter: Filter,
    opts: ScaleOptions,
    vf: Option<&str>,
    max_allowed: u8,
) -> String {
    let theirs = ffmpeg_out(ff, src, vf, dst_fmt);
    let sc = Scaler::with_options(src.width, src.height, src.format, dst_w, dst_h, dst_fmt, filter, opts).unwrap();
    let ours = sc.run(src).unwrap();
    let d = diff(&raw_of(&ours), &theirs);
    let line = format!(
        "{:?} {}x{} -> {:?} {}x{} {:?} [{}]: max diff {}, histogram 0:{} 1:{} 2:{} >2:{} of {}",
        src.format,
        src.width,
        src.height,
        dst_fmt,
        dst_w,
        dst_h,
        filter,
        vf.unwrap_or("-pix_fmt only"),
        d.max,
        d.hist[0],
        d.hist[1],
        d.hist[2],
        d.hist[3],
        d.total
    );
    eprintln!("{line}");
    assert!(d.max <= max_allowed, "{line}");
    line
}

#[test]
fn filter_banks_are_sane() {
    for (s, d) in [(1920, 320), (320, 1920), (97, 54), (1080, 1080), (100, 99)] {
        for f in [Filter::Bicubic, Filter::Lanczos, Filter::Bilinear, Filter::Point] {
            let inc = (((s as i64) << 16) + (d as i64 >> 1)) / d as i64;
            let b = init::init_filter(inc, s, d, 4, 1 << 14, f, 128, 128).unwrap();
            for i in 0..d as usize {
                let sum: i32 = b.taps(i).iter().map(|&c| c as i32).sum();
                assert_eq!(sum, 1 << 14, "{f:?} {s}->{d} row {i}");
                assert!(b.pos[i] >= 0 && (b.pos[i] as usize) < s as usize);
            }
        }
    }
}

#[test]
fn sizes_follow_vf_scale() {
    assert_eq!(scaled_size(1920, 1080, 320, -2), (320, 180));
    assert_eq!(scaled_size(1366, 768, 320, -2), (320, 180));
    assert_eq!(scaled_size(173, 97, 320, -2), (320, 180));
    assert_eq!(scaled_size(1000, 333, 320, -2), (320, 106));
    assert_eq!(scaled_size(1000, 333, 320, -1), (320, 107));
    assert_eq!(scaled_size(1920, 1080, -2, 720), (1280, 720));
    assert_eq!(even_size(173, 97), (172, 96));
}

#[test]
fn filter_bgra_to_yuv_unscaled() {
    let Some(ff) = reftool::ffmpeg() else { return };
    for (src, w, h) in [("testsrc2", 173, 97), ("mandelbrot", 1920, 1080), ("smptebars", 3840, 2160), ("testsrc2", 1280, 721)] {
        let s = source(&ff, src, PixelFormat::Bgra, w, h);
        for dst in [PixelFormat::Yuv420p, PixelFormat::Nv12, PixelFormat::Yuv444p] {
            check(&ff, &s, w, h, dst, Filter::Bicubic, ScaleOptions::default(), None, 0);
        }
    }
}

#[test]
fn filter_bgra_scaled() {
    let Some(ff) = reftool::ffmpeg() else { return };
    let s = source(&ff, "testsrc2", PixelFormat::Bgra, 1920, 1080);
    check(&ff, &s, 320, 180, PixelFormat::Bgra, Filter::Bicubic, ScaleOptions::default(), Some("scale=320:-2:flags=bicubic"), 0);
    check(&ff, &s, 1280, 720, PixelFormat::Bgra, Filter::Lanczos, ScaleOptions::default(), Some("scale=1280:-2:flags=lanczos"), 0);
    check(&ff, &s, 640, 360, PixelFormat::Bgra, Filter::Bilinear, ScaleOptions::default(), Some("scale=640:360:flags=bilinear"), 0);
    check(&ff, &s, 333, 187, PixelFormat::Bgra, Filter::Point, ScaleOptions::default(), Some("scale=333:187:flags=neighbor"), 0);
    check(&ff, &s, 1280, 720, PixelFormat::Yuv420p, Filter::Lanczos, ScaleOptions::default(), Some("scale=1280:-2:flags=lanczos"), 0);
    check(&ff, &s, 320, 180, PixelFormat::Yuv420p, Filter::Bicubic, ScaleOptions::default(), Some("scale=320:-2:flags=bicubic"), 0);
    let s = source(&ff, "mandelbrot", PixelFormat::Bgra, 173, 97);
    check(&ff, &s, 320, 180, PixelFormat::Bgra, Filter::Bicubic, ScaleOptions::default(), Some("scale=320:-2:flags=bicubic"), 0);
    check(&ff, &s, 172, 96, PixelFormat::Yuv420p, Filter::Bicubic, ScaleOptions::default(), Some("scale=trunc(iw/2)*2:trunc(ih/2)*2"), 0);
    check(&ff, &s, 61, 33, PixelFormat::Bgra, Filter::Bicubic, ScaleOptions::default(), Some("scale=61:33"), 0);
    let s = source(&ff, "smptebars", PixelFormat::Bgra, 3840, 2160);
    check(&ff, &s, 1920, 1080, PixelFormat::Yuv420p, Filter::Bicubic, ScaleOptions::default(), Some("scale=1920:-2"), 0);
}

#[test]
fn filter_yuv_sources() {
    let Some(ff) = reftool::ffmpeg() else { return };
    for (src, w, h) in [("testsrc2", 1920, 1080), ("mandelbrot", 174, 98)] {
        for sf in [PixelFormat::Yuv420p, PixelFormat::Nv12, PixelFormat::Yuv444p] {
            let s = source(&ff, src, sf, w, h);
            let opt = ScaleOptions::default();
            check(&ff, &s, 320, 180, PixelFormat::Bgra, Filter::Bicubic, opt, Some("scale=320:-2:flags=bicubic"), 0);
            check(&ff, &s, 640, 362, PixelFormat::Yuv420p, Filter::Lanczos, opt, Some("scale=640:362:flags=lanczos"), 0);
            check(&ff, &s, 321, 181, PixelFormat::Bgra, Filter::Bicubic, opt, Some("scale=321:181:flags=bicubic"), 0);
            check(&ff, &s, 2560, 1440, PixelFormat::Bgra, Filter::Bicubic, opt, Some("scale=2560:1440:flags=bicubic"), 0);
            if w < 1000 {
                // Large ratios need swscale's cascaded contexts, which are not ported.
                check(&ff, &s, 6, 4, PixelFormat::Bgra, Filter::Bicubic, opt, Some("scale=6:4:flags=bicubic"), 0);
            }
        }
    }
    // Decoder-style chroma siting and matrix.
    let s = source(&ff, "testsrc2", PixelFormat::Yuv420p, 1280, 720);
    let opt = ScaleOptions { src_chroma_loc: ChromaLoc::Left, ..Default::default() };
    check(&ff, &s, 320, 180, PixelFormat::Bgra, Filter::Bicubic, opt, Some("setparams=chroma_location=left,scale=320:-2"), 0);
    let opt = ScaleOptions { matrix: ColorMatrix::Bt709, ..Default::default() };
    check(&ff, &s, 320, 180, PixelFormat::Bgra, Filter::Bicubic, opt, Some("setparams=colorspace=bt709,scale=320:-2"), 0);
    let opt = ScaleOptions { src_full_range: true, ..Default::default() };
    check(&ff, &s, 320, 180, PixelFormat::Bgra, Filter::Bicubic, opt, Some("setparams=range=pc,scale=320:-2"), 0);
}

#[test]
fn filter_unscaled_repacks() {
    let Some(ff) = reftool::ffmpeg() else { return };
    let s = source(&ff, "testsrc2", PixelFormat::Yuv420p, 174, 98);
    check(&ff, &s, 174, 98, PixelFormat::Nv12, Filter::Bicubic, ScaleOptions::default(), None, 0);
    check(&ff, &s, 174, 98, PixelFormat::Bgra, Filter::Bicubic, ScaleOptions::default(), None, 0);
    for (w, h) in [(1920, 1080), (173, 98), (14, 8), (17, 6)] {
        let s = source(&ff, "testsrc2", PixelFormat::Yuv420p, w, h);
        check(&ff, &s, w, h, PixelFormat::Bgra, Filter::Bicubic, ScaleOptions::default(), None, 0);
        let opt = ScaleOptions { matrix: ColorMatrix::Bt709, src_full_range: true, ..Default::default() };
        check(&ff, &s, w, h, PixelFormat::Bgra, Filter::Bicubic, opt, Some("setparams=colorspace=bt709:range=pc"), 0);
    }
    for (w, h) in [(1920, 1080), (173, 98), (14, 8), (17, 6)] {
        let s = source(&ff, "testsrc2", PixelFormat::yuv(1, 0, 8), w, h);
        check(&ff, &s, w, h, PixelFormat::Bgra, Filter::Bicubic, ScaleOptions::default(), None, 0);
    }
    let s = source(&ff, "testsrc2", PixelFormat::Yuv420p, 174, 97);
    check(&ff, &s, 174, 97, PixelFormat::Bgra, Filter::Bicubic, ScaleOptions::default(), None, 0);
    let s = source(&ff, "testsrc2", PixelFormat::Yuv444p, 174, 98);
    check(&ff, &s, 174, 98, PixelFormat::Bgra, Filter::Bicubic, ScaleOptions::default(), None, 0);
    let s = source(&ff, "testsrc2", PixelFormat::Nv12, 174, 98);
    check(&ff, &s, 174, 98, PixelFormat::Yuv420p, Filter::Bicubic, ScaleOptions::default(), None, 0);
    check(&ff, &s, 174, 98, PixelFormat::Bgra, Filter::Bicubic, ScaleOptions::default(), None, 0);
}

/// The layouts only decoders give: 10 and 12 bits (dithered to 8), 4:4:4, 4:2:2, 4:4:0 and
/// gray, at their own and other sizes, odd ones too.
#[test]
fn filter_decoder_layouts() {
    let Some(ff) = reftool::ffmpeg() else { return };
    let yuv = PixelFormat::yuv;
    for sf in [yuv(1, 1, 10), yuv(1, 1, 12), yuv(0, 0, 10), yuv(1, 0, 8), yuv(1, 0, 10), yuv(0, 1, 8), PixelFormat::Gray { depth: 8 }, PixelFormat::Gray { depth: 10 }, yuv(0, 0, 8)] {
        for (src, w, h) in [("testsrc2", 1280, 720), ("mandelbrot", 173, 97)] {
            let s = source(&ff, src, sf, w, h);
            let opt = ScaleOptions::default();
            check(&ff, &s, w, h, PixelFormat::Bgra, Filter::Bicubic, opt, None, 0);
            check(&ff, &s, w, h, PixelFormat::Yuv420p, Filter::Bicubic, opt, None, 0);
            check(&ff, &s, 320, 180, PixelFormat::Bgra, Filter::Bicubic, opt, Some("scale=320:180:flags=bicubic"), 0);
            check(&ff, &s, 321, 181, PixelFormat::Bgra, Filter::Bicubic, opt, Some("scale=321:181:flags=bicubic"), 0);
            check(&ff, &s, 640, 362, PixelFormat::Yuv420p, Filter::Lanczos, opt, Some("scale=640:362:flags=lanczos"), 0);
            check(&ff, &s, 333, 187, PixelFormat::Yuv420p, Filter::Bicubic, opt, Some("scale=333:187"), 0);
            let left = ScaleOptions { src_chroma_loc: ChromaLoc::Left, matrix: ColorMatrix::Bt709, ..opt };
            check(&ff, &s, 320, 180, PixelFormat::Bgra, Filter::Bicubic, left, Some("setparams=chroma_location=left:colorspace=bt709,scale=320:180"), 0);
            let full = ScaleOptions { src_full_range: true, ..opt };
            check(&ff, &s, 320, 180, PixelFormat::Bgra, Filter::Bicubic, full, Some("setparams=range=pc,scale=320:180"), 0);
        }
    }
    for sf in [yuv(1, 1, 10), yuv(1, 1, 12)] {
        let s = source(&ff, "testsrc2", sf, 1280, 720);
        let both = ScaleOptions { full_to_full: true, ..Default::default() };
        check(&ff, &s, 1280, 720, PixelFormat::Yuv420p, Filter::Bicubic, both, Some("setparams=range=pc,scale=out_range=pc,format=yuv420p"), 0);
        check(&ff, &s, 640, 360, PixelFormat::Yuv420p, Filter::Bicubic, both, Some("setparams=range=pc,scale=640:360:out_range=pc,format=yuv420p"), 0);
    }
}

/// Release-mode timings (`cargo test --release -- --ignored --nocapture filter_speed`).
#[test]
#[ignore]
fn filter_speed() {
    let mk = |w: u32, h: u32| {
        let mut px = vec![0u8; (w * h * 4) as usize];
        for (i, p) in px.iter_mut().enumerate() {
            *p = (i.wrapping_mul(2654435761) >> 13) as u8;
        }
        VideoFrame::bgra(w, h, px, 0)
    };
    let cases: [(PixelFormat, u32, u32, u32, u32, PixelFormat, Filter); 9] = [
        (PixelFormat::Bgra, 1920, 1080, 1920, 1080, PixelFormat::Yuv420p, Filter::Bicubic),
        (PixelFormat::Bgra, 3840, 2160, 3840, 2160, PixelFormat::Yuv420p, Filter::Bicubic),
        (PixelFormat::Bgra, 3840, 2160, 3840, 2160, PixelFormat::Nv12, Filter::Bicubic),
        (PixelFormat::Bgra, 1920, 1080, 320, 180, PixelFormat::Bgra, Filter::Bicubic),
        (PixelFormat::Bgra, 1920, 1080, 1280, 720, PixelFormat::Bgra, Filter::Lanczos),
        (PixelFormat::Yuv420p, 1920, 1080, 1280, 720, PixelFormat::Bgra, Filter::Bicubic),
        (PixelFormat::Yuv420p, 1920, 1080, 1920, 1080, PixelFormat::Bgra, Filter::Bicubic),
        (PixelFormat::Yuv420p, 1920, 1080, 1280, 720, PixelFormat::Yuv420p, Filter::Lanczos),
        (PixelFormat::Yuv420p, 3840, 2160, 320, 180, PixelFormat::Bgra, Filter::Bicubic),
    ];
    for (sf, sw, sh, dw, dh, df, f) in cases {
        let bgra = mk(sw, sh);
        let src = if sf == PixelFormat::Bgra {
            bgra
        } else {
            Scaler::new(sw, sh, PixelFormat::Bgra, sw, sh, sf, Filter::Bicubic).unwrap().run(&bgra).unwrap()
        };
        for threads in [1, 0] {
            let sc = Scaler::with_options(sw, sh, sf, dw, dh, df, f, ScaleOptions { threads, ..Default::default() }).unwrap();
            let _ = sc.run(&src).unwrap();
            // Best of 30: other work on the machine only ever adds time.
            let mut ms = f64::MAX;
            for _ in 0..30 {
                let t = std::time::Instant::now();
                std::hint::black_box(sc.run(&src).unwrap());
                ms = ms.min(t.elapsed().as_secs_f64() * 1000.0);
            }
            eprintln!("{sf:?} {sw}x{sh} -> {df:?} {dw}x{dh} {f:?} threads={}: {ms:.2} ms/frame", if threads == 0 { "auto".to_string() } else { threads.to_string() });
        }
    }
}

/// The SSE2 row converters give the scalar results on every pixel value pattern.
#[test]
fn filter_fast_rows_match_scalar() {
    for m in [init::COEFFS_BT601, init::COEFFS_BT709] {
        let t = init::rgb2yuv_table(&m);
        for seed in 0..64usize {
            let w = 37 + seed;
            let px: Vec<u8> = (0..w * 2 * 4).map(|i| match seed % 4 {
                0 => (i.wrapping_mul(2654435761).wrapping_add(seed) >> 11) as u8,
                1 => 255,
                2 => 0,
                _ => if i % 3 == 0 { 255 } else { 0 },
            }).collect();
            let mut y = vec![0u8; w * 2];
            fast::y8_row(&px, &t, &mut y);
            let mut y14 = vec![0i16; w * 2];
            bgra_to_y(&px, &t, &mut y14);
            let mut y15 = vec![0i16; w * 2];
            hscale16_identity(&y14, &mut y15);
            let mut y8 = vec![0u8; w * 2];
            output::plane1(&y15, &mut y8, &output::PLAIN);
            assert_eq!(y, y8, "luma, width {w}");
            let mut u = vec![0i16; w];
            let mut v = vec![0i16; w];
            fast::uv15_half_row(&px, &t, &mut u, &mut v);
            let (mut u14, mut v14) = (vec![0i16; w], vec![0i16; w]);
            bgra_to_uv_half(&px, &t, &mut u14, &mut v14);
            let (mut u15, mut v15) = (vec![0i16; w], vec![0i16; w]);
            hscale16_identity(&u14, &mut u15);
            hscale16_identity(&v14, &mut v15);
            assert_eq!((u, v), (u15, v15), "chroma, width {w}");
        }
    }
}
