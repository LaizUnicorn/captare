//! Color adjustments: auto contrast, vignette, hue, color matrices, color replacement.

use super::*;

/// Stretch each channel so its 0.5% / 99.5% percentiles map to 0 / 255.
pub(super) fn auto_contrast(img: RgbaImage) -> RgbaImage {
    let mut hist = [[0u64; 256]; 3];
    let mut n = 0u64;
    for p in img.pixels() {
        if p[3] == 0 {
            continue;
        }
        n += 1;
        for c in 0..3 {
            hist[c][p[c] as usize] += 1;
        }
    }
    if n == 0 {
        return img;
    }
    let cut = n / 200;
    let mut luts = [[0u8; 256]; 3];
    for c in 0..3 {
        let mut acc = 0;
        let lo = (0..256).find(|i| {
            acc += hist[c][*i];
            acc > cut
        }).unwrap_or(0);
        acc = 0;
        let hi = (0..256).rev().find(|i| {
            acc += hist[c][*i];
            acc > cut
        }).unwrap_or(255);
        let (lo, hi) = (lo as f32, (hi as f32).max(lo as f32 + 1.0));
        for (i, v) in luts[c].iter_mut().enumerate() {
            *v = ((i as f32 - lo) / (hi - lo) * 255.0).round().clamp(0.0, 255.0) as u8;
        }
    }
    map_px(img, |p| {
        for c in 0..3 {
            p[c] = luts[c][p[c] as usize];
        }
    })
}

pub(super) fn vignette(img: RgbaImage, strength: f32, size: f32, color: Rgba) -> RgbaImage {
    let (w, h) = (img.width() as f32, img.height() as f32);
    let (cx, cy) = (w / 2.0, h / 2.0);
    let maxd = (cx * cx + cy * cy).sqrt().max(1.0);
    let s = strength.clamp(0.0, 1.0);
    let inner = size.clamp(0.0, 0.99);
    let wi = img.width() as usize;
    let mut img = img;
    img.par_chunks_mut(4).enumerate().for_each(|(i, p)| {
        let (x, y) = ((i % wi) as f32 + 0.5, (i / wi) as f32 + 0.5);
        let d = ((x - cx).powi(2) + (y - cy).powi(2)).sqrt() / maxd;
        let t = ((d - inner) / (1.0 - inner)).clamp(0.0, 1.0);
        let k = t * t * (3.0 - 2.0 * t) * s * color.0[3] as f32 / 255.0;
        for c in 0..3 {
            p[c] = (p[c] as f32 * (1.0 - k) + color.0[c] as f32 * k).round() as u8;
        }
    });
    img
}

pub(super) fn hue_rotate(img: RgbaImage, degrees: f32) -> RgbaImage {
    // Rotation in YIQ-like space via the standard hue-rotate matrix.
    let (s, c) = degrees.to_radians().sin_cos();
    let m = [
        0.213 + c * 0.787 - s * 0.213,
        0.715 - c * 0.715 - s * 0.715,
        0.072 - c * 0.072 + s * 0.928,
        0.213 - c * 0.213 + s * 0.143,
        0.715 + c * 0.285 + s * 0.140,
        0.072 - c * 0.072 - s * 0.283,
        0.213 - c * 0.213 - s * 0.787,
        0.715 - c * 0.715 + s * 0.715,
        0.072 + c * 0.928 + s * 0.072,
    ];
    map_px(img, |p| {
        let (r, g, b) = (p[0] as f32, p[1] as f32, p[2] as f32);
        p[0] = (m[0] * r + m[1] * g + m[2] * b).round().clamp(0.0, 255.0) as u8;
        p[1] = (m[3] * r + m[4] * g + m[5] * b).round().clamp(0.0, 255.0) as u8;
        p[2] = (m[6] * r + m[7] * g + m[8] * b).round().clamp(0.0, 255.0) as u8;
    })
}

/// GDI+ style 5×5 color matrix (row-vector convention, as in ShareX).
pub(super) type GdiMatrix = [[f32; 5]; 5];

pub(super) const BLACK_WHITE: GdiMatrix = [
    [1.5, 1.5, 1.5, 0.0, 0.0],
    [1.5, 1.5, 1.5, 0.0, 0.0],
    [1.5, 1.5, 1.5, 0.0, 0.0],
    [0.0, 0.0, 0.0, 1.0, 0.0],
    [-1.0, -1.0, -1.0, 0.0, 1.0],
];

pub(super) const POLAROID: GdiMatrix = [
    [1.438, -0.062, -0.062, 0.0, 0.0],
    [-0.122, 1.378, -0.122, 0.0, 0.0],
    [-0.016, -0.016, 1.483, 0.0, 0.0],
    [0.0, 0.0, 0.0, 1.0, 0.0],
    [-0.03, 0.05, -0.02, 0.0, 1.0],
];

/// Matrix input as rows of output channels: `out[c] = Σ m[c][k] * in[k] + m[c][4]`.
pub(super) trait ColorMatrix: Sync {
    fn apply(&self, i: [f32; 4]) -> [f32; 4];
}

impl ColorMatrix for GdiMatrix {
    fn apply(&self, i: [f32; 4]) -> [f32; 4] {
        // out_j = Σ_k in_k * M[k][j] + M[4][j]
        let mut o = [0f32; 4];
        for (j, oj) in o.iter_mut().enumerate() {
            *oj = i[0] * self[0][j] + i[1] * self[1][j] + i[2] * self[2][j] + i[3] * self[3][j] + self[4][j];
        }
        o
    }
}

impl ColorMatrix for [[f32; 5]; 4] {
    fn apply(&self, i: [f32; 4]) -> [f32; 4] {
        let mut o = [0f32; 4];
        for (c, oc) in o.iter_mut().enumerate() {
            let r = &self[c];
            *oc = finite(r[0], 0.0) * i[0] + finite(r[1], 0.0) * i[1] + finite(r[2], 0.0) * i[2] + finite(r[3], 0.0) * i[3] + finite(r[4], 0.0);
        }
        o
    }
}

pub(super) fn color_matrix(img: RgbaImage, m: &dyn ColorMatrix) -> RgbaImage {
    map_px(img, |p| {
        let i = [p[0] as f32 / 255.0, p[1] as f32 / 255.0, p[2] as f32 / 255.0, p[3] as f32 / 255.0];
        let o = m.apply(i);
        for c in 0..4 {
            p[c] = (o[c] * 255.0).round().clamp(0.0, 255.0) as u8;
        }
    })
}

pub(super) fn replace_color(img: RgbaImage, source: Rgba, auto: bool, target: Rgba, threshold: u32) -> RgbaImage {
    let src = if auto { img.get_pixel(0, 0).0 } else { source.0 };
    let t2 = (threshold.min(1024) as i64).pow(2);
    map_px(img, |p| {
        let close = if threshold == 0 {
            p == src
        } else {
            let d: i64 = (0..4).map(|i| (p[i] as i64 - src[i] as i64).pow(2)).sum();
            d <= t2
        };
        if close {
            p.copy_from_slice(&target.0);
        }
    })
}

pub(super) fn perceived_brightness(r: f32, g: f32, b: f32) -> f32 {
    (0.299 * r * r + 0.587 * g * g + 0.114 * b * b).sqrt()
}

pub(super) fn selective_color(img: RgbaImage, light: Rgba, dark: Rgba, palette: u32) -> RgbaImage {
    let n = palette.clamp(2, 100);
    let mut colors: Vec<(f32, [u8; 3])> = Vec::new();
    for i in 0..n {
        let t = i as f32 / (n - 1) as f32;
        let c: [u8; 3] = std::array::from_fn(|k| (light.0[k] as f32 + (dark.0[k] as f32 - light.0[k] as f32) * t).round() as u8);
        let pb = perceived_brightness(c[0] as f32, c[1] as f32, c[2] as f32).round();
        if !colors.iter().any(|(b, _)| *b == pb) {
            colors.push((pb, c));
        }
    }
    map_px(img, |p| {
        let pb = perceived_brightness(p[0] as f32, p[1] as f32, p[2] as f32);
        if let Some((_, c)) = colors.iter().min_by(|a, b| (a.0 - pb).abs().total_cmp(&(b.0 - pb).abs())) {
            p[..3].copy_from_slice(c);
        }
    })
}
