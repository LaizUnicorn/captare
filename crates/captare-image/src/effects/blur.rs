//! Blur, pixelate, median and convolution filters. The blur is a three-pass box blur
//! (a close Gaussian approximation) on premultiplied pixels.

use super::*;

pub(super) fn motion_blur(img: &RgbaImage, distance: u32, angle: f32) -> RgbaImage {
    let d = distance.min(500) as i32;
    if d < 1 {
        return img.clone();
    }
    let (s, c) = angle.to_radians().sin_cos();
    let Some(pm) = to_pixmap(img) else { return img.clone() };
    let src = pm.data();
    let (w, h) = (img.width() as i32, img.height() as i32);
    let mut out = vec![0u8; src.len()];
    let taps: Vec<(i32, i32)> = (-d..=d).map(|t| ((t as f32 * c * 0.5).round() as i32, (t as f32 * s * 0.5).round() as i32)).collect();
    let n = taps.len() as u32;
    out.par_chunks_mut(w as usize * 4).enumerate().for_each(|(y, row)| {
        for x in 0..w {
            let mut acc = [0u32; 4];
            for (dx, dy) in &taps {
                let sx = (x + dx).clamp(0, w - 1);
                let sy = (y as i32 + dy).clamp(0, h - 1);
                let o = ((sy * w + sx) * 4) as usize;
                for k in 0..4 {
                    acc[k] += src[o + k] as u32;
                }
            }
            for k in 0..4 {
                row[x as usize * 4 + k] = (acc[k] / n) as u8;
            }
        }
    });
    let size = tiny_skia::IntSize::from_wh(w as u32, h as u32).expect("non-zero");
    match Pixmap::from_vec(out, size) {
        Some(p) => from_pixmap(&p),
        None => img.clone(),
    }
}

pub(super) fn median(img: &RgbaImage, r: u32) -> RgbaImage {
    let r = r as i32;
    let (w, h) = (img.width() as i32, img.height() as i32);
    let src = img.as_raw();
    let mut out = img.clone();
    out.par_chunks_mut(w as usize * 4).enumerate().for_each(|(y, row)| {
        let mut buf: [Vec<u8>; 3] = [Vec::new(), Vec::new(), Vec::new()];
        for x in 0..w {
            for b in &mut buf {
                b.clear();
            }
            for dy in -r..=r {
                let sy = (y as i32 + dy).clamp(0, h - 1);
                for dx in -r..=r {
                    let sx = (x + dx).clamp(0, w - 1);
                    let o = ((sy * w + sx) * 4) as usize;
                    for c in 0..3 {
                        buf[c].push(src[o + c]);
                    }
                }
            }
            for c in 0..3 {
                let mid = buf[c].len() / 2;
                let (_, m, _) = buf[c].select_nth_unstable(mid);
                row[x as usize * 4 + c] = *m;
            }
        }
    });
    out
}

/// Box sizes approximating a Gaussian with standard deviation `sigma` in three passes.
pub(super) fn box_sizes(sigma: f32) -> [usize; 3] {
    let n = 3.0f32;
    let w_ideal = (12.0 * sigma * sigma / n + 1.0).sqrt();
    let mut wl = w_ideal.floor() as i32;
    if wl % 2 == 0 {
        wl -= 1;
    }
    let wu = wl + 2;
    let m_ideal = (12.0 * sigma * sigma - n * (wl * wl) as f32 - 4.0 * n * wl as f32 - 3.0 * n) / (-4.0 * wl as f32 - 4.0);
    let m = m_ideal.round() as i32;
    let mut out = [0usize; 3];
    for (i, o) in out.iter_mut().enumerate() {
        let size = if (i as i32) < m { wl } else { wu };
        *o = ((size.max(1) - 1) / 2) as usize;
    }
    out
}

/// One horizontal box-blur pass of radius `r` over premultiplied RGBA rows.
pub(super) fn box_blur_h(src: &[u8], dst: &mut [u8], w: usize, r: usize) {
    if r == 0 {
        dst.copy_from_slice(src);
        return;
    }
    let div = (2 * r + 1) as u32;
    dst.par_chunks_mut(w * 4).zip(src.par_chunks(w * 4)).for_each(|(out, row)| {
        let px = |i: isize| -> usize { i.clamp(0, w as isize - 1) as usize * 4 };
        let mut acc = [0u32; 4];
        for i in -(r as isize)..=(r as isize) {
            let p = px(i);
            for c in 0..4 {
                acc[c] += row[p + c] as u32;
            }
        }
        for x in 0..w {
            for c in 0..4 {
                out[x * 4 + c] = ((acc[c] + div / 2) / div) as u8;
            }
            let add = px(x as isize + r as isize + 1);
            let sub = px(x as isize - r as isize);
            for c in 0..4 {
                acc[c] = acc[c] + row[add + c] as u32 - row[sub + c] as u32;
            }
        }
    });
}

pub(super) fn transpose(src: &[u8], w: usize, h: usize) -> Vec<u8> {
    let mut out = vec![0u8; src.len()];
    out.par_chunks_mut(h * 4).enumerate().for_each(|(x, col)| {
        for y in 0..h {
            let s = (y * w + x) * 4;
            col[y * 4..y * 4 + 4].copy_from_slice(&src[s..s + 4]);
        }
    });
    out
}

pub(super) fn blur_premul(data: &mut Vec<u8>, w: usize, h: usize, sigma: f32) {
    let boxes = box_sizes(sigma);
    let mut tmp = vec![0u8; data.len()];
    for r in boxes {
        box_blur_h(data, &mut tmp, w, r.min(w));
        std::mem::swap(data, &mut tmp);
    }
    let mut t = transpose(data, w, h);
    let mut tmp = vec![0u8; t.len()];
    for r in boxes {
        box_blur_h(&t, &mut tmp, h, r.min(h));
        std::mem::swap(&mut t, &mut tmp);
    }
    *data = transpose(&t, h, w);
}

/// Gaussian-like blur. `radius` is roughly twice the standard deviation.
pub fn blur(img: &RgbaImage, radius: f32) -> RgbaImage {
    let radius = finite(radius, 0.0).clamp(0.0, 1000.0);
    let (w, h) = img.dimensions();
    if radius < 0.5 || w == 0 || h == 0 {
        return img.clone();
    }
    let Some(pm) = to_pixmap(img) else { return img.clone() };
    let mut data = pm.data().to_vec();
    blur_premul(&mut data, w as usize, h as usize, radius / 2.0);
    let size = tiny_skia::IntSize::from_wh(w, h).expect("non-zero");
    let pm = Pixmap::from_vec(data, size).expect("size matches");
    from_pixmap(&pm)
}

/// Blur a premultiplied pixmap in place (same radius semantics as [`blur`]).
pub(crate) fn blur_pixmap(pm: &mut Pixmap, radius: f32) {
    let radius = finite(radius, 0.0).clamp(0.0, 1000.0);
    if radius < 0.5 {
        return;
    }
    let (w, h) = (pm.width() as usize, pm.height() as usize);
    let mut data = pm.data().to_vec();
    blur_premul(&mut data, w, h, radius / 2.0);
    pm.data_mut().copy_from_slice(&data);
}

/// Replace each `size`×`size` block with its average color.
#[allow(clippy::manual_checked_ops)]
pub fn pixelate(img: &RgbaImage, size: u32) -> RgbaImage {
    let (w, h) = img.dimensions();
    let size = size.clamp(1, w.max(h).max(1));
    if size == 1 || w == 0 || h == 0 {
        return img.clone();
    }
    let mut out = img.clone();
    let stride = w as usize * 4;
    let src = img.as_raw();
    out.par_chunks_mut(stride * size as usize).enumerate().for_each(|(by, band)| {
        let y0 = by as u32 * size;
        let bh = band.len() / stride;
        let mut bx = 0;
        while bx < w {
            let bw = size.min(w - bx);
            let mut acc = [0u64; 4];
            for y in 0..bh {
                for x in bx..bx + bw {
                    let i = ((y0 as usize + y) * w as usize + x as usize) * 4;
                    let a = src[i + 3] as u64;
                    acc[0] += src[i] as u64 * a;
                    acc[1] += src[i + 1] as u64 * a;
                    acc[2] += src[i + 2] as u64 * a;
                    acc[3] += a;
                }
            }
            let n = (bw as u64) * bh as u64;
            let px = if acc[3] == 0 {
                [0, 0, 0, 0]
            } else {
                [
                    (acc[0] / acc[3]) as u8,
                    (acc[1] / acc[3]) as u8,
                    (acc[2] / acc[3]) as u8,
                    (acc[3] / n) as u8,
                ]
            };
            for y in 0..bh {
                for x in bx..bx + bw {
                    let i = y * stride + x as usize * 4;
                    band[i..i + 4].copy_from_slice(&px);
                }
            }
            bx += size;
        }
    });
    out
}

/// 3×3 convolution on RGB (alpha preserved), edges clamped.
///
/// The colour of a see-through neighbour counts only as far as it is opaque (premultiplied);
/// the rest is filled with the centre pixel, the way the image edge is clamped, so hidden
/// colour behind transparent padding never bleeds in as a dark fringe.
pub(super) fn convolve3(img: &RgbaImage, k: [f32; 9], div: f32, bias: f32) -> RgbaImage {
    let (w, h) = img.dimensions();
    let src = img.as_raw();
    let mut out = img.clone();
    let stride = w as usize * 4;
    out.par_chunks_mut(stride).enumerate().for_each(|(y, row)| {
        for x in 0..w as usize {
            let ci = y * stride + x * 4;
            let centre = [src[ci] as f32, src[ci + 1] as f32, src[ci + 2] as f32];
            let mut acc = [0f32; 3];
            for ky in 0..3 {
                let sy = (y as isize + ky as isize - 1).clamp(0, h as isize - 1) as usize;
                for kx in 0..3 {
                    let sx = (x as isize + kx as isize - 1).clamp(0, w as isize - 1) as usize;
                    let i = sy * stride + sx * 4;
                    let kv = k[ky * 3 + kx];
                    let a = src[i + 3] as f32 / 255.0;
                    for c in 0..3 {
                        acc[c] += (src[i + c] as f32 * a + centre[c] * (1.0 - a)) * kv;
                    }
                }
            }
            for c in 0..3 {
                row[x * 4 + c] = (acc[c] / div + bias).round().clamp(0.0, 255.0) as u8;
            }
        }
    });
    out
}

/// True separable Gaussian blur (radius = kernel half-width, sigma = radius / 3).
pub(super) fn gaussian_blur(img: &RgbaImage, radius: u32) -> RgbaImage {
    let r = radius.min(512) as usize;
    if r == 0 {
        return img.clone();
    }
    let sigma = (r as f32 / 3.0).max(0.5);
    let kernel: Vec<f32> = {
        let k: Vec<f32> = (0..=2 * r).map(|i| (-((i as f32 - r as f32).powi(2)) / (2.0 * sigma * sigma)).exp()).collect();
        let sum: f32 = k.iter().sum();
        k.into_iter().map(|v| v / sum).collect()
    };
    let Some(pm) = to_pixmap(img) else { return img.clone() };
    let (w, h) = (img.width() as usize, img.height() as usize);
    let src = pm.data();
    let pass = |src: &[u8], w: usize, h: usize| -> Vec<u8> {
        let mut out = vec![0u8; src.len()];
        out.par_chunks_mut(w * 4).enumerate().for_each(|(y, row)| {
            for x in 0..w {
                let mut acc = [0f32; 4];
                for (i, kv) in kernel.iter().enumerate() {
                    let sx = (x as isize + i as isize - r as isize).clamp(0, w as isize - 1) as usize;
                    let o = (y * w + sx) * 4;
                    for c in 0..4 {
                        acc[c] += src[o + c] as f32 * kv;
                    }
                }
                for c in 0..4 {
                    row[x * 4 + c] = acc[c].round().clamp(0.0, 255.0) as u8;
                }
            }
        });
        let _ = h;
        out
    };
    let a = pass(src, w, h);
    let t = transpose(&a, w, h);
    let b = pass(&t, h, w);
    let data = transpose(&b, h, w);
    let size = tiny_skia::IntSize::from_wh(w as u32, h as u32).expect("non-zero");
    match Pixmap::from_vec(data, size) {
        Some(p) => from_pixmap(&p),
        None => img.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn convolve3_ignores_colour_under_transparency() {
        // An opaque grey square on transparent padding whose hidden colour is black.
        let mut img = RgbaImage::from_pixel(6, 6, image::Rgba([0, 0, 0, 0]));
        for y in 2..4 {
            for x in 2..4 {
                img.put_pixel(x, y, image::Rgba([200, 200, 200, 255]));
            }
        }
        let smooth = convolve3(&img, [1.0; 9], 9.0, 0.0);
        let sharpen = convolve3(&img, [0.0, -2.0, 0.0, -2.0, 11.0, -2.0, 0.0, -2.0, 0.0], 3.0, 0.0);
        for out in [&smooth, &sharpen] {
            for y in 2..4 {
                for x in 2..4 {
                    assert_eq!(out.get_pixel(x, y).0, [200, 200, 200, 255], "no fringe at {x},{y}");
                }
            }
            assert_eq!(out.get_pixel(0, 0).0[3], 0, "alpha kept");
        }
        // Half-opaque neighbours count half.
        let mut img = RgbaImage::from_pixel(3, 1, image::Rgba([100, 100, 100, 255]));
        img.put_pixel(0, 0, image::Rgba([10, 10, 10, 0]));
        img.put_pixel(2, 0, image::Rgba([250, 250, 250, 255]));
        let out = convolve3(&img, [0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 0.0, 0.0, 0.0], 3.0, 0.0);
        assert_eq!(out.get_pixel(1, 0).0, [150, 150, 150, 255]);
    }
}
