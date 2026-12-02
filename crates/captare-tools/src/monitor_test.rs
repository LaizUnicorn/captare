//! Monitor test patterns (ShareX "Monitor test"): solid colors, gradients, checkers,
//! grids, circles and lines with adjustable colors and sizes, plus fixed calibration
//! patterns (color bars, RGB ramps, sharpness).

use image::{Rgba, RgbaImage};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Solid,
    Gradient,
    Checkers,
    Grid,
    Circles,
    Lines,
    ColorBars,
    RgbRamps,
    Sharpness,
}

impl Kind {
    pub const ALL: [Kind; 9] = [Kind::Solid, Kind::Gradient, Kind::Checkers, Kind::Grid, Kind::Circles, Kind::Lines, Kind::ColorBars, Kind::RgbRamps, Kind::Sharpness];

    pub fn label(self) -> &'static str {
        match self {
            Kind::Solid => "Solid Color",
            Kind::Gradient => "Gradient",
            Kind::Checkers => "Checkers",
            Kind::Grid => "Grid",
            Kind::Circles => "Circles",
            Kind::Lines => "Lines",
            Kind::ColorBars => "Color Bars",
            Kind::RgbRamps => "RGB Ramps",
            Kind::Sharpness => "Sharpness",
        }
    }

    /// Uses the second color.
    pub fn two_colors(self) -> bool {
        matches!(self, Kind::Gradient | Kind::Checkers | Kind::Grid | Kind::Circles | Kind::Lines)
    }

    /// Uses `size`.
    pub fn sized(self) -> bool {
        matches!(self, Kind::Checkers | Kind::Grid | Kind::Circles | Kind::Lines)
    }

    /// Uses `vertical`.
    pub fn directional(self) -> bool {
        matches!(self, Kind::Gradient | Kind::Lines)
    }
}

/// A test pattern and its settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pattern {
    pub kind: Kind,
    /// Main color (solid color, gradient start, foreground).
    pub a: [u8; 3],
    /// Second color (gradient end, background).
    pub b: [u8; 3],
    /// Cell / spacing / stripe size in pixels.
    pub size: u32,
    pub vertical: bool,
}

impl Default for Pattern {
    fn default() -> Self {
        Pattern { kind: Kind::Solid, a: [255, 255, 255], b: [0, 0, 0], size: 32, vertical: false }
    }
}

/// Named colors offered by the monitor test, as in ShareX.
pub const PALETTE: [(&str, [u8; 3]); 9] = [
    ("Black", [0, 0, 0]),
    ("White", [255, 255, 255]),
    ("Red", [255, 0, 0]),
    ("Green", [0, 255, 0]),
    ("Blue", [0, 0, 255]),
    ("Gray", [128, 128, 128]),
    ("Cyan", [0, 255, 255]),
    ("Magenta", [255, 0, 255]),
    ("Yellow", [255, 255, 0]),
];

pub const MIN_SIZE: u32 = 1;
pub const MAX_SIZE: u32 = 512;

fn px(c: [u8; 3]) -> Rgba<u8> {
    Rgba([c[0], c[1], c[2], 255])
}

fn mix(a: [u8; 3], b: [u8; 3], t: f32) -> Rgba<u8> {
    let l = |i: usize| (a[i] as f32 + (b[i] as f32 - a[i] as f32) * t).round() as u8;
    Rgba([l(0), l(1), l(2), 255])
}

/// Render `p` at `w`×`h` physical pixels.
pub fn render(p: &Pattern, w: u32, h: u32) -> RgbaImage {
    let w = w.clamp(1, 16384);
    let h = h.clamp(1, 16384);
    let size = p.size.clamp(MIN_SIZE, MAX_SIZE);
    let (a, b) = (p.a, p.b);
    let frac = |i: u32, n: u32| if n <= 1 { 0.0 } else { i as f32 / (n - 1) as f32 };
    match p.kind {
        Kind::Solid => RgbaImage::from_pixel(w, h, px(a)),
        Kind::Gradient if p.vertical => RgbaImage::from_fn(w, h, |_, y| mix(a, b, frac(y, h))),
        Kind::Gradient => RgbaImage::from_fn(w, h, |x, _| mix(a, b, frac(x, w))),
        Kind::Checkers => RgbaImage::from_fn(w, h, |x, y| if (x / size + y / size).is_multiple_of(2) { px(a) } else { px(b) }),
        Kind::Grid => RgbaImage::from_fn(w, h, |x, y| {
            // Border and center lines are red so edges, overscan and centering show.
            let edge = x == 0 || y == 0 || x == w - 1 || y == h - 1;
            let center = x == w / 2 || y == h / 2;
            if edge || center {
                Rgba([255, 0, 0, 255])
            } else if x % size == 0 || y % size == 0 {
                px(a)
            } else {
                px(b)
            }
        }),
        Kind::Circles => {
            let (cx, cy) = (w as f32 / 2.0, h as f32 / 2.0);
            let ring = (size as f32 / 8.0).clamp(1.0, 4.0);
            RgbaImage::from_fn(w, h, |x, y| {
                let d = ((x as f32 + 0.5 - cx).powi(2) + (y as f32 + 0.5 - cy).powi(2)).sqrt();
                if d % size as f32 <= ring { px(a) } else { px(b) }
            })
        }
        Kind::Lines if p.vertical => RgbaImage::from_fn(w, h, |x, _| if (x / size).is_multiple_of(2) { px(a) } else { px(b) }),
        Kind::Lines => RgbaImage::from_fn(w, h, |_, y| if (y / size).is_multiple_of(2) { px(a) } else { px(b) }),
        Kind::ColorBars => {
            const BARS: [[u8; 3]; 8] = [[192, 192, 192], [192, 192, 0], [0, 192, 192], [0, 192, 0], [192, 0, 192], [192, 0, 0], [0, 0, 192], [0, 0, 0]];
            RgbaImage::from_fn(w, h, |x, _| px(BARS[((x as u64 * 8 / w as u64) as usize).min(7)]))
        }
        Kind::RgbRamps => RgbaImage::from_fn(w, h, |x, y| {
            let v = (frac(x, w) * 255.0).round() as u8;
            match y * 4 / h {
                0 => Rgba([v, 0, 0, 255]),
                1 => Rgba([0, v, 0, 255]),
                2 => Rgba([0, 0, v, 255]),
                _ => Rgba([v, v, v, 255]),
            }
        }),
        Kind::Sharpness => RgbaImage::from_fn(w, h, |x, y| {
            // Quadrants of 1–4 px alternating lines (vertical on the left half, horizontal
            // on the right): blur or scaling shows as gray.
            let quad = (if x < w / 2 { 0 } else { 1 }) + if y < h / 2 { 0 } else { 2 };
            let period = quad + 1;
            let on = if x < w / 2 { (x / period) % 2 == 0 } else { (y / period) % 2 == 0 };
            if on { Rgba([255, 255, 255, 255]) } else { Rgba([0, 0, 0, 255]) }
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_every_kind_in_both_directions() {
        for kind in Kind::ALL {
            for vertical in [false, true] {
                let p = Pattern { kind, vertical, ..Default::default() };
                assert_eq!(render(&p, 64, 48).dimensions(), (64, 48), "{kind:?}");
            }
        }
    }

    #[test]
    fn colors_and_sizes_apply() {
        let red = Pattern { a: [255, 0, 0], ..Default::default() };
        assert_eq!(render(&red, 1, 1).get_pixel(0, 0).0, [255, 0, 0, 255]);
        let g = Pattern { kind: Kind::Gradient, a: [0, 0, 0], b: [255, 255, 255], ..Default::default() };
        let img = render(&g, 256, 1);
        assert_eq!(img.get_pixel(0, 0).0[0], 0);
        assert_eq!(img.get_pixel(255, 0).0[0], 255);
        let c = Pattern { kind: Kind::Checkers, size: 4, ..Default::default() };
        let img = render(&c, 8, 8);
        assert_eq!(img.get_pixel(0, 0).0, [255, 255, 255, 255]);
        assert_eq!(img.get_pixel(4, 0).0, [0, 0, 0, 255]);
        // Out-of-range sizes are clamped instead of dividing by zero.
        let z = Pattern { kind: Kind::Lines, size: 0, ..Default::default() };
        let _ = render(&z, 8, 8);
    }
}
