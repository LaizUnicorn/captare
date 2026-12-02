//! Encoding and decoding with safety limits. Encoders never write metadata (EXIF, text
//! chunks, timestamps), so saved/uploaded captures do not leak anything but pixels.

use std::io::Cursor;
use std::path::Path;

use anyhow::{bail, Context, Result};
use captare_core::config::{ImageFormat, PngCompression};
use image::codecs::{bmp::BmpEncoder, gif::GifEncoder, jpeg::JpegEncoder, png, tiff::TiffEncoder, webp::WebPEncoder};
use image::{imageops, DynamicImage, ImageEncoder, ImageReader, Limits, RgbImage, RgbaImage};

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

/// Encode an image. JPEG and BMP have no alpha, so the image is composited on white.
pub fn encode(img: &RgbaImage, o: &EncodeOptions) -> Result<Vec<u8>> {
    let (w, h) = img.dimensions();
    if w == 0 || h == 0 {
        bail!("cannot encode an empty image");
    }
    let mut out = Vec::with_capacity((w * h) as usize / 2);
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
    Ok(out)
}

/// PNG with fast compression – used for clipboard and temporary files.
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
/// limits. Untrusted data cannot make us allocate more than ~2 GiB.
pub fn decode(bytes: &[u8]) -> Result<RgbaImage> {
    let probe = ImageReader::new(Cursor::new(bytes)).with_guessed_format()?;
    check_dims(probe)?;
    let mut r = ImageReader::new(Cursor::new(bytes)).with_guessed_format()?;
    r.limits(limits());
    finish(r.decode())
}

/// Open and decode an image file with the same limits as [`decode`].
pub fn open(path: &Path) -> Result<RgbaImage> {
    let probe = ImageReader::open(path).with_context(|| format!("open {}", path.display()))?.with_guessed_format()?;
    check_dims(probe)?;
    let mut r = ImageReader::open(path)?.with_guessed_format()?;
    r.limits(limits());
    finish(r.decode()).with_context(|| format!("decode {}", path.display()))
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

fn finish(r: image::ImageResult<DynamicImage>) -> Result<RgbaImage> {
    Ok(r.context("image decode failed")?.into_rgba8())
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
    if s < 0.25 {
        // Fast box pre-reduction to 2× target, then a quality filter.
        let pre = imageops::thumbnail(img, (tw * 2).min(w), (th * 2).min(h));
        imageops::resize(&pre, tw, th, imageops::FilterType::CatmullRom)
    } else {
        imageops::resize(img, tw, th, imageops::FilterType::CatmullRom)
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
