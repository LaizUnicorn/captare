//! Conversions between `image` buffers and gpui render images.

use std::sync::Arc;

use gpui::RenderImage;
use image::RgbaImage;

/// gpui expects BGRA frames. Swaps channels into a new buffer.
pub fn to_render(img: &RgbaImage) -> Arc<RenderImage> {
    into_render(img.clone())
}

/// Same as [`to_render`] but consumes the buffer (no copy).
pub fn into_render(mut buf: RgbaImage) -> Arc<RenderImage> {
    for p in buf.pixels_mut() {
        p.0.swap(0, 2);
    }
    Arc::new(RenderImage::new(vec![image::Frame::new(buf)]))
}

/// Mask an image with a polygon (image pixel coordinates): outside → transparent black, so
/// nothing of the screen stays under the transparency in a saved, copied or uploaded picture.
pub fn mask_polygon(img: &mut RgbaImage, poly: &[(f32, f32)]) {
    if poly.len() < 3 {
        return;
    }
    let (w, h) = img.dimensions();
    // Scanline even-odd fill, one row at a time.
    let mut xs: Vec<f32> = Vec::with_capacity(poly.len());
    for y in 0..h {
        let fy = y as f32 + 0.5;
        xs.clear();
        for i in 0..poly.len() {
            let (x0, y0) = poly[i];
            let (x1, y1) = poly[(i + 1) % poly.len()];
            if (y0 <= fy && y1 > fy) || (y1 <= fy && y0 > fy) {
                xs.push(x0 + (fy - y0) / (y1 - y0) * (x1 - x0));
            }
        }
        xs.sort_by(|a, b| a.total_cmp(b));
        let mut inside = vec![false; w as usize];
        for pair in xs.chunks(2) {
            if let [a, b] = pair {
                let a = a.max(0.0).round() as usize;
                let b = (b.min(w as f32)).round() as usize;
                for v in inside.iter_mut().take(b).skip(a) {
                    *v = true;
                }
            }
        }
        for (x, inside) in inside.iter().enumerate() {
            if !inside {
                img.get_pixel_mut(x as u32, y).0 = [0; 4];
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use captare_core::config::ImageFormat;
    use captare_image::encode::{decode, encode, EncodeOptions};

    #[test]
    fn nothing_of_the_screen_is_saved_outside_a_shape() {
        let screen = image::Rgba([200, 30, 90, 255]);
        let mut img = RgbaImage::from_pixel(20, 20, screen);
        mask_polygon(&mut img, &[(10.0, 0.0), (20.0, 10.0), (10.0, 20.0), (0.0, 10.0)]);
        // The formats that keep transparency keep the colour under it too.
        for format in [ImageFormat::Png, ImageFormat::Webp, ImageFormat::Tiff] {
            let file = encode(&img, &EncodeOptions { format, ..Default::default() }).unwrap();
            let saved = decode(&file).unwrap();
            assert_eq!(*saved.get_pixel(10, 10), screen, "{format:?} inside");
            assert_eq!(saved.get_pixel(0, 0).0, [0; 4], "{format:?} outside");
        }
    }
}
