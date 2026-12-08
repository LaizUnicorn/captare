//! Encoding and decoding with safety limits. Encoders never write metadata (EXIF, text
//! chunks, timestamps), so saved/uploaded captures do not leak anything but pixels.

use std::io::Cursor;
use std::path::Path;

use anyhow::{bail, Context, Result};
use captare_core::config::{ImageFormat, PngCompression};
use image::codecs::{bmp::BmpEncoder, gif::GifEncoder, jpeg::JpegEncoder, png, tiff::TiffEncoder, webp::WebPEncoder};
use image::{imageops, DynamicImage, ImageDecoder, ImageEncoder, ImageReader, Limits, RgbImage, RgbaImage};

use crate::{MAX_DIMENSION, MAX_PIXELS};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EncodeOptions {
    pub format: ImageFormat,
    pub jpeg_quality: u8,
    pub png_compression: PngCompression,
}

impl Default for EncodeOptions {
    fn default() -> Self {
        Self { format: ImageFormat::Png, jpeg_quality: 90, png_compression: PngCompression::Default }
    }
}

/// The largest width and height a format can hold.
pub fn max_side(format: ImageFormat) -> u32 {
    match format {
        ImageFormat::Webp => 16_384,
        ImageFormat::Jpeg | ImageFormat::Gif => 65_535,
        ImageFormat::Png | ImageFormat::Bmp | ImageFormat::Tiff => i32::MAX as u32,
    }
}

/// Encode an image. JPEG and BMP have no alpha, so the image is composited on white.
pub fn encode(img: &RgbaImage, o: &EncodeOptions) -> Result<Vec<u8>> {
    let start = std::time::Instant::now();
    let (w, h) = img.dimensions();
    if w == 0 || h == 0 {
        bail!("cannot encode an empty image");
    }
    let max = max_side(o.format);
    if w.max(h) > max {
        bail!("a {} image can be at most {max} pixels wide and high, this one is {w}×{h}; use another format, such as PNG", o.format.extension().to_uppercase());
    }
    let mut out = Vec::with_capacity(w as usize * h as usize / 2);
    match o.format {
        ImageFormat::Png => {
            let c = match o.png_compression {
                PngCompression::Fast => png::CompressionType::Fast,
                PngCompression::Default => png::CompressionType::Default,
                PngCompression::Best => png::CompressionType::Best,
            };
            png::PngEncoder::new_with_quality(&mut out, c, png::FilterType::Adaptive).write_image(
                img.as_raw(),
                w,
                h,
                image::ExtendedColorType::Rgba8,
            )?;
        }
        ImageFormat::Jpeg => {
            let rgb = flatten(img);
            JpegEncoder::new_with_quality(&mut out, o.jpeg_quality.clamp(1, 100)).write_image(
                rgb.as_raw(),
                w,
                h,
                image::ExtendedColorType::Rgb8,
            )?;
        }
        ImageFormat::Webp => {
            WebPEncoder::new_lossless(&mut out).write_image(img.as_raw(), w, h, image::ExtendedColorType::Rgba8)?;
        }
        ImageFormat::Bmp => {
            let rgb = flatten(img);
            BmpEncoder::new(&mut out).write_image(rgb.as_raw(), w, h, image::ExtendedColorType::Rgb8)?;
        }
        ImageFormat::Tiff => {
            let mut cur = Cursor::new(&mut out);
            TiffEncoder::new(&mut cur).write_image(img.as_raw(), w, h, image::ExtendedColorType::Rgba8)?;
        }
        ImageFormat::Gif => {
            let mut enc = GifEncoder::new_with_speed(&mut out, 10);
            enc.encode(img.as_raw(), w, h, image::ExtendedColorType::Rgba8)?;
        }
    }
    let how = match o.format {
        ImageFormat::Png => format!(", {:?} compression", o.png_compression),
        ImageFormat::Jpeg => format!(", quality {}", o.jpeg_quality),
        _ => String::new(),
    };
    log::debug!("encoded {w}×{h} as {:?}{how}: {} bytes ({} ms)", o.format, out.len(), start.elapsed().as_millis());
    Ok(out)
}

/// PNG with fast compression - used for clipboard and temporary files.
pub fn encode_png(img: &RgbaImage) -> Result<Vec<u8>> {
    encode(img, &EncodeOptions { format: ImageFormat::Png, jpeg_quality: 90, png_compression: PngCompression::Fast })
}

/// Composite onto opaque white.
fn flatten(img: &RgbaImage) -> RgbImage {
    let mut out = RgbImage::new(img.width(), img.height());
    for (o, i) in out.as_mut().chunks_exact_mut(3).zip(img.as_raw().chunks_exact(4)) {
        let a = i[3] as u32;
        for c in 0..3 {
            o[c] = ((i[c] as u32 * a + 255 * (255 - a) + 127) / 255) as u8;
        }
    }
    out
}

/// Decoder limits used for every untrusted image (dimensions and allocation).
pub fn limits() -> Limits {
    let mut l = Limits::default();
    l.max_image_width = Some(MAX_DIMENSION);
    l.max_image_height = Some(MAX_DIMENSION);
    // 4 bytes per pixel for the output buffer, plus headroom for decoder state.
    l.max_alloc = Some(MAX_PIXELS * 4 + 64 * 1024 * 1024);
    l
}

/// Decode image bytes (PNG, JPEG, WebP, GIF, BMP, TIFF, ICO) with dimension and memory
/// limits. Untrusted data cannot make us allocate more than ~2 GiB. The picture comes out
/// upright: an EXIF orientation is applied (the encoders write none, so saving the result
/// doesn't turn it again).
pub fn decode(bytes: &[u8]) -> Result<RgbaImage> {
    let start = std::time::Instant::now();
    let probe = ImageReader::new(Cursor::new(bytes)).with_guessed_format()?;
    let format = probe.format();
    check_dims(probe)?;
    let img = finish(ImageReader::new(Cursor::new(bytes)).with_guessed_format()?)?;
    log::debug!("decoded {} ({} bytes): {}×{} ({} ms)", name(format), bytes.len(), img.width(), img.height(), start.elapsed().as_millis());
    Ok(img)
}

fn name(format: Option<image::ImageFormat>) -> String {
    format.map(|f| format!("{f:?}")).unwrap_or_else(|| "an unknown format".into())
}

/// Open and decode an image file with the same limits as [`decode`].
pub fn open(path: &Path) -> Result<RgbaImage> {
    let start = std::time::Instant::now();
    let probe = ImageReader::open(path).with_context(|| format!("open {}", path.display()))?.with_guessed_format()?;
    let format = probe.format();
    check_dims(probe).inspect_err(|e| log::debug!("{} ({}) is refused: {e:#}", path.display(), name(format)))?;
    let img = finish(ImageReader::open(path)?.with_guessed_format()?).with_context(|| format!("decode {}", path.display()))?;
    log::debug!("opened {} ({}): {}×{} ({} ms)", path.display(), name(format), img.width(), img.height(), start.elapsed().as_millis());
    Ok(img)
}

fn check_dims<R: std::io::BufRead + std::io::Seek>(mut r: ImageReader<R>) -> Result<()> {
    r.limits(limits());
    if r.format().is_none() {
        bail!("unsupported or unrecognized image format");
    }
    let (w, h) = r.into_dimensions().context("invalid image header")?;
    if w == 0 || h == 0 {
        bail!("image has zero size");
    }
    if !crate::size_ok(w, h) {
        bail!("image too large: {w}×{h} (limit {MAX_DIMENSION} px per side, {} MP)", MAX_PIXELS / 1_048_576);
    }
    Ok(())
}

fn finish<R: std::io::BufRead + std::io::Seek>(mut r: ImageReader<R>) -> Result<RgbaImage> {
    r.limits(limits());
    let upright = || -> image::ImageResult<DynamicImage> {
        let mut decoder = r.into_decoder()?;
        // As `ImageReader::decode` does: the output buffer counts against the limit.
        let mut left = limits();
        left.reserve(decoder.total_bytes())?;
        decoder.set_limits(left)?;
        // Unreadable metadata is no reason to refuse the picture.
        let orientation = decoder.orientation().unwrap_or_else(|e| {
            log::debug!("the picture's orientation can't be read ({e}); it stays as it is");
            image::metadata::Orientation::NoTransforms
        });
        let mut img = DynamicImage::from_decoder(decoder)?;
        if orientation != image::metadata::Orientation::NoTransforms {
            log::debug!("turning the picture upright: {orientation:?}");
        }
        img.apply_orientation(orientation);
        Ok(img)
    };
    Ok(upright().context("image decode failed")?.into_rgba8())
}

/// Whether the file holds more than the one picture [`open`] returns (an animation, an icon
/// in several sizes, TIFF pages), so writing an edited picture over it would lose the rest.
pub fn holds_several(path: &Path) -> bool {
    use image::codecs::{gif::GifDecoder, png::PngDecoder, webp::WebPDecoder};
    let read = || std::fs::File::open(path).map(std::io::BufReader::new);
    let check = || -> Result<bool> {
        let format = ImageReader::open(path)?.with_guessed_format()?.format();
        Ok(match format {
            Some(image::ImageFormat::Gif) => {
                let mut d = GifDecoder::new(read()?)?;
                d.set_limits(limits())?;
                image::AnimationDecoder::into_frames(d).take(2).filter(|f| f.is_ok()).count() > 1
            }
            Some(image::ImageFormat::WebP) => WebPDecoder::new(read()?)?.has_animation(),
            Some(image::ImageFormat::Png) => PngDecoder::with_limits(read()?, limits())?.is_apng()?,
            Some(image::ImageFormat::Ico) => {
                let mut head = [0u8; 6];
                std::io::Read::read_exact(&mut read()?, &mut head)?;
                u16::from_le_bytes([head[4], head[5]]) > 1
            }
            Some(image::ImageFormat::Tiff) => tiff_pages(&mut read()?)?,
            _ => false,
        })
    };
    check().unwrap_or_else(|e| {
        log::debug!("can't tell whether {} holds several pictures: {e:#}", path.display());
        false
    })
}

/// Whether a (classic) TIFF's first page is followed by another.
fn tiff_pages(f: &mut (impl std::io::Read + std::io::Seek)) -> Result<bool> {
    use std::io::SeekFrom;
    let mut head = [0u8; 8];
    f.read_exact(&mut head)?;
    let big = head[0] == b'M';
    let int = |b: [u8; 4]| if big { u32::from_be_bytes(b) } else { u32::from_le_bytes(b) };
    f.seek(SeekFrom::Start(int([head[4], head[5], head[6], head[7]]) as u64))?;
    let mut n = [0u8; 2];
    f.read_exact(&mut n)?;
    let entries = if big { u16::from_be_bytes(n) } else { u16::from_le_bytes(n) };
    f.seek(SeekFrom::Current(entries as i64 * 12))?;
    let mut next = [0u8; 4];
    f.read_exact(&mut next)?;
    Ok(int(next) != 0)
}

/// Downscale to fit within `max_w`×`max_h` (0 = unconstrained). Never upscales.
pub fn thumbnail(img: &RgbaImage, max_w: u32, max_h: u32) -> RgbaImage {
    let (w, h) = img.dimensions();
    if w == 0 || h == 0 {
        return img.clone();
    }
    let sx = if max_w == 0 { f64::INFINITY } else { max_w as f64 / w as f64 };
    let sy = if max_h == 0 { f64::INFINITY } else { max_h as f64 / h as f64 };
    let s = sx.min(sy);
    if !s.is_finite() || s >= 1.0 {
        return img.clone();
    }
    let tw = ((w as f64 * s).round() as u32).max(1);
    let th = ((h as f64 * s).round() as u32).max(1);
    let filter = imageops::FilterType::CatmullRom;
    if s < 0.25 {
        // Fast box pre-reduction to 2× target, then a quality filter.
        let (pw, ph) = ((tw * 2).min(w), (th * 2).min(h));
        match crate::ops::weighted(img) {
            Some(p) => crate::ops::unweighted(&imageops::resize(&imageops::thumbnail(&p, pw, ph), tw, th, filter)),
            None => imageops::resize(&imageops::thumbnail(img, pw, ph), tw, th, filter),
        }
    } else {
        crate::ops::resize(img, tw, th, filter)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> RgbaImage {
        RgbaImage::from_fn(17, 9, |x, y| image::Rgba([(x * 15) as u8, (y * 28) as u8, 128, if x == 0 { 0 } else { 255 }]))
    }

    #[test]
    fn round_trip_all_formats() {
        let img = sample();
        for format in [ImageFormat::Png, ImageFormat::Jpeg, ImageFormat::Webp, ImageFormat::Bmp, ImageFormat::Tiff, ImageFormat::Gif] {
            let bytes = encode(&img, &EncodeOptions { format, ..Default::default() }).unwrap();
            let back = decode(&bytes).unwrap();
            assert_eq!(back.dimensions(), img.dimensions(), "{format:?}");
            if matches!(format, ImageFormat::Png | ImageFormat::Webp | ImageFormat::Tiff) {
                assert_eq!(back, img, "{format:?} is lossless");
            }
        }
        // JPEG flattened transparent column onto white.
        let j = decode(&encode(&img, &EncodeOptions { format: ImageFormat::Jpeg, ..Default::default() }).unwrap()).unwrap();
        assert!(j.get_pixel(0, 4)[0] > 200);
        assert!(encode(&RgbaImage::new(0, 0), &EncodeOptions::default()).is_err());
    }

    #[test]
    fn exif_orientation_is_applied_once() {
        // Left half red, right half blue, stored with "turn 90° clockwise to view".
        let img = RgbaImage::from_fn(32, 16, |x, _| if x < 16 { image::Rgba([255, 0, 0, 255]) } else { image::Rgba([0, 0, 255, 255]) });
        let jpeg = EncodeOptions { format: ImageFormat::Jpeg, ..Default::default() };
        let plain = encode(&img, &jpeg).unwrap();
        let mut turned = plain[..2].to_vec();
        turned.extend_from_slice(&crate::metadata::orientation_segment(6));
        turned.extend_from_slice(&plain[2..]);

        let upright = |i: &RgbaImage| {
            assert_eq!(i.dimensions(), (16, 32));
            assert!(i.get_pixel(8, 4)[0] > 200 && i.get_pixel(8, 4)[2] < 60, "red on top");
            assert!(i.get_pixel(8, 28)[2] > 200 && i.get_pixel(8, 28)[0] < 60, "blue at the bottom");
        };
        let shown = decode(&turned).unwrap();
        upright(&shown);
        // Saved again, it is not turned a second time.
        upright(&decode(&encode(&shown, &jpeg).unwrap()).unwrap());
        let f = std::env::temp_dir().join(format!("captare-orientation-{}.jpg", std::process::id()));
        std::fs::write(&f, &turned).unwrap();
        let opened = open(&f);
        let _ = std::fs::remove_file(&f);
        upright(&opened.unwrap());
    }

    #[test]
    fn files_with_several_pictures() {
        let f = std::env::temp_dir().join(format!("captare-several-{}", std::process::id()));
        let several = |bytes: &[u8]| {
            std::fs::write(&f, bytes).unwrap();
            let r = holds_several(&f);
            let _ = std::fs::remove_file(&f);
            r
        };
        for format in [ImageFormat::Png, ImageFormat::Jpeg, ImageFormat::Webp, ImageFormat::Bmp, ImageFormat::Tiff, ImageFormat::Gif] {
            assert!(!several(&encode(&sample(), &EncodeOptions { format, ..Default::default() }).unwrap()), "{format:?}");
        }
        let mut gif = Vec::new();
        {
            let mut e = GifEncoder::new(&mut gif);
            e.encode_frame(image::Frame::new(sample())).unwrap();
            e.encode_frame(image::Frame::new(sample())).unwrap();
        }
        assert!(several(&gif));
        let mut tiff = Vec::new();
        TiffEncoder::new(Cursor::new(&mut tiff)).write_image(sample().as_raw(), 17, 9, image::ExtendedColorType::Rgba8).unwrap();
        // Point the first page at another one.
        let ifd = u32::from_le_bytes(tiff[4..8].try_into().unwrap()) as usize;
        let next = ifd + 2 + u16::from_le_bytes([tiff[ifd], tiff[ifd + 1]]) as usize * 12;
        tiff[next..next + 4].copy_from_slice(&(ifd as u32).to_le_bytes());
        assert!(several(&tiff));
        let icon = |n: u8| {
            let mut v = vec![0, 0, 1, 0, n, 0];
            v.resize(64, 0);
            v
        };
        assert!(several(&icon(3)) && !several(&icon(1)));
        // An APNG is a PNG with an animation control chunk before the image data.
        let png = encode_png(&sample()).unwrap();
        let mut actl = b"acTL".to_vec();
        actl.extend_from_slice(&[0, 0, 0, 2, 0, 0, 0, 0]);
        let mut apng = png[..33].to_vec();
        apng.extend_from_slice(&8u32.to_be_bytes());
        apng.extend_from_slice(&actl);
        apng.extend_from_slice(&crc(&actl).to_be_bytes());
        apng.extend_from_slice(&png[33..]);
        assert!(several(&apng));
        assert!(!holds_several(&f), "a missing file");
    }

    #[test]
    fn png_has_no_metadata_chunks() {
        let bytes = encode_png(&sample()).unwrap();
        for chunk in [b"tEXt", b"iTXt", b"zTXt", b"eXIf", b"tIME"] {
            assert!(!bytes.windows(4).any(|w| w == chunk));
        }
    }

    /// Build a valid-looking PNG header claiming an enormous size.
    fn huge_png_header(w: u32, h: u32) -> Vec<u8> {
        let mut v = b"\x89PNG\r\n\x1a\n".to_vec();
        let mut ihdr = b"IHDR".to_vec();
        ihdr.extend_from_slice(&w.to_be_bytes());
        ihdr.extend_from_slice(&h.to_be_bytes());
        ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
        v.extend_from_slice(&13u32.to_be_bytes());
        v.extend_from_slice(&ihdr);
        let crc = crc(&ihdr);
        v.extend_from_slice(&crc.to_be_bytes());
        v
    }

    fn crc(data: &[u8]) -> u32 {
        let mut c = 0xFFFF_FFFFu32;
        for b in data {
            c ^= *b as u32;
            for _ in 0..8 {
                c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
            }
        }
        !c
    }

    #[test]
    fn rejects_huge_dimensions() {
        // Over the per-side limit, and within it but over the pixel budget (900 MP):
        // both must be rejected from the header alone, without allocating.
        assert!(decode(&huge_png_header(100_000, 100_000)).is_err());
        assert!(decode(&huge_png_header(30_000, 30_000)).is_err());
        // A header with sane dimensions but no data fails cleanly too.
        assert!(decode(&huge_png_header(10, 10)).is_err());
        assert!(decode(b"not an image").is_err());
        assert!(decode(&[]).is_err());
    }

    #[test]
    fn thumbnails() {
        let img = RgbaImage::new(1000, 500);
        assert_eq!(thumbnail(&img, 100, 0).dimensions(), (100, 50));
        assert_eq!(thumbnail(&img, 0, 100).dimensions(), (200, 100));
        assert_eq!(thumbnail(&img, 2000, 2000).dimensions(), (1000, 500));
        assert_eq!(thumbnail(&img, 0, 0).dimensions(), (1000, 500));
        assert_eq!(thumbnail(&RgbaImage::new(5000, 1), 10, 10).dimensions(), (10, 1));
    }
}
