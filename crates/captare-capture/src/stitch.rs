//! Combining per-monitor captures into one image for a logical region.

use captare_core::{Layout, Monitor, Rect};
use image::imageops::{self, FilterType};
use image::RgbaImage;

use crate::MonitorShot;

fn layout_of(shots: &[MonitorShot]) -> Layout {
    Layout { monitors: shots.iter().map(|s| s.monitor.clone()).collect() }
}

/// Cut a logical `region` out of per-monitor shots and stitch the pieces into one image.
///
/// The output density is the highest scale among the monitors the region touches, so no
/// pixels from a HiDPI monitor are thrown away; parts from lower-density monitors are
/// upscaled with a Catmull-Rom filter. Areas not covered by any monitor are transparent.
pub fn stitch(shots: &[MonitorShot], region: Rect) -> RgbaImage {
    if region.is_empty() {
        return RgbaImage::new(1, 1);
    }
    // Per axis: with integer logical rectangles at a fractional scale (X11 at 1.5×) a
    // monitor's horizontal and vertical ratios differ slightly, and one shared ratio
    // would make a window that spans the monitor a pixel wider than the monitor.
    let (scale_x, scale_y) = shots
        .iter()
        .filter(|s| s.monitor.logical.intersect(&region).is_some())
        .map(|s| s.monitor.scale_xy())
        .fold((1.0f64, 1.0f64), |(ax, ay), (x, y)| (ax.max(x), ay.max(y)));
    let out_w = ((region.w as f64) * scale_x).round().max(1.0) as u32;
    let out_h = ((region.h as f64) * scale_y).round().max(1.0) as u32;

    // Fast path: the region lies on a single monitor whose scale equals the output scale.
    let touching: Vec<&MonitorShot> =
        shots.iter().filter(|s| s.monitor.logical.intersect(&region).is_some()).collect();
    if touching.len() == 1 {
        let s = touching[0];
        if let Some(src) = phys_rect(&s.monitor, &s.image, &region)
            && region.intersect(&s.monitor.logical) == Some(region) && src.w as u32 == out_w && src.h as u32 == out_h
        {
            return imageops::crop_imm(&s.image, src.x as u32, src.y as u32, src.w as u32, src.h as u32).to_image();
        }
    }

    let mut out = RgbaImage::new(out_w, out_h);
    for s in &touching {
        let Some(part) = region.intersect(&s.monitor.logical) else { continue };
        let Some(src) = phys_rect(&s.monitor, &s.image, &part) else { continue };
        let piece = imageops::crop_imm(&s.image, src.x as u32, src.y as u32, src.w as u32, src.h as u32).to_image();
        let dx = ((part.x - region.x) as f64 * scale_x).round() as i64;
        let dy = ((part.y - region.y) as f64 * scale_y).round() as i64;
        let dw = ((part.right() - region.x) as f64 * scale_x).round() as i64 - dx;
        let dh = ((part.bottom() - region.y) as f64 * scale_y).round() as i64 - dy;
        if dw <= 0 || dh <= 0 {
            continue;
        }
        let piece = if piece.width() as i64 == dw && piece.height() as i64 == dh {
            piece
        } else {
            imageops::resize(&piece, dw as u32, dh as u32, FilterType::CatmullRom)
        };
        imageops::replace(&mut out, &piece, dx, dy);
    }
    out
}

/// Physical rectangle within the monitor's image for a logical rect, using the image's
/// real dimensions (robust if the backend returned a different size than advertised).
fn phys_rect(m: &Monitor, img: &RgbaImage, r: &Rect) -> Option<Rect> {
    let mut mm = m.clone();
    mm.physical_width = img.width();
    mm.physical_height = img.height();
    mm.logical_to_physical(r)
}

/// Stitch the whole desktop (bounding box of all monitors).
pub fn stitch_all(shots: &[MonitorShot]) -> RgbaImage {
    // Windows: logical rectangles of monitors with different scaling overlap or leave gaps
    // (each is divided by its own scale), but the desktop's pixels fit together.
    #[cfg(windows)]
    if shots.windows(2).any(|w| w[0].monitor.scale != w[1].monitor.scale)
        && let Some(img) = stitch_pixels(shots, &crate::win::screen_rects())
    {
        return img;
    }
    stitch(shots, layout_of(shots).bounds())
}

/// Put every shot at its monitor's place in `rects` (name, physical rectangle). `None`
/// when they don't belong together (the monitors changed since the capture).
#[cfg(windows)]
fn stitch_pixels(shots: &[MonitorShot], rects: &[(String, Rect)]) -> Option<RgbaImage> {
    let placed: Vec<(&MonitorShot, Rect)> = shots
        .iter()
        .map(|s| {
            let r = rects.iter().find(|(n, _)| *n == s.monitor.name)?.1;
            ((r.w as u32, r.h as u32) == s.image.dimensions()).then_some((s, r))
        })
        .collect::<Option<_>>()?;
    let all = placed.iter().fold(Rect::default(), |acc, (_, r)| acc.union(r));
    if all.is_empty() {
        return None;
    }
    let mut out = RgbaImage::new(all.w as u32, all.h as u32);
    for (s, r) in placed {
        imageops::replace(&mut out, &s.image, (r.x - all.x) as i64, (r.y - all.y) as i64);
    }
    Some(out)
}

/// Split a single "whole workspace" image (as returned by the screenshot portal or
/// KWin `CaptureWorkspace`) into per-monitor shots. The image is assumed to cover
/// `layout.bounds()` uniformly; each part is resampled to the monitor's physical size.
pub fn split_workspace_image(img: &RgbaImage, layout: &Layout) -> Vec<MonitorShot> {
    let b = layout.bounds();
    if b.is_empty() || layout.monitors.is_empty() {
        return vec![MonitorShot {
            monitor: Monitor {
                name: "screen".into(),
                description: String::new(),
                logical: Rect::new(0, 0, img.width() as i32, img.height() as i32),
                physical_width: img.width(),
                physical_height: img.height(),
                scale: 1.0,
                refresh_mhz: 0,
                primary: true,
            },
            image: img.clone(),
        }];
    }
    let fx = img.width() as f64 / b.w as f64;
    let fy = img.height() as f64 / b.h as f64;
    layout
        .monitors
        .iter()
        .map(|m| {
            let x0 = (((m.logical.x - b.x) as f64) * fx).round().max(0.0) as u32;
            let y0 = (((m.logical.y - b.y) as f64) * fy).round().max(0.0) as u32;
            let x1 = ((((m.logical.right() - b.x) as f64) * fx).round() as u32).min(img.width());
            let y1 = ((((m.logical.bottom() - b.y) as f64) * fy).round() as u32).min(img.height());
            let piece = imageops::crop_imm(img, x0, y0, x1.saturating_sub(x0).max(1), y1.saturating_sub(y0).max(1)).to_image();
            let image = if piece.width() == m.physical_width && piece.height() == m.physical_height {
                piece
            } else if m.physical_width > 0 && m.physical_height > 0 {
                imageops::resize(&piece, m.physical_width, m.physical_height, FilterType::CatmullRom)
            } else {
                piece
            };
            MonitorShot { monitor: m.clone(), image }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgba;

    fn mon(name: &str, logical: Rect, scale: f64) -> Monitor {
        Monitor {
            name: name.into(),
            description: String::new(),
            logical,
            physical_width: (logical.w as f64 * scale) as u32,
            physical_height: (logical.h as f64 * scale) as u32,
            scale,
            refresh_mhz: 0,
            primary: false,
        }
    }

    fn shots() -> Vec<MonitorShot> {
        let a = mon("A", Rect::new(0, 0, 100, 50), 2.0);
        let b = mon("B", Rect::new(100, 0, 100, 80), 1.0);
        vec![
            MonitorShot { image: RgbaImage::from_pixel(200, 100, Rgba([255, 0, 0, 255])), monitor: a },
            MonitorShot { image: RgbaImage::from_pixel(100, 80, Rgba([0, 0, 255, 255])), monitor: b },
        ]
    }

    #[test]
    fn single_monitor_fast_path() {
        let img = stitch(&shots(), Rect::new(10, 10, 20, 20));
        assert_eq!(img.dimensions(), (40, 40));
        assert_eq!(img.get_pixel(0, 0), &Rgba([255, 0, 0, 255]));
    }

    #[test]
    fn spanning_mixed_dpi() {
        let img = stitch(&shots(), Rect::new(90, 0, 20, 70));
        // max scale 2.0
        assert_eq!(img.dimensions(), (40, 140));
        assert_eq!(img.get_pixel(5, 5), &Rgba([255, 0, 0, 255]));
        assert_eq!(img.get_pixel(35, 5), &Rgba([0, 0, 255, 255]));
        // below monitor A (y>=50 logical → 100 phys) on the left: transparent
        assert_eq!(img.get_pixel(5, 120)[3], 0);
    }

    #[test]
    fn fractional_x11_window_keeps_monitor_width() {
        // 1600×900 at 1.5×: logical 1067×600 (1600.5 would round to 1601 with one ratio).
        let mut m = mon("A", Rect::new(0, 0, 1067, 600), 1.5);
        m.physical_width = 1600;
        m.physical_height = 900;
        let s = vec![MonitorShot { image: RgbaImage::from_pixel(1600, 900, Rgba([9, 9, 9, 255])), monitor: m }];
        assert_eq!(stitch(&s, Rect::new(0, 0, 1067, 584)).dimensions(), (1600, 876));
    }

    #[test]
    fn whole_desktop() {
        let img = stitch_all(&shots());
        assert_eq!(img.dimensions(), (400, 160));
    }

    #[cfg(windows)]
    #[test]
    fn desktop_with_different_scaling_has_no_gap_or_overlap() {
        let shot = |name: &str, logical, scale, w, h, c| MonitorShot { image: RgbaImage::from_pixel(w, h, Rgba([c, 0, 0, 255])), monitor: mon(name, logical, scale) };
        // 100 % left, 150 % right (logical x 192 / 1.5 = 128 is inside the left one).
        let s = [shot("A", Rect::new(0, 0, 192, 108), 1.0, 192, 108, 1), shot("B", Rect::new(128, 0, 128, 72), 1.5, 192, 108, 2)];
        let rects = [("B".to_string(), Rect::new(192, 0, 192, 108)), ("A".to_string(), Rect::new(0, 0, 192, 108))];
        let img = stitch_pixels(&s, &rects).unwrap();
        assert_eq!(img.dimensions(), (384, 108));
        assert!(img.enumerate_pixels().all(|(x, _, p)| p.0 == [if x < 192 { 1 } else { 2 }, 0, 0, 255]));
        // Left of and above the main monitor: negative positions.
        let rects = [("A".to_string(), Rect::new(0, 0, 192, 108)), ("B".to_string(), Rect::new(-192, -8, 192, 108))];
        let img = stitch_pixels(&s, &rects).unwrap();
        assert_eq!((img.dimensions(), img.get_pixel(0, 0)[0], img.get_pixel(192, 8)[0]), ((384, 116), 2, 1));
        // A monitor changed meanwhile.
        assert!(stitch_pixels(&s, &rects[..1]).is_none());
    }

    #[test]
    fn split_workspace() {
        let s = shots();
        let layout = layout_of(&s);
        let whole = RgbaImage::from_pixel(400, 160, Rgba([1, 2, 3, 255]));
        let parts = split_workspace_image(&whole, &layout);
        assert_eq!(parts[0].image.dimensions(), (200, 100));
        assert_eq!(parts[1].image.dimensions(), (100, 80));
    }
}
