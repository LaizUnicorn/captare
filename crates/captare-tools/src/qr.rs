//! QR code generation and scanning.

use anyhow::{bail, Result};
use image::{imageops, GrayImage, Luma, Rgba, RgbaImage};
use qrcode::{Color as QrColor, EcLevel, QrCode};

/// Encode `text` as a QR code image with a 4-module quiet zone.
pub fn encode(text: &str, module_px: u32, dark: [u8; 4], light: [u8; 4]) -> Result<RgbaImage> {
    if text.is_empty() {
        bail!("nothing to encode");
    }
    let module_px = module_px.clamp(1, 64);
    let code = QrCode::with_error_correction_level(text.as_bytes(), EcLevel::M)
        .or_else(|_| QrCode::with_error_correction_level(text.as_bytes(), EcLevel::L))
        .map_err(|e| anyhow::anyhow!("text too long for a QR code: {e}"))?;
    let w = code.width() as u32;
    let quiet = 4;
    let size = (w + quiet * 2) * module_px;
    let mut img = RgbaImage::from_pixel(size, size, Rgba(light));
    let colors = code.to_colors();
    for (i, c) in colors.iter().enumerate() {
        if *c == QrColor::Dark {
            let mx = (i as u32 % w + quiet) * module_px;
            let my = (i as u32 / w + quiet) * module_px;
            for y in my..my + module_px {
                for x in mx..mx + module_px {
                    img.put_pixel(x, y, Rgba(dark));
                }
            }
        }
    }
    Ok(img)
}

fn luma(img: &RgbaImage) -> GrayImage {
    GrayImage::from_fn(img.width(), img.height(), |x, y| {
        let p = img.get_pixel(x, y).0;
        // Composite onto white so transparent backgrounds read as light.
        let a = p[3] as u32;
        let blend = |c: u8| (c as u32 * a + 255 * (255 - a)) / 255;
        let l = (blend(p[0]) * 299 + blend(p[1]) * 587 + blend(p[2]) * 114) / 1000;
        Luma([l as u8])
    })
}

fn scan(gray: &GrayImage, out: &mut Vec<String>) {
    let mut prep = rqrr::PreparedImage::prepare(gray.clone());
    for grid in prep.detect_grids() {
        match grid.decode() {
            Ok((_, content)) if !out.contains(&content) => out.push(content),
            Ok(_) => {}
            Err(e) => log::debug!("what looks like a QR code can't be read: {e}"),
        }
    }
}

/// Find and decode every QR code in an image. Tries the image as-is, inverted
/// (dark-mode codes), and upscaled (tiny codes on high-DPI captures).
pub fn decode(img: &RgbaImage) -> Vec<String> {
    let mut out = Vec::new();
    if img.width() == 0 || img.height() == 0 {
        return out;
    }
    let start = std::time::Instant::now();
    // Bound the work for huge multi-monitor screenshots.
    let mut gray = luma(img);
    let max_dim = gray.width().max(gray.height());
    if max_dim > 4096 {
        let f = 4096.0 / max_dim as f32;
        gray = imageops::resize(&gray, ((gray.width() as f32 * f) as u32).max(1), ((gray.height() as f32 * f) as u32).max(1), imageops::FilterType::Triangle);
    }
    scan(&gray, &mut out);
    if out.is_empty() {
        let mut inv = gray.clone();
        imageops::invert(&mut inv);
        scan(&inv, &mut out);
    }
    if out.is_empty() && max_dim < 1200 {
        let up = imageops::resize(&gray, gray.width() * 3, gray.height() * 3, imageops::FilterType::Nearest);
        scan(&up, &mut out);
    }
    log::debug!("{} QR codes found in {}×{} ({} ms)", out.len(), img.width(), img.height(), start.elapsed().as_millis());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let img = encode("https://example.com/äöü?x=1", 4, [0, 0, 0, 255], [255, 255, 255, 255]).unwrap();
        assert_eq!(decode(&img), vec!["https://example.com/äöü?x=1".to_string()]);
    }

    #[test]
    fn round_trip_dark_mode() {
        let img = encode("hello", 6, [255, 255, 255, 255], [20, 20, 20, 255]).unwrap();
        assert_eq!(decode(&img), vec!["hello".to_string()]);
    }

    #[test]
    fn small_module() {
        let img = encode("tiny", 1, [0, 0, 0, 255], [255, 255, 255, 255]).unwrap();
        assert_eq!(decode(&img), vec!["tiny".to_string()]);
    }

    #[test]
    fn long_thin_pictures() {
        for (w, h) in [(3, 20_000), (20_000, 3), (1, 5000)] {
            assert!(decode(&RgbaImage::new(w, h)).is_empty());
        }
    }

    #[test]
    fn empty_rejected() {
        assert!(encode("", 4, [0; 4], [255; 4]).is_err());
        assert!(decode(&RgbaImage::new(10, 10)).is_empty());
    }
}
