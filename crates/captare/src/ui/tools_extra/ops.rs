//! Image and video operations behind the extra tools (no UI).

use super::*;

pub(super) fn ext_of(p: &Path) -> String {
    p.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_else(|| "png".into())
}

pub(super) fn format_for_path(p: &Path) -> ImageFormat {
    match ext_of(p).as_str() {
        "jpg" | "jpeg" => ImageFormat::Jpeg,
        "webp" => ImageFormat::Webp,
        "bmp" => ImageFormat::Bmp,
        "tif" | "tiff" => ImageFormat::Tiff,
        "gif" => ImageFormat::Gif,
        _ => ImageFormat::Png,
    }
}

pub(super) fn encode_as(img: &RgbaImage, format: ImageFormat, quality: u8, png: captare_core::config::PngCompression) -> anyhow::Result<Vec<u8>> {
    captare_image::encode::encode(img, &captare_image::encode::EncodeOptions { format, jpeg_quality: quality, png_compression: png })
}

pub(super) fn resize_image(img: &RgbaImage, (mode, percent, w, h, keep, only_shrink): (ResizeMode, u32, u32, u32, bool, bool)) -> RgbaImage {
    let (iw, ih) = img.dimensions();
    if iw == 0 || ih == 0 {
        return img.clone();
    }
    let (mut tw, mut th) = match mode {
        ResizeMode::Percent => {
            let f = percent.clamp(1, 1000) as f64 / 100.0;
            ((iw as f64 * f).round() as u32, (ih as f64 * f).round() as u32)
        }
        ResizeMode::Pixels if keep => {
            let f = (w.max(1) as f64 / iw as f64).min(h.max(1) as f64 / ih as f64);
            ((iw as f64 * f).round() as u32, (ih as f64 * f).round() as u32)
        }
        ResizeMode::Pixels => (w.max(1), h.max(1)),
    };
    if only_shrink && (tw > iw || th > ih) {
        (tw, th) = (iw, ih);
    }
    let (tw, th) = (tw.clamp(1, 32768), th.clamp(1, 32768));
    if (tw, th) == (iw, ih) {
        return img.clone();
    }
    image::imageops::resize(img, tw, th, image::imageops::FilterType::Lanczos3)
}

pub(super) fn encode_ico(img: &RgbaImage, sizes: &[u32]) -> anyhow::Result<Vec<u8>> {
    use image::codecs::ico::{IcoEncoder, IcoFrame};
    // Square the source on a transparent canvas so icons are not stretched.
    let side = img.width().max(img.height()).max(1);
    let mut square = RgbaImage::new(side, side);
    image::imageops::overlay(&mut square, img, ((side - img.width()) / 2) as i64, ((side - img.height()) / 2) as i64);
    let mut frames = Vec::new();
    for &s in sizes {
        let s = s.clamp(1, 256);
        let scaled = image::imageops::resize(&square, s, s, image::imageops::FilterType::Lanczos3);
        frames.push(IcoFrame::as_png(scaled.as_raw(), s, s, image::ExtendedColorType::Rgba8)?);
    }
    let mut out = Vec::new();
    IcoEncoder::new(&mut out).encode_images(&frames)?;
    Ok(out)
}

/// Absolute per-pixel difference, highlighted in red over a dimmed copy of `a`.
pub(super) fn difference(a: &RgbaImage, b: &RgbaImage) -> (RgbaImage, f64) {
    let (w, h) = (a.width().max(b.width()), a.height().max(b.height()));
    let mut out = RgbaImage::new(w.max(1), h.max(1));
    let mut differing = 0u64;
    for y in 0..h {
        for x in 0..w {
            let pa = (x < a.width() && y < a.height()).then(|| a.get_pixel(x, y).0);
            let pb = (x < b.width() && y < b.height()).then(|| b.get_pixel(x, y).0);
            let px = match (pa, pb) {
                (Some(p), Some(q)) => {
                    let d = (0..4).map(|i| (p[i] as i32 - q[i] as i32).unsigned_abs()).max().unwrap_or(0);
                    if d > 8 {
                        differing += 1;
                        let k = (128 + d.min(127)) as u8;
                        [k, 30, 60, 255]
                    } else {
                        let g = ((p[0] as u32 + p[1] as u32 + p[2] as u32) / 3 / 3) as u8;
                        [g, g, g, 255]
                    }
                }
                _ => {
                    differing += 1;
                    [255, 0, 128, 255]
                }
            };
            out.put_pixel(x, y, image::Rgba(px));
        }
    }
    let total = (w as u64 * h as u64).max(1);
    (out, differing as f64 * 100.0 / total as f64)
}

/// The file without its metadata, copied losslessly, or `None` when the format can't be
/// stripped that way (the caller re-encodes).
pub(super) fn strip_lossless(p: &Path) -> anyhow::Result<Option<Vec<u8>>> {
    const MAX: u64 = 512 << 20;
    if std::fs::metadata(p)?.len() > MAX {
        return Ok(None);
    }
    let bytes = std::fs::read(p)?;
    Ok(captare_image::metadata::strip(&bytes))
}

/// File info + EXIF + PNG text chunks.
pub(super) fn read_metadata(p: &Path) -> anyhow::Result<Vec<(String, String)>> {
    let meta = std::fs::metadata(p)?;
    if !meta.is_file() {
        anyhow::bail!("not a regular file");
    }
    let mut out = vec![
        (tr("File").into(), p.file_name().unwrap_or_default().to_string_lossy().into_owned()),
        (tr("Folder").into(), p.parent().map(|d| d.display().to_string()).unwrap_or_default()),
        (tr("Size").into(), human_size(meta.len())),
    ];
    if let Ok(m) = meta.modified() {
        let dt: chrono::DateTime<chrono::Local> = m.into();
        out.push((tr("Modified").into(), dt.format("%Y-%m-%d %H:%M:%S").to_string()));
    }
    // Read at most 64 MiB for metadata parsing.
    let mut bytes = Vec::new();
    {
        use std::io::Read;
        std::fs::File::open(p)?.take(64 << 20).read_to_end(&mut bytes)?;
    }
    if let Ok(fmt) = image::guess_format(&bytes) {
        out.push((tr("Format").into(), format!("{fmt:?}")));
    }
    if let Ok(dims) = image::ImageReader::new(std::io::Cursor::new(&bytes)).with_guessed_format().map_err(anyhow::Error::from).and_then(|r| Ok(r.into_dimensions()?)) {
        out.push((tr("Dimensions").into(), format!("{} × {}", dims.0, dims.1)));
    }
    let mut found = 0;
    if let Ok(exif) = exif::Reader::new().read_from_container(&mut std::io::Cursor::new(&bytes)) {
        for f in exif.fields() {
            let v = f.display_value().with_unit(&exif).to_string();
            out.push((format!("EXIF · {}", f.tag), v.chars().take(300).collect()));
            found += 1;
        }
    }
    found += png_text_chunks(&bytes, &mut out);
    if found == 0 {
        out.push((tr("Metadata").into(), tr("None found (no EXIF or text chunks)").into()));
    }
    Ok(out)
}

/// Collect `tEXt` / `iTXt` / `zTXt` keywords from a PNG.
pub(super) fn png_text_chunks(bytes: &[u8], out: &mut Vec<(String, String)>) -> usize {
    const SIG: &[u8] = b"\x89PNG\r\n\x1a\n";
    if !bytes.starts_with(SIG) {
        return 0;
    }
    let mut i = SIG.len();
    let mut n = 0;
    while i + 8 <= bytes.len() && n < 200 {
        let len = u32::from_be_bytes([bytes[i], bytes[i + 1], bytes[i + 2], bytes[i + 3]]) as usize;
        let ty = &bytes[i + 4..i + 8];
        let start = i + 8;
        let Some(end) = start.checked_add(len).filter(|e| *e <= bytes.len()) else {
            break;
        };
        let data = &bytes[start..end];
        match ty {
            b"tEXt" | b"iTXt" | b"zTXt" => {
                let mut parts = data.splitn(2, |b| *b == 0);
                let key = String::from_utf8_lossy(parts.next().unwrap_or_default()).into_owned();
                let val = if ty == b"tEXt" {
                    String::from_utf8_lossy(parts.next().unwrap_or_default()).chars().take(300).collect()
                } else {
                    tr("(compressed/international text)").to_string()
                };
                out.push((format!("PNG · {key}"), val));
                n += 1;
            }
            b"eXIf" => {
                out.push(("PNG · eXIf".into(), trn!("{n} byte of EXIF", "{n} bytes of EXIF", len)));
                n += 1;
            }
            b"IEND" => break,
            _ => {}
        }
        i = end + 4;
    }
    n
}

pub(super) fn build_gif(files: &[PathBuf], delay_ms: u32, scale: u32, looping: bool, cancel: &AtomicBool, count: &AtomicU32) -> anyhow::Result<Vec<u8>> {
    use image::codecs::gif::{GifEncoder, Repeat};
    use image::{Delay, Frame};
    let first = captare_image::encode::open(&files[0])?;
    let f = scale as f64 / 100.0;
    let (w, h) = (((first.width() as f64 * f).round() as u32).max(1), ((first.height() as f64 * f).round() as u32).max(1));
    let mut out = Vec::new();
    {
        let mut enc = GifEncoder::new_with_speed(&mut out, 10);
        enc.set_repeat(if looping { Repeat::Infinite } else { Repeat::Finite(0) })?;
        for p in files {
            if cancel.load(Ordering::Relaxed) {
                anyhow::bail!("cancelled");
            }
            let img = captare_image::encode::open(p)?;
            // Fit each frame into the first frame's (scaled) size, centred.
            let k = (w as f64 / img.width().max(1) as f64).min(h as f64 / img.height().max(1) as f64);
            let (fw, fh) = (((img.width() as f64 * k).round() as u32).max(1), ((img.height() as f64 * k).round() as u32).max(1));
            let scaled = image::imageops::resize(&img, fw, fh, image::imageops::FilterType::Triangle);
            let mut canvas = RgbaImage::new(w, h);
            image::imageops::overlay(&mut canvas, &scaled, ((w - fw.min(w)) / 2) as i64, ((h - fh.min(h)) / 2) as i64);
            enc.encode_frame(Frame::from_parts(canvas, 0, 0, Delay::from_numer_denom_ms(delay_ms, 1)))?;
            count.fetch_add(1, Ordering::Relaxed);
        }
    }
    Ok(out)
}

pub(super) fn ffmpeg() -> anyhow::Result<PathBuf> {
    captare_tools::proc::find_executable("ffmpeg").ok_or_else(|| anyhow::anyhow!("ffmpeg is not installed"))
}

/// `file:` URL-style argument so names starting with `-` or containing `:` are never
/// parsed as options or protocols.
pub(super) fn file_arg(p: &Path) -> anyhow::Result<String> {
    let abs = std::path::absolute(p)?;
    Ok(format!("file:{}", abs.display()))
}

/// One frame at `t` seconds, scaled to `width`.
pub(super) fn frame_at(input: &Path, t: f64, width: u32) -> anyhow::Result<RgbaImage> {
    captare_tools::proc::require_file(input)?;
    let mut c = captare_tools::proc::tool_command(ffmpeg()?);
    c.args(["-hide_banner", "-nostdin", "-v", "error", "-protocol_whitelist", "file,pipe", "-ss"]);
    c.arg(format!("{:.3}", t.max(0.0)));
    c.args(["-i", &file_arg(input)?, "-frames:v", "1", "-vf"]);
    c.arg(format!("scale={}:-2:flags=bicubic", width.clamp(16, 3840)));
    c.args(["-f", "image2pipe", "-vcodec", "png", "pipe:1"]);
    let out = captare_tools::proc::run(c, None, Duration::from_secs(30), None, None)?;
    if !out.status.success() || out.stdout.is_empty() {
        // Near the end of a stream the seek can land past the last frame: step back once.
        if t > 0.5 {
            return frame_at(input, t - 0.5, width);
        }
        anyhow::bail!("ffmpeg could not read a frame: {}", out.stderr_tail());
    }
    captare_image::encode::decode(&out.stdout)
}

/// Lossless (stream copy) trim. Cuts land on keyframes, as with any stream copy.
pub(super) fn trim_copy(input: &Path, start: f64, end: f64, cancel: &AtomicBool) -> anyhow::Result<PathBuf> {
    captare_tools::proc::require_file(input)?;
    let target = input.with_file_name(format!("{}_trimmed.{}", input.file_stem().unwrap_or_default().to_string_lossy(), ext_of(input)));
    let (out, f) = fsutil::create_unique(&target)?;
    drop(f);
    let mut c = captare_tools::proc::tool_command(ffmpeg()?);
    c.args(["-hide_banner", "-nostdin", "-v", "error", "-protocol_whitelist", "file,pipe", "-ss"]);
    c.arg(format!("{start:.3}"));
    c.arg("-to");
    c.arg(format!("{end:.3}"));
    c.args(["-i", &file_arg(input)?, "-map", "0", "-c", "copy", "-avoid_negative_ts", "make_zero", "-y", &file_arg(&out)?]);
    let res = captare_tools::proc::run(c, None, Duration::from_secs(3600), Some(cancel), None);
    match res {
        Ok(o) if o.status.success() => Ok(out),
        Ok(o) => {
            let _ = std::fs::remove_file(&out);
            anyhow::bail!("ffmpeg failed: {}", o.stderr_tail())
        }
        Err(e) => {
            let _ = std::fs::remove_file(&out);
            Err(e)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn img(w: u32, h: u32, c: [u8; 4]) -> RgbaImage {
        RgbaImage::from_pixel(w, h, image::Rgba(c))
    }

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("captare-extra-test-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        d.join(name)
    }

    #[test]
    fn strip_is_lossless_for_png_and_skips_bmp() {
        let i = RgbaImage::from_fn(9, 7, |x, y| image::Rgba([x as u8 * 20, y as u8 * 30, 7, 255]));
        let png = encode_as(&i, ImageFormat::Png, 90, Default::default()).unwrap();
        // Insert a tEXt chunk after IHDR (8-byte signature + 25-byte IHDR chunk).
        let data = b"Author\0Someone";
        let mut chunk = (data.len() as u32).to_be_bytes().to_vec();
        chunk.extend_from_slice(b"tEXt");
        chunk.extend_from_slice(data);
        let crc = [b"tEXt".as_slice(), data].concat().iter().fold(!0u32, |c, &b| (0..8).fold(c ^ b as u32, |c, _| if c & 1 != 0 { (c >> 1) ^ 0xEDB8_8320 } else { c >> 1 })) ^ !0;
        chunk.extend_from_slice(&crc.to_be_bytes());
        let mut tagged = png[..33].to_vec();
        tagged.extend_from_slice(&chunk);
        tagged.extend_from_slice(&png[33..]);
        let p = tmp("tagged.png");
        std::fs::write(&p, &tagged).unwrap();
        let clean = strip_lossless(&p).unwrap().expect("png strips losslessly");
        assert!(!clean.windows(4).any(|w| w == b"tEXt"));
        assert_eq!(captare_image::encode::decode(&clean).unwrap(), i);
        let b = tmp("plain.bmp");
        std::fs::write(&b, encode_as(&i, ImageFormat::Bmp, 90, Default::default()).unwrap()).unwrap();
        assert!(strip_lossless(&b).unwrap().is_none());
    }

    #[test]
    fn resize_modes() {
        let i = img(400, 200, [1, 2, 3, 255]);
        assert_eq!(resize_image(&i, (ResizeMode::Percent, 50, 0, 0, true, true)).dimensions(), (200, 100));
        // Only-shrink keeps the size when enlarging.
        assert_eq!(resize_image(&i, (ResizeMode::Percent, 200, 0, 0, true, true)).dimensions(), (400, 200));
        assert_eq!(resize_image(&i, (ResizeMode::Percent, 200, 0, 0, true, false)).dimensions(), (800, 400));
        // Fit inside 100x100 keeping aspect.
        assert_eq!(resize_image(&i, (ResizeMode::Pixels, 0, 100, 100, true, true)).dimensions(), (100, 50));
        assert_eq!(resize_image(&i, (ResizeMode::Pixels, 0, 100, 100, false, true)).dimensions(), (100, 100));
        assert_eq!(resize_image(&img(0, 0, [0; 4]), (ResizeMode::Percent, 50, 0, 0, true, true)).dimensions(), (0, 0));
    }

    #[test]
    fn ico_has_requested_sizes() {
        let bytes = encode_ico(&img(300, 200, [255, 0, 0, 255]), &[16, 32, 256]).unwrap();
        // ICONDIR: reserved, type=1, count.
        assert_eq!(&bytes[0..4], &[0, 0, 1, 0]);
        assert_eq!(u16::from_le_bytes([bytes[4], bytes[5]]), 3);
        let decoded = image::load_from_memory_with_format(&bytes, image::ImageFormat::Ico).unwrap();
        assert_eq!(decoded.width(), 256);
    }

    #[test]
    fn difference_percent() {
        let a = img(10, 10, [0, 0, 0, 255]);
        let mut b = a.clone();
        for x in 0..10 {
            b.put_pixel(x, 0, image::Rgba([255, 255, 255, 255]));
        }
        let (d, pct) = difference(&a, &b);
        assert_eq!(d.dimensions(), (10, 10));
        assert!((pct - 10.0).abs() < 1e-9);
        assert_eq!(difference(&a, &a).1, 0.0);
        // Size mismatch counts the extra area as different.
        assert!(difference(&a, &img(20, 10, [0, 0, 0, 255])).1 > 49.0);
    }

    #[test]
    fn gif_frames() {
        let p1 = tmp("a.png");
        let p2 = tmp("b.png");
        std::fs::write(&p1, captare_image::encode::encode_png(&img(40, 20, [255, 0, 0, 255])).unwrap()).unwrap();
        std::fs::write(&p2, captare_image::encode::encode_png(&img(20, 40, [0, 0, 255, 255])).unwrap()).unwrap();
        let gif = build_gif(&[p1, p2], 100, 50, true, &AtomicBool::new(false), &AtomicU32::new(0)).unwrap();
        assert_eq!(&gif[0..6], b"GIF89a");
        let dec = image::codecs::gif::GifDecoder::new(std::io::Cursor::new(&gif)).unwrap();
        use image::AnimationDecoder;
        let frames = dec.into_frames().collect_frames().unwrap();
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0].buffer().dimensions(), (20, 10));
    }

    #[test]
    fn png_text_chunk_parsing() {
        let png = captare_image::encode::encode_png(&img(2, 2, [1, 1, 1, 255])).unwrap();
        // Insert a tEXt chunk after IHDR (8 sig + 25 IHDR bytes).
        let mut data = Vec::new();
        data.extend_from_slice(&png[..33]);
        let payload = b"Software\0Captare test";
        data.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        data.extend_from_slice(b"tEXt");
        data.extend_from_slice(payload);
        data.extend_from_slice(&[0, 0, 0, 0]); // CRC (not checked by our parser)
        data.extend_from_slice(&png[33..]);
        let mut out = Vec::new();
        assert_eq!(png_text_chunks(&data, &mut out), 1);
        assert_eq!(out[0], ("PNG · Software".to_string(), "Captare test".to_string()));
        // Truncated / garbage input never panics.
        assert_eq!(png_text_chunks(&data[..40], &mut Vec::new()), 0);
        assert_eq!(png_text_chunks(b"not a png", &mut Vec::new()), 0);
    }

    #[test]
    fn trim_and_frames_with_ffmpeg() {
        if captare_tools::proc::find_executable("ffmpeg").is_none() {
            return;
        }
        let src = tmp("-dash name.mp4");
        let st = std::process::Command::new(captare_tools::proc::find_executable("ffmpeg").unwrap())
            .args(["-loglevel", "error", "-y", "-f", "lavfi", "-i", "testsrc=duration=3:size=160x120:rate=10", "-pix_fmt", "yuv420p"])
            .arg(&src)
            .status()
            .unwrap();
        assert!(st.success());
        let f = frame_at(&src, 2.9, 80).unwrap();
        assert_eq!(f.width(), 80);
        let out = trim_copy(&src, 0.5, 2.0, &AtomicBool::new(false)).unwrap();
        assert!(out.file_name().unwrap().to_string_lossy().contains("_trimmed"));
        let info = captare_tools::video::probe(&out).unwrap();
        assert!(info.duration_secs > 0.5 && info.duration_secs < 3.0, "{}", info.duration_secs);
        // A second trim never overwrites the first.
        let out2 = trim_copy(&src, 0.5, 2.0, &AtomicBool::new(false)).unwrap();
        assert_ne!(out, out2);
    }
}
