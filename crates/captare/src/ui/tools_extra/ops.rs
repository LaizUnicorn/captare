//! Image and video operations behind the extra tools (no UI).

use super::*;

pub(super) fn ext_of(p: &Path) -> String {
    p.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_else(|| "png".into())
}

/// The format a file is written in, by its name; `None` for types Captare can't write.
fn known_format(p: &Path) -> Option<ImageFormat> {
    Some(match ext_of(p).as_str() {
        "png" => ImageFormat::Png,
        "jpg" | "jpeg" => ImageFormat::Jpeg,
        "webp" => ImageFormat::Webp,
        "bmp" => ImageFormat::Bmp,
        "tif" | "tiff" => ImageFormat::Tiff,
        "gif" => ImageFormat::Gif,
        _ => return None,
    })
}

pub(super) fn format_for_path(p: &Path) -> ImageFormat {
    known_format(p).unwrap_or(ImageFormat::Png)
}

/// `p`, or with .png as its extension when it names a type Captare can't write (an icon).
pub(super) fn writable_name(p: &Path) -> PathBuf {
    if known_format(p).is_some() { p.to_path_buf() } else { p.with_extension("png") }
}

/// Whether writing the one picture that is opened leaves others out: an animation's frames
/// or a TIFF's pages (an icon's sizes all show the same).
pub(super) fn loses_pictures(input: &Path) -> bool {
    ext_of(input) != "ico" && captare_image::encode::holds_several(input)
}

pub(super) fn first_only_note(n: usize) -> String {
    trn!("{n} file is an animation or has several pages: only its first picture was used", "{n} files are animations or have several pages: only their first picture was used", n)
}

pub(super) fn encode_as(img: &RgbaImage, format: ImageFormat, quality: u8, png: captare_core::config::PngCompression) -> anyhow::Result<Vec<u8>> {
    captare_image::encode::encode(img, &captare_image::encode::EncodeOptions { format, jpeg_quality: quality, png_compression: png })
}

/// `img` as a format can hold it: see-through parts on the background chosen, when the
/// format has none or they aren't wanted.
pub(super) fn prepared(img: RgbaImage, format: Option<ImageFormat>, o: &crate::ui::tools::options::Convert) -> RgbaImage {
    let keeps = !matches!(format, Some(ImageFormat::Jpeg | ImageFormat::Bmp));
    if (keeps && o.transparency) || img.pixels().all(|p| p.0[3] == 255) {
        return img;
    }
    let mut out = RgbaImage::from_pixel(img.width(), img.height(), image::Rgba(crgba(o.background, 255).0));
    image::imageops::overlay(&mut out, &img, 0, 0);
    out
}

pub(super) fn convert_image(img: RgbaImage, format: ImageFormat, o: &crate::ui::tools::options::Convert) -> anyhow::Result<Vec<u8>> {
    let img = prepared(img, Some(format), o);
    if format == ImageFormat::Gif && o.gif_quality != GifQuality::Normal {
        anyhow::ensure!(img.width().max(img.height()) <= captare_image::encode::max_side(format), tr("The picture is too large for a GIF"));
        let mut out = Vec::new();
        image::codecs::gif::GifEncoder::new_with_speed(&mut out, o.gif_quality.speed()).encode(img.as_raw(), img.width(), img.height(), image::ExtendedColorType::Rgba8)?;
        return Ok(out);
    }
    encode_as(&img, format, o.quality.clamp(1, 100) as u8, o.png)
}

/// The resized image, and whether it had to be smaller than asked (see [`target_size`]).
pub(super) fn resize_image(img: &RgbaImage, how: (ResizeMode, u32, u32, u32, bool, bool)) -> (RgbaImage, bool) {
    let ((tw, th), limited) = target_size(img.dimensions(), how);
    if (tw, th) == img.dimensions() {
        return (img.clone(), limited);
    }
    (captare_image::ops::resize(img, tw, th, image::imageops::FilterType::Lanczos3), limited)
}

/// The size to resize to, and whether the largest size a picture can have limited it (the
/// proportions are kept then).
fn target_size((iw, ih): (u32, u32), (mode, percent, w, h, keep, only_shrink): (ResizeMode, u32, u32, u32, bool, bool)) -> ((u32, u32), bool) {
    if iw == 0 || ih == 0 {
        return ((iw, ih), false);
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
    let (tw, th) = (tw.max(1), th.max(1));
    if captare_image::size_ok(tw, th) {
        return ((tw, th), false);
    }
    let (fw, fh) = (tw as f64, th as f64);
    let k = (captare_image::MAX_DIMENSION as f64 / fw.max(fh)).min((captare_image::MAX_PIXELS as f64 / (fw * fh)).sqrt());
    ((((fw * k) as u32).max(1), ((fh * k) as u32).max(1)), true)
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
        let scaled = captare_image::ops::resize(&square, s, s, image::imageops::FilterType::Lanczos3);
        frames.push(IcoFrame::as_png(scaled.as_raw(), s, s, image::ExtendedColorType::Rgba8)?);
    }
    let mut out = Vec::new();
    IcoEncoder::new(&mut out).encode_images(&frames)?;
    Ok(out)
}

/// Absolute per-pixel difference, highlighted in red over a dimmed copy of `a` (darker where
/// it is too small to see), and the share of pixels that aren't the same.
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
                    differing += u64::from(d > 0);
                    if d > 8 {
                        let k = (128 + d.min(127)) as u8;
                        [k, 30, 60, 255]
                    } else if d > 0 {
                        [90, 20, 40, 255]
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
/// stripped that way (the caller re-encodes). A HEIF or TIFF that can't be is an error.
pub(super) fn strip_lossless(p: &Path) -> anyhow::Result<Option<Vec<u8>>> {
    const MAX: u64 = 512 << 20;
    if std::fs::metadata(p)?.len() > MAX {
        return Ok(None);
    }
    let bytes = std::fs::read(p)?;
    match captare_image::metadata::try_strip(&bytes) {
        Ok(clean) => Ok(Some(clean)),
        Err(why) if captare_image::metadata::cleaned_in_place(&bytes) => Err(anyhow::Error::msg(why)),
        Err(_) => Ok(None),
    }
}

/// File info and every kind of metadata in it.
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
        out.push((tr("Format").into(), if fmt == image::ImageFormat::WebP { "WebP".into() } else { format!("{fmt:?}").to_uppercase() }));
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
    let exif_read = found > 0;
    found += png_text_chunks(&bytes, &mut out);
    for (block, data) in captare_image::metadata::blocks(&bytes) {
        use captare_image::metadata::Block;
        let size = || human_size(data.len() as u64);
        out.push(match block {
            // Listed above.
            Block::Text => continue,
            Block::Exif if exif_read || bytes.starts_with(b"\x89PNG") => continue,
            Block::Exif => ("EXIF".into(), size()),
            Block::Xmp => ("XMP".into(), size()),
            Block::Iptc => ("IPTC / Photoshop".into(), size()),
            Block::Comment => (tr("Comment").into(), String::from_utf8_lossy(data).chars().take(300).collect()),
            Block::Other => (tr("Other Metadata").into(), size()),
            Block::AfterPicture => (tr("Data After the Picture").into(), size()),
        });
        found += 1;
    }
    if found == 0 {
        let none = if captare_image::metadata::inspect(&bytes).unchecked { tr("could not be checked") } else { tr("None found") };
        out.push((tr("Metadata").into(), none.into()));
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

pub(super) fn build_gif(files: &[PathBuf], o: &crate::ui::tools::options::Gif, cancel: &AtomicBool, count: &AtomicU32) -> anyhow::Result<Vec<u8>> {
    use image::codecs::gif::{GifEncoder, Repeat};
    use image::{Delay, Frame};
    let delay_ms = o.delay.clamp(20, 60_000);
    let first = captare_image::encode::open(&files[0])?;
    let f = o.scale.clamp(5, 400) as f64 / 100.0;
    let (w, h) = (((first.width() as f64 * f).round() as u32).max(1), ((first.height() as f64 * f).round() as u32).max(1));
    if !captare_image::size_ok(w, h) {
        anyhow::bail!(trf!("{width} × {height} pixels is too large for a GIF. Choose a smaller scale.", width = w, height = h));
    }
    let mut out = Vec::new();
    {
        let mut enc = GifEncoder::new_with_speed(&mut out, o.quality.speed());
        // The file says how often to repeat after the first time.
        enc.set_repeat(if o.forever { Repeat::Infinite } else { Repeat::Finite(o.plays.clamp(1, 1000) as u16 - 1) })?;
        for p in files {
            if cancel.load(Ordering::Relaxed) {
                anyhow::bail!("cancelled");
            }
            let img = captare_image::encode::open(p)?;
            // Fit each frame into the first frame's (scaled) size, centred.
            let k = (w as f64 / img.width().max(1) as f64).min(h as f64 / img.height().max(1) as f64);
            let (fw, fh) = (((img.width() as f64 * k).round() as u32).max(1), ((img.height() as f64 * k).round() as u32).max(1));
            let scaled = captare_image::ops::resize(&img, fw, fh, image::imageops::FilterType::Triangle);
            let mut canvas = RgbaImage::new(w, h);
            image::imageops::overlay(&mut canvas, &scaled, ((w - fw.min(w)) / 2) as i64, ((h - fh.min(h)) / 2) as i64);
            enc.encode_frame(Frame::from_parts(canvas, 0, 0, Delay::from_numer_denom_ms(delay_ms, 1)))?;
            count.fetch_add(1, Ordering::Relaxed);
        }
    }
    Ok(out)
}

/// One frame at `t` seconds, scaled to `width`.
pub(super) fn frame_at(input: &Path, t: f64, width: u32) -> anyhow::Result<RgbaImage> {
    or_just_before(t, |t| read_frame(input, t, width))
}

/// Near the end of a stream the seek can land past the last frame: step back once.
fn or_just_before<T>(t: f64, read: impl Fn(f64) -> anyhow::Result<T>) -> anyhow::Result<T> {
    read(t).or_else(|e| if t > 0.5 { read(t - 0.5) } else { Err(e) })
}

fn read_frame(input: &Path, t: f64, width: u32) -> anyhow::Result<RgbaImage> {
    captare_tools::video::picture_at(input, t, width.clamp(16, 3840), None)
}

/// Where a stream-copy trim of `input` goes: its own container, or Matroska (which takes
/// any stream) for a file without an extension ([`ext_of`] would say "png" there).
fn trimmed_name(input: &Path) -> PathBuf {
    let ext = input.extension().map(|e| e.to_string_lossy().to_lowercase()).filter(|e| !e.is_empty()).unwrap_or_else(|| "mkv".into());
    input.with_file_name(format!("{}_trimmed.{ext}", input.file_stem().unwrap_or_default().to_string_lossy()))
}

/// Lossless (stream copy) trim, as ffmpeg's `-ss -to -c copy -avoid_negative_ts make_zero`
/// did it. Cuts land on keyframes, as with any stream copy.
pub(super) fn trim_copy(input: &Path, start: f64, end: f64, cancel: &AtomicBool) -> anyhow::Result<PathBuf> {
    captare_tools::proc::require_file(input)?;
    let target = trimmed_name(input);
    let (out, f) = fsutil::create_unique(&target)?;
    drop(f);
    match captare_media::remux::trim(input, &out, start, end, cancel) {
        Ok(()) => Ok(out),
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
        // A TIFF that can't be cleaned is not encoded again, which could keep only a preview.
        let t = tmp("raw.tif");
        std::fs::write(&t, b"II*\0\x08\0\0\0\0\0").unwrap();
        assert!(strip_lossless(&t).is_err());
    }

    #[test]
    fn resize_modes() {
        let i = img(400, 200, [1, 2, 3, 255]);
        let resize_image = |i: &RgbaImage, how| resize_image(i, how).0;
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
    fn very_large_enlargements_keep_the_proportions() {
        let ((w, h), limited) = target_size((8000, 2000), (ResizeMode::Percent, 1000, 0, 0, true, false));
        assert!(limited && captare_image::size_ok(w, h) && w.abs_diff(h * 4) <= 4, "{w}×{h}");
        let ((w, h), limited) = target_size((6000, 6000), (ResizeMode::Percent, 1000, 0, 0, true, false));
        assert!(limited && captare_image::size_ok(w, h) && w == h && w > 22_000, "{w}×{h}");
        assert_eq!(target_size((400, 200), (ResizeMode::Percent, 200, 0, 0, true, false)), ((800, 400), false));
    }

    #[test]
    fn an_unreadable_frame_is_tried_twice() {
        let tried = std::cell::RefCell::new(Vec::new());
        let read = |t: f64| -> anyhow::Result<()> {
            tried.borrow_mut().push(t);
            anyhow::bail!("no frame")
        };
        assert!(or_just_before(7200.0, read).is_err());
        assert_eq!(tried.take(), [7200.0, 7199.5]);
        assert!(or_just_before(0.2, read).is_err());
        assert_eq!(tried.take(), [0.2]);
    }

    #[test]
    fn a_trimmed_video_keeps_a_video_container() {
        assert_eq!(trimmed_name(Path::new("dir/clip.MP4")), Path::new("dir/clip_trimmed.mp4"));
        assert_eq!(trimmed_name(Path::new("dir/clip")), Path::new("dir/clip_trimmed.mkv"));
    }

    #[test]
    fn names_match_what_is_written() {
        for (name, written) in [("a.ico", "a.png"), ("a.jfif", "a.png"), ("a.JPG", "a.JPG"), ("a.gif", "a.gif")] {
            let out = writable_name(Path::new(name));
            assert_eq!(out, Path::new(written));
            let bytes = encode_as(&img(4, 4, [1, 2, 3, 255]), format_for_path(&out), 90, Default::default()).unwrap();
            assert_eq!(image::guess_format(&bytes).unwrap(), image::ImageFormat::from_path(&out).unwrap());
        }
    }

    #[test]
    fn flattened_animations_are_told() {
        let (one, two) = (tmp("f1.png"), tmp("f2.png"));
        std::fs::write(&one, captare_image::encode::encode_png(&img(4, 4, [255, 0, 0, 255])).unwrap()).unwrap();
        std::fs::write(&two, captare_image::encode::encode_png(&img(4, 4, [0, 0, 255, 255])).unwrap()).unwrap();
        let gif = tmp("moving.gif");
        std::fs::write(&gif, build_gif(&[one.clone(), two], &crate::ui::tools::options::Gif { delay: 100, ..Default::default() }, &AtomicBool::new(false), &AtomicU32::new(0)).unwrap()).unwrap();
        assert!(loses_pictures(&gif) && !loses_pictures(&one));
        let ico = tmp("sizes.ico");
        std::fs::write(&ico, encode_ico(&img(64, 64, [9, 9, 9, 255]), &[16, 32]).unwrap()).unwrap();
        assert!(!loses_pictures(&ico));
    }

    #[test]
    fn metadata_other_than_exif_is_listed() {
        let jpeg = encode_as(&img(8, 8, [9, 9, 9, 255]), ImageFormat::Jpeg, 90, Default::default()).unwrap();
        let rows = |marker: u8, data: &[u8]| {
            let mut b = jpeg[..2].to_vec();
            b.extend_from_slice(&[0xFF, marker]);
            b.extend_from_slice(&(data.len() as u16 + 2).to_be_bytes());
            b.extend_from_slice(data);
            b.extend_from_slice(&jpeg[2..]);
            let p = tmp(&format!("meta-{marker}.jpg"));
            std::fs::write(&p, b).unwrap();
            read_metadata(&p).unwrap()
        };
        let none = |r: &[(String, String)]| r.iter().any(|(k, _)| k == tr("Metadata"));
        assert!(!none(&rows(0xE1, b"http://ns.adobe.com/xap/1.0/\0<x:xmpmeta/>")), "XMP");
        assert!(!none(&rows(0xED, b"Photoshop 3.0\x008BIM")), "IPTC");
        let comment = rows(0xFE, b"a comment");
        assert!(!none(&comment) && comment.iter().any(|(_, v)| v == "a comment"));
        let p = tmp("meta-none.jpg");
        std::fs::write(&p, &jpeg).unwrap();
        assert!(none(&read_metadata(&p).unwrap()));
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
        // Too little to see is different too.
        assert_eq!(difference(&a, &img(10, 10, [0, 0, 1, 255])).1, 100.0);
        // Size mismatch counts the extra area as different.
        assert!(difference(&a, &img(20, 10, [0, 0, 0, 255])).1 > 49.0);
    }

    #[test]
    fn gif_frames() {
        let p1 = tmp("a.png");
        let p2 = tmp("b.png");
        std::fs::write(&p1, captare_image::encode::encode_png(&img(40, 20, [255, 0, 0, 255])).unwrap()).unwrap();
        std::fs::write(&p2, captare_image::encode::encode_png(&img(20, 40, [0, 0, 255, 255])).unwrap()).unwrap();
        let gif = build_gif(&[p1, p2], &crate::ui::tools::options::Gif { delay: 100, scale: 50, ..Default::default() }, &AtomicBool::new(false), &AtomicU32::new(0)).unwrap();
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
    fn trim_and_frames() {
        // The clip is made by a reference ffmpeg; Captare has none.
        let Some(ff) = std::env::var_os("CAPTARE_REF_FFMPEG").filter(|_| captare_core::programs::media().is_ok()) else { return };
        let src = tmp("-dash name.mp4");
        let st = std::process::Command::new(ff)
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
