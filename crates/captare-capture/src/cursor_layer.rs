//! The mouse cursor of a capture as a layer of its own, so a frozen screen grabbed without
//! the cursor can show it, or not, until the capture is taken.
//!
//! The layer holds the pixels a grab with the cursor has that one without hasn't, near the
//! pointer: put back over the grab without the cursor they give what a grab with it shows,
//! on every backend, drawn by the desktop as it draws it.

use captare_core::Rect;
use image::{Rgba, RgbaImage};

use crate::MonitorShot;

/// How far from the pointer (in logical pixels) the cursor's picture is looked for. Large
/// cursors (accessibility sizes) reach about 128.
const REACH: f64 = 160.0;

/// The mouse cursor of a capture: its pixels (transparent where the screen shows through)
/// and where they go in monitor `monitor`'s picture.
#[derive(Clone, Debug, PartialEq)]
pub struct CursorLayer {
    /// Index of the monitor in the capture's shots.
    pub monitor: usize,
    /// Where the pixels go, in that monitor's picture.
    pub rect: Rect,
    pub image: RgbaImage,
}

/// The pixels of `with` (a grab with the cursor) that `without` doesn't have, within
/// `reach` pixels of `pointer` (in the pictures' pixels). `None` when there are none (the
/// cursor is hidden) or the pictures differ in size.
pub fn diff(without: &RgbaImage, with: &RgbaImage, pointer: (f64, f64), reach: f64) -> Option<(Rect, RgbaImage)> {
    if without.dimensions() != with.dimensions() || without.width() == 0 || without.height() == 0 {
        return None;
    }
    let (w, h) = (without.width() as i64, without.height() as i64);
    let clamp = |v: f64, max: i64| (v.floor() as i64).clamp(0, max);
    let (x0, y0) = (clamp(pointer.0 - reach, w), clamp(pointer.1 - reach, h));
    let (x1, y1) = (clamp(pointer.0 + reach + 1.0, w), clamp(pointer.1 + reach + 1.0, h));
    let (mut lx, mut ly, mut hx, mut hy) = (i64::MAX, i64::MAX, i64::MIN, i64::MIN);
    for y in y0..y1 {
        for x in x0..x1 {
            if without.get_pixel(x as u32, y as u32) != with.get_pixel(x as u32, y as u32) {
                (lx, ly, hx, hy) = (lx.min(x), ly.min(y), hx.max(x), hy.max(y));
            }
        }
    }
    if lx > hx {
        return None;
    }
    let rect = Rect::new(lx as i32, ly as i32, (hx - lx + 1) as i32, (hy - ly + 1) as i32);
    let mut out = RgbaImage::new(rect.w as u32, rect.h as u32);
    for (x, y, p) in out.enumerate_pixels_mut() {
        let (sx, sy) = (rect.x as u32 + x, rect.y as u32 + y);
        let c = *with.get_pixel(sx, sy);
        if c != *without.get_pixel(sx, sy) {
            *p = c;
        }
    }
    Some((rect, out))
}

/// Where the pointer at `at` (global logical) is: the index of its monitor in `shots` and
/// its place in that monitor's picture.
pub fn locate(shots: &[MonitorShot], at: (i32, i32)) -> Option<(usize, (f64, f64), f64)> {
    let i = shots.iter().position(|s| s.monitor.logical.contains(at.0, at.1))?;
    let s = &shots[i];
    let (sx, sy) = s.monitor.scale_xy();
    let (ix, iy) = (s.image.width() as f64 / s.monitor.physical_width.max(1) as f64, s.image.height() as f64 / s.monitor.physical_height.max(1) as f64);
    let px = (at.0 - s.monitor.logical.x) as f64 * sx * ix;
    let py = (at.1 - s.monitor.logical.y) as f64 * sy * iy;
    Some((i, (px, py), REACH * sx.max(sy) * ix.max(iy)))
}

/// Put the cursor's pixels into `image` (the picture of its monitor).
pub fn apply(image: &mut RgbaImage, layer: &CursorLayer) {
    for (x, y, p) in layer.image.enumerate_pixels() {
        if p[3] == 0 {
            continue;
        }
        let (tx, ty) = (layer.rect.x as i64 + x as i64, layer.rect.y as i64 + y as i64);
        if tx >= 0 && ty >= 0 && (tx as u32) < image.width() && (ty as u32) < image.height() {
            image.put_pixel(tx as u32, ty as u32, Rgba(p.0));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use captare_core::Monitor;

    fn shot(x: i32, w: u32, scale: f64) -> MonitorShot {
        let (pw, ph) = ((w as f64 * scale) as u32, (100.0 * scale) as u32);
        let monitor = Monitor {
            name: "M".into(),
            description: String::new(),
            logical: Rect::new(x, 0, w as i32, 100),
            physical_width: pw,
            physical_height: ph,
            scale,
            refresh_mhz: 60_000,
            primary: x == 0,
        };
        MonitorShot { monitor, image: RgbaImage::from_pixel(pw, ph, Rgba([10, 20, 30, 255])) }
    }

    #[test]
    fn the_cursor_is_what_the_grab_with_it_adds() {
        let without = RgbaImage::from_pixel(40, 30, Rgba([1, 2, 3, 255]));
        let mut with = without.clone();
        for (x, y) in [(10, 10), (11, 10), (10, 11), (12, 13)] {
            with.put_pixel(x, y, Rgba([255, 255, 255, 255]));
        }
        // Something else that changed, far from the pointer, is not the cursor.
        with.put_pixel(39, 29, Rgba([9, 9, 9, 255]));
        let (rect, img) = diff(&without, &with, (10.0, 10.0), 5.0).unwrap();
        assert_eq!(rect, Rect::new(10, 10, 3, 4));
        assert_eq!(img.get_pixel(0, 0)[3], 255);
        assert_eq!(img.get_pixel(1, 1)[3], 0, "the screen shows through where nothing changed");
        let mut back = without.clone();
        apply(&mut back, &CursorLayer { monitor: 0, rect, image: img });
        let mut expected = with.clone();
        expected.put_pixel(39, 29, Rgba([1, 2, 3, 255]));
        assert_eq!(back, expected, "put back, it gives the grab with the cursor");
        assert!(diff(&without, &without, (10.0, 10.0), 5.0).is_none(), "a hidden cursor adds nothing");
        assert!(diff(&without, &RgbaImage::new(4, 4), (1.0, 1.0), 5.0).is_none());
    }

    #[test]
    fn the_pointer_is_found_in_its_monitors_pixels() {
        let shots = [shot(0, 200, 1.0), shot(200, 100, 2.0)];
        let (i, at, reach) = locate(&shots, (250, 40)).unwrap();
        assert_eq!((i, at), (1, (100.0, 80.0)));
        assert_eq!(reach, REACH * 2.0);
        assert!(locate(&shots, (-5, 0)).is_none());
    }
}
