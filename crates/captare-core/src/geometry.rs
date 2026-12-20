//! Multi-monitor, mixed-DPI geometry.
//!
//! Coordinates come in two spaces:
//! * **Logical** - the compositor's global desktop space (what Wayland calls the logical
//!   layout, what X11 calls screen coordinates divided by the scale). Selections, window
//!   rectangles and overlay positions use this space.
//! * **Physical** - the actual pixels of one monitor's framebuffer.
//!
//! Each [`Monitor`] knows its logical rectangle and its scale, so a logical region that
//! spans monitors of different scale can be cut out of each monitor's image at that
//! monitor's native resolution and stitched together.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Rect {
    pub const fn new(x: i32, y: i32, w: i32, h: i32) -> Rect {
        Rect { x, y, w, h }
    }

    /// Rectangle spanning two points, in any order.
    pub fn from_points(a: (i32, i32), b: (i32, i32)) -> Rect {
        let (x0, x1) = (a.0.min(b.0), a.0.max(b.0));
        let (y0, y1) = (a.1.min(b.1), a.1.max(b.1));
        Rect::new(x0, y0, x1 - x0, y1 - y0)
    }

    pub fn right(&self) -> i32 {
        self.x + self.w
    }
    pub fn bottom(&self) -> i32 {
        self.y + self.h
    }
    pub fn is_empty(&self) -> bool {
        self.w <= 0 || self.h <= 0
    }
    pub fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.x && y >= self.y && x < self.right() && y < self.bottom()
    }
    pub fn area(&self) -> i64 {
        if self.is_empty() { 0 } else { self.w as i64 * self.h as i64 }
    }

    pub fn intersect(&self, o: &Rect) -> Option<Rect> {
        let x0 = self.x.max(o.x);
        let y0 = self.y.max(o.y);
        let x1 = self.right().min(o.right());
        let y1 = self.bottom().min(o.bottom());
        (x1 > x0 && y1 > y0).then(|| Rect::new(x0, y0, x1 - x0, y1 - y0))
    }

    pub fn union(&self, o: &Rect) -> Rect {
        if self.is_empty() {
            return *o;
        }
        if o.is_empty() {
            return *self;
        }
        let x0 = self.x.min(o.x);
        let y0 = self.y.min(o.y);
        Rect::new(x0, y0, self.right().max(o.right()) - x0, self.bottom().max(o.bottom()) - y0)
    }

    pub fn as_array(&self) -> [i32; 4] {
        [self.x, self.y, self.w, self.h]
    }
    pub fn from_array(a: [i32; 4]) -> Rect {
        Rect::new(a[0], a[1], a[2], a[3])
    }
}

/// One connected output.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Monitor {
    /// Connector / output name, e.g. `"DP-1"`.
    pub name: String,
    /// Model / description for display in the UI.
    pub description: String,
    /// Position and size in the global logical space. (Windows with differently scaled
    /// monitors: the desktop's pixels, see [`Monitor::units_per_window_px`].)
    pub logical: Rect,
    /// Framebuffer size in physical pixels.
    pub physical_width: u32,
    pub physical_height: u32,
    /// Fractional scale (physical / logical). 1.0, 1.25, 1.5, 2.0, …
    pub scale: f64,
    pub refresh_mhz: u32,
    pub primary: bool,
}

impl Monitor {
    /// Horizontal and vertical scale derived from the actual sizes (robust against
    /// rotated outputs and compositor rounding).
    pub fn scale_xy(&self) -> (f64, f64) {
        let sx = if self.logical.w > 0 { self.physical_width as f64 / self.logical.w as f64 } else { self.scale };
        let sy = if self.logical.h > 0 { self.physical_height as f64 / self.logical.h as f64 } else { self.scale };
        (sx, sy)
    }

    /// Units of the global logical space per pixel of a window on this monitor. 1 except on
    /// Windows with differently scaled monitors: there a window measures in its own
    /// monitor's scaling, and areas in those units would overlap or leave gaps between
    /// monitors, so the global space is the desktop's pixels.
    pub fn units_per_window_px(&self) -> f64 {
        if !cfg!(windows) {
            return 1.0;
        }
        let k = self.scale / self.scale_xy().0.max(0.01);
        // (Whole logical sizes: 3840 pixels at 175 % are 2194, not 2194.3.)
        if (k - 1.0).abs() < 0.01 { 1.0 } else { k }
    }

    /// The refresh rate in whole frames per second (59.94 Hz is 60), when the system says it.
    pub fn refresh_hz(&self) -> Option<u32> {
        (self.refresh_mhz >= 1000).then(|| (self.refresh_mhz + 500) / 1000)
    }

    /// Map a logical rectangle (global) to physical pixels within this monitor's image,
    /// clipped to the monitor. Returns `None` when they do not overlap.
    pub fn logical_to_physical(&self, r: &Rect) -> Option<Rect> {
        let part = r.intersect(&self.logical)?;
        let (sx, sy) = self.scale_xy();
        let x0 = ((part.x - self.logical.x) as f64 * sx).round() as i32;
        let y0 = ((part.y - self.logical.y) as f64 * sy).round() as i32;
        let x1 = ((part.right() - self.logical.x) as f64 * sx).round() as i32;
        let y1 = ((part.bottom() - self.logical.y) as f64 * sy).round() as i32;
        let pw = self.physical_width as i32;
        let ph = self.physical_height as i32;
        let r = Rect::from_points((x0.clamp(0, pw), y0.clamp(0, ph)), (x1.clamp(0, pw), y1.clamp(0, ph)));
        (!r.is_empty()).then_some(r)
    }
}

/// The full desktop layout.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Layout {
    pub monitors: Vec<Monitor>,
}

impl Layout {
    /// The refresh rate of the monitor showing most of `area` (the primary one without an
    /// area or when `area` is off every screen), when the system says it.
    pub fn refresh_at(&self, area: Option<Rect>) -> Option<u32> {
        let known = || self.monitors.iter().filter(|m| m.refresh_hz().is_some());
        let shown = |m: &Monitor| area.and_then(|a| a.intersect(&m.logical)).map_or(0, |r| r.w as i64 * r.h as i64);
        let best = known().filter(|m| shown(m) > 0).max_by_key(|m| shown(m));
        best.or_else(|| known().find(|m| m.primary)).or_else(|| known().next()).and_then(Monitor::refresh_hz)
    }

    /// The monitors' different refresh rates, each with the first monitor that has it.
    pub fn refresh_rates(&self) -> Vec<(u32, &Monitor)> {
        let mut out: Vec<(u32, &Monitor)> = Vec::new();
        for m in &self.monitors {
            if let Some(hz) = m.refresh_hz()
                && !out.iter().any(|(r, _)| *r == hz)
            {
                out.push((hz, m));
            }
        }
        out
    }

    /// Bounding box of all monitors in logical space.
    pub fn bounds(&self) -> Rect {
        self.monitors.iter().fold(Rect::default(), |acc, m| acc.union(&m.logical))
    }

    pub fn monitor_at(&self, x: i32, y: i32) -> Option<&Monitor> {
        self.monitors.iter().find(|m| m.logical.contains(x, y))
    }

    pub fn primary(&self) -> Option<&Monitor> {
        self.monitors.iter().find(|m| m.primary).or(self.monitors.first())
    }

    /// Highest scale among monitors a region touches; stitched output is rendered at this
    /// density so no monitor's pixels are down-sampled.
    pub fn max_scale_in(&self, r: &Rect) -> f64 {
        self.monitors
            .iter()
            .filter(|m| m.logical.intersect(r).is_some())
            .map(|m| m.scale_xy().0.max(m.scale_xy().1))
            .fold(0.0, f64::max)
            .max(1.0)
    }

    /// Clamp a logical rectangle so it lies within the union of monitors.
    pub fn clamp(&self, r: &Rect) -> Rect {
        r.intersect(&self.bounds()).unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layout() -> Layout {
        Layout {
            monitors: vec![
                Monitor {
                    name: "eDP-1".into(),
                    description: String::new(),
                    logical: Rect::new(0, 0, 1280, 800),
                    physical_width: 2560,
                    physical_height: 1600,
                    scale: 2.0,
                    refresh_mhz: 60000,
                    primary: true,
                },
                Monitor {
                    name: "DP-1".into(),
                    description: String::new(),
                    logical: Rect::new(1280, 0, 1920, 1080),
                    physical_width: 1920,
                    physical_height: 1080,
                    scale: 1.0,
                    refresh_mhz: 144000,
                    primary: false,
                },
            ],
        }
    }

    #[test]
    fn refresh_rate_of_the_recorded_monitor() {
        let mut l = layout();
        // Most of the area decides; no area or off screen: the primary monitor.
        assert_eq!(l.refresh_at(Some(Rect::new(1200, 100, 400, 100))), Some(144));
        assert_eq!(l.refresh_at(Some(Rect::new(1000, 100, 400, 100))), Some(60));
        assert_eq!(l.refresh_at(None), Some(60));
        assert_eq!(l.refresh_at(Some(Rect::new(-500, -500, 10, 10))), Some(60));
        assert_eq!(l.refresh_rates().iter().map(|(hz, m)| (*hz, m.name.as_str())).collect::<Vec<_>>(), vec![(60, "eDP-1"), (144, "DP-1")]);
        // 59.94 Hz records at 60; a monitor whose rate is unknown is passed over.
        l.monitors[0].refresh_mhz = 59940;
        l.monitors[1].refresh_mhz = 0;
        assert_eq!(l.refresh_at(Some(Rect::new(1300, 0, 100, 100))), Some(60));
        assert_eq!(l.refresh_rates().len(), 1);
        l.monitors[0].refresh_mhz = 0;
        assert_eq!(l.refresh_at(None), None);
    }

    #[test]
    fn mapping_mixed_dpi() {
        let l = layout();
        let sel = Rect::new(1200, 100, 200, 100); // spans both
        let a = l.monitors[0].logical_to_physical(&sel).unwrap();
        assert_eq!(a, Rect::new(2400, 200, 160, 200));
        let b = l.monitors[1].logical_to_physical(&sel).unwrap();
        assert_eq!(b, Rect::new(0, 100, 120, 100));
        assert_eq!(l.max_scale_in(&sel), 2.0);
        assert_eq!(l.bounds(), Rect::new(0, 0, 3200, 1080));
        assert_eq!(l.monitor_at(1500, 50).unwrap().name, "DP-1");
    }

    #[test]
    fn fractional_scale() {
        let m = Monitor {
            name: "x".into(),
            description: String::new(),
            logical: Rect::new(0, 0, 2048, 1152),
            physical_width: 2560,
            physical_height: 1440,
            scale: 1.25,
            refresh_mhz: 0,
            primary: true,
        };
        assert_eq!(m.logical_to_physical(&Rect::new(100, 100, 400, 400)).unwrap(), Rect::new(125, 125, 500, 500));
    }
}
