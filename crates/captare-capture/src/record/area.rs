//! Which part of the desktop a recording takes, and whether the screen the desktop shares
//! is the one asked for.

use std::collections::BTreeMap;

use anyhow::{Result, bail};
use captare_core::{Layout, Monitor, Rect};

use crate::util::rect_text;

/// `r` kept to the desktop. Fails when no monitor shows any of it: recording something else
/// instead could show what was never meant to be recorded.
pub(crate) fn on_screen(layout: &Layout, r: Rect, what: &str) -> Result<Rect> {
    if !layout.monitors.iter().any(|m| m.logical.intersect(&r).is_some()) {
        bail!("{what} ({}) is not on any monitor", rect_text(&r));
    }
    Ok(layout.clamp(&r))
}

/// The monitor holding the middle of `r`, else the one showing most of it.
pub(crate) fn monitor_of(layout: &Layout, r: Rect) -> Option<&Monitor> {
    layout.monitor_at(r.x + r.w / 2, r.y + r.h / 2).or_else(|| {
        let shown = layout.monitors.iter().filter_map(|m| Some((m.logical.intersect(&r)?.area(), m)));
        shown.max_by_key(|(area, _)| *area).map(|(_, m)| m)
    })
}

/// The stream's rectangle in logical coordinates. The ScreenCast spec gives the size in
/// compositor (logical) coordinates, and portal-wlr / -gnome / -kde do so, but
/// xdg-desktop-portal-hyprland reports a monitor's size in pixels: a stream whose size is
/// exactly a scaled monitor's pixel size (at its position, when the portal tells it) is
/// that monitor.
pub(crate) fn logical_stream_rect(layout: &Layout, stream: Rect, has_position: bool) -> Rect {
    layout
        .monitors
        .iter()
        .filter(|m| (m.physical_width as i32, m.physical_height as i32) == (stream.w, stream.h) && (m.logical.w, m.logical.h) != (stream.w, stream.h))
        .find(|m| !has_position || (m.logical.x, m.logical.y) == (stream.x, stream.y))
        .map(|m| m.logical)
        .unwrap_or(stream)
}

/// Where the shared stream is, in logical coordinates, when `target` was asked for. Without
/// a position its size has to tell: it is `target` when that has this size, else another
/// monitor that has it. `None`: the portal told nothing to go by.
pub(crate) fn stream_area(layout: &Layout, target: Option<&Monitor>, position: Option<(i32, i32)>, size: Option<(i32, i32)>) -> Option<Rect> {
    let Some((w, h)) = size else { return target.map(|m| m.logical) };
    if let Some((x, y)) = position {
        return Some(logical_stream_rect(layout, Rect::new(x, y, w, h), true));
    }
    let has_size = |m: &&Monitor| (m.logical.w, m.logical.h) == (w, h) || (m.physical_width as i32, m.physical_height as i32) == (w, h);
    if let Some(m) = target.filter(has_size).or_else(|| layout.monitors.iter().find(has_size)) {
        return Some(m.logical);
    }
    let (x, y) = target.map(|m| (m.logical.x, m.logical.y)).unwrap_or_default();
    Some(Rect::new(x, y, w, h))
}

/// Whether the shared `stream` can be recorded for `target` (the monitor asked for) and
/// `region`.
pub(crate) fn stream_fits(stream: Rect, target: Option<&Monitor>, region: Option<Rect>) -> bool {
    target.is_none_or(|m| m.logical.intersect(&stream).is_some()) && region.is_none_or(|r| r.intersect(&stream).is_some())
}

/// Update the remembered screen-cast permissions after the desktop shared a screen for
/// `key`: one for the wrong screen (`fits` is false) is forgotten, so the desktop asks
/// again. Returns whether anything changed.
pub(crate) fn remember_token(tokens: &mut BTreeMap<String, String>, key: &str, fits: bool, new: Option<String>) -> bool {
    match new {
        _ if !fits => tokens.remove(key).is_some(),
        Some(t) => tokens.insert(key.to_string(), t.clone()).as_ref() != Some(&t),
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mon(name: &str, logical: Rect, scale: f64) -> Monitor {
        Monitor {
            name: name.into(),
            description: String::new(),
            logical,
            physical_width: (logical.w as f64 * scale) as u32,
            physical_height: (logical.h as f64 * scale) as u32,
            scale,
            refresh_mhz: 0,
            primary: logical.x == 0,
        }
    }

    #[test]
    fn a_region_on_no_monitor_is_refused() {
        let one = Layout { monitors: vec![mon("A", Rect::new(0, 0, 1920, 1080), 1.0)] };
        assert!(on_screen(&one, Rect::new(5000, 0, 400, 300), "the region").is_err());
        assert_eq!(on_screen(&one, Rect::new(1800, 1000, 400, 300), "the region").unwrap(), Rect::new(1800, 1000, 120, 80));
        // Beside the smaller monitor: inside the desktop's bounding box, but on no screen.
        let two = Layout { monitors: vec![mon("A", Rect::new(0, 0, 1920, 1080), 1.0), mon("B", Rect::new(1920, 0, 800, 600), 1.0)] };
        assert!(on_screen(&two, Rect::new(2000, 700, 100, 100), "the region").is_err());
        assert!(on_screen(&Layout::default(), Rect::new(0, 0, 10, 10), "the region").is_err());
        // Its middle is on none.
        assert_eq!(monitor_of(&two, Rect::new(2000, 500, 300, 400)).map(|m| m.name.as_str()), Some("B"));
        assert_eq!(monitor_of(&two, Rect::new(5000, 0, 10, 10)), None);
    }

    #[test]
    fn another_shared_monitor_is_noticed() {
        let l = Layout { monitors: vec![mon("A", Rect::new(0, 0, 1920, 1080), 1.0), mon("B", Rect::new(1920, 0, 1280, 720), 2.0)] };
        let (a, b) = (&l.monitors[0], &l.monitors[1]);
        let on_b = Some(Rect::new(2000, 100, 101, 51));
        let fits = |target, region, position, size| stream_fits(stream_area(&l, Some(target), position, Some(size)).unwrap(), Some(target), region);
        assert!(fits(b, on_b, Some((1920, 0)), (1280, 720)));
        assert!(!fits(b, on_b, Some((0, 0)), (1920, 1080)));
        assert!(!fits(a, None, Some((1920, 0)), (1280, 720)));
        // Without a position: by the size, logical or in pixels.
        assert!(fits(b, on_b, None, (1280, 720)) && fits(b, on_b, None, (2560, 1440)));
        assert!(!fits(b, on_b, None, (1920, 1080)));
        // A size no monitor has tells nothing.
        assert!(fits(b, on_b, None, (1279, 719)));
        // Two alike: the one asked for.
        let same = Layout { monitors: vec![mon("A", Rect::new(0, 0, 1280, 720), 2.0), mon("B", Rect::new(1280, 0, 1280, 720), 2.0)] };
        assert_eq!(stream_area(&same, Some(&same.monitors[1]), None, Some((2560, 1440))), Some(same.monitors[1].logical));
        assert_eq!(stream_area(&l, Some(b), None, None), Some(b.logical));
        assert_eq!(stream_area(&l, None, None, None), None);
        // On the right monitor, but the region isn't in what is shared.
        assert!(!stream_fits(Rect::new(1920, 0, 50, 50), Some(b), on_b));
    }

    #[test]
    fn pixel_sizes_are_made_logical() {
        let layout = Layout { monitors: vec![mon("A", Rect::new(1920, 0, 1280, 720), 2.0)] };
        // xdg-desktop-portal-hyprland: pixel size at the monitor's position → its logical rect.
        assert_eq!(logical_stream_rect(&layout, Rect::new(1920, 0, 2560, 1440), true), Rect::new(1920, 0, 1280, 720));
        assert_eq!(logical_stream_rect(&layout, Rect::new(0, 0, 2560, 1440), false), Rect::new(1920, 0, 1280, 720));
        // Logical sizes (portal-wlr, -gnome, -kde) stay as they are.
        assert_eq!(logical_stream_rect(&layout, Rect::new(1920, 0, 1280, 720), true), Rect::new(1920, 0, 1280, 720));
        assert_eq!(logical_stream_rect(&layout, Rect::new(0, 0, 2560, 1440), true), Rect::new(0, 0, 2560, 1440));
    }

    #[test]
    fn only_a_fitting_screen_is_remembered() {
        let mut t = BTreeMap::from([("B".to_string(), "old".to_string())]);
        assert!(!remember_token(&mut t, "A", false, Some("wrong".into())));
        assert_eq!(t.len(), 1);
        assert!(remember_token(&mut t, "A", true, Some("new".into())) && t["A"] == "new");
        assert!(!remember_token(&mut t, "A", true, None) && t["A"] == "new");
        // A permission that leads to the wrong screen is dropped.
        assert!(remember_token(&mut t, "B", false, Some("wrong".into())));
        assert!(!t.contains_key("B"));
    }
}
