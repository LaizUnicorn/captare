//! Procedurally drawn application/tray icon (so the binary works before the icon theme
//! files are installed). The same design ships as `assets/icons/captare.svg`.

use image::{Rgba, RgbaImage};

/// Draw the Captare mark: an accent rounded square with a white viewfinder and aperture dot.
pub fn draw(size: u32, recording: bool) -> RgbaImage {
    let mut img = RgbaImage::new(size, size);
    let s = size as f32;
    let (c1, c2) = if recording { ([0xef, 0x44, 0x44], [0xb9, 0x1c, 0x1c]) } else { ([0x3d, 0xae, 0xe9], [0x63, 0x66, 0xf1]) };
    let r = s * 0.22;
    let inset = s * 0.04;
    for y in 0..size {
        for x in 0..size {
            let fx = x as f32 + 0.5;
            let fy = y as f32 + 0.5;
            // Rounded-rect coverage (signed distance, 1px AA).
            let qx = (fx - s / 2.0).abs() - (s / 2.0 - inset - r);
            let qy = (fy - s / 2.0).abs() - (s / 2.0 - inset - r);
            let d = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt() + qx.max(qy).min(0.0) - r;
            let cov = (0.5 - d).clamp(0.0, 1.0);
            if cov <= 0.0 {
                continue;
            }
            let t = (fx + fy) / (2.0 * s);
            let mut col = [0f32; 3];
            for i in 0..3 {
                col[i] = c1[i] as f32 * (1.0 - t) + c2[i] as f32 * t;
            }
            // Viewfinder corners.
            // Same geometry as assets/icons/captare.svg (64-unit grid: arms span 15.2–30.4
            // with square caps, 4.8 wide; dot radius 7).
            let m = s * 15.2 / 64.0;
            let len = s * 15.2 / 64.0;
            let w = (s * 4.8 / 64.0).max(1.0);
            let in_corner = |cx: f32, cy: f32, dx: f32, dy: f32| {
                let hx = (fx - cx) * dx;
                let hy = (fy - cy) * dy;
                (hx >= 0.0 && hx <= len && hy >= 0.0 && hy <= w) || (hy >= 0.0 && hy <= len && hx >= 0.0 && hx <= w)
            };
            let white = in_corner(m, m, 1.0, 1.0) || in_corner(s - m, m, -1.0, 1.0) || in_corner(m, s - m, 1.0, -1.0) || in_corner(s - m, s - m, -1.0, -1.0);
            let dot_d = ((fx - s / 2.0).powi(2) + (fy - s / 2.0).powi(2)).sqrt() - s * 7.0 / 64.0;
            let dot = (0.5 - dot_d).clamp(0.0, 1.0);
            let wmix = if white { 1.0 } else { dot };
            for c in &mut col {
                *c = *c * (1.0 - wmix) + 255.0 * wmix;
            }
            img.put_pixel(x, y, Rgba([col[0] as u8, col[1] as u8, col[2] as u8, (cov * 255.0) as u8]));
        }
    }
    img
}

/// Tray icon pixmaps at the common panel sizes (the host picks the closest), so the
/// monochrome icon stays crisp without being scaled.
#[cfg(target_os = "linux")]
pub fn tray_pixmaps(recording: bool, mono: Option<[u8; 3]>) -> Vec<ksni::Icon> {
    [16, 22, 24, 32, 44, 48, 64].into_iter().map(|s| tray_pixmap_sized(s, recording, mono)).collect()
}

#[cfg(target_os = "linux")]
fn tray_pixmap_sized(size: u32, recording: bool, mono: Option<[u8; 3]>) -> ksni::Icon {
    let img = match mono {
        Some(c) if !recording => draw_mono(size, c),
        _ => draw(size, recording),
    };
    // SNI wants ARGB32 in network byte order.
    let mut data = Vec::with_capacity(img.as_raw().len());
    for p in img.pixels() {
        data.extend_from_slice(&[p[3], p[0], p[1], p[2]]);
    }
    ksni::Icon { width: size as i32, height: size as i32, data }
}

#[cfg(any(windows, target_os = "macos"))]
pub fn tray_rgba() -> (Vec<u8>, u32, u32) {
    let img = draw(64, false);
    (img.into_raw(), 64, 64)
}

/// Window icon handed to the compositor (`xdg-toplevel-icon` on Wayland, `_NET_WM_ICON` on
/// X11) so taskbars show it even before the desktop entry is indexed.
pub fn window_icon() -> Option<std::sync::Arc<RgbaImage>> {
    static ICON: std::sync::OnceLock<std::sync::Arc<RgbaImage>> = std::sync::OnceLock::new();
    Some(ICON.get_or_init(|| std::sync::Arc::new(draw(256, false))).clone())
}

/// The monochrome tray glyph: viewfinder corners and aperture dot in `color` on a
/// transparent background (matches `assets/icons/captare-symbolic.svg`).
pub fn draw_mono(size: u32, color: [u8; 3]) -> RgbaImage {
    let mut img = RgbaImage::new(size, size);
    let s = size as f32;
    // The colored icon's mark (assets/icons/captare.svg: a 33.6-unit viewfinder with
    // 15.2-unit arms, 4.8-unit strokes and a 7-unit dot), scaled to fill 76% of the icon,
    // so both styles have the same proportions.
    let u = s * 0.76 / 33.6;
    let (m, len, w) = (s * 0.12, 15.2 * u, (4.8 * u).max(1.5));
    for y in 0..size {
        for x in 0..size {
            let (fx, fy) = (x as f32 + 0.5, y as f32 + 0.5);
            let in_corner = |cx: f32, cy: f32, dx: f32, dy: f32| {
                let hx = (fx - cx) * dx;
                let hy = (fy - cy) * dy;
                (hx >= 0.0 && hx <= len && hy >= 0.0 && hy <= w) || (hy >= 0.0 && hy <= len && hx >= 0.0 && hx <= w)
            };
            let corner = in_corner(m, m, 1.0, 1.0) || in_corner(s - m, m, -1.0, 1.0) || in_corner(m, s - m, 1.0, -1.0) || in_corner(s - m, s - m, -1.0, -1.0);
            let dot_d = ((fx - s / 2.0).powi(2) + (fy - s / 2.0).powi(2)).sqrt() - 7.0 * u;
            let a = if corner { 1.0 } else { (0.5 - dot_d).clamp(0.0, 1.0) };
            if a > 0.0 {
                img.put_pixel(x, y, Rgba([color[0], color[1], color[2], (a * 255.0) as u8]));
            }
        }
    }
    img
}
