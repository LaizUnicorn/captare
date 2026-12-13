//! A size-bounded store for the pictures a window shows from files.
//!
//! Without one, gpui keeps every picture it ever decoded for the whole run (a History
//! window scrolled through, the full captures opened in the preview). Each window that
//! shows files gets one of these: the pictures it no longer shows go once it holds more
//! than its budget, and all of them go when the window closes.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{App, AppContext as _, Entity, ImageCache, ImageCacheError, ImageCacheItem, RenderImage, Resource, Window};

/// A picture drawn within this time is still on screen: never let go of it.
const IN_USE: Duration = Duration::from_secs(1);
/// Over budget, look for pictures to let go of at most this often (only while drawing).
const TRIM_EVERY: Duration = Duration::from_millis(500);

/// Budget of a long-lived window (Home, History): thumbnails plus a full picture or two.
pub const WINDOW_BUDGET: usize = 160 << 20;

struct Slot {
    item: ImageCacheItem,
    used: Instant,
    /// Decoded size once loaded (0 for a picture that couldn't be read).
    bytes: Option<usize>,
}

/// An [`ImageCache`] that keeps the pictures drawn most recently, up to a byte budget.
pub struct BoundedImageCache {
    slots: HashMap<Resource, Slot>,
    budget: usize,
    total: usize,
    last_trim: Option<Instant>,
}

impl BoundedImageCache {
    /// A cache for one window; its pictures are freed when the entity is dropped (keep it
    /// in the window's view).
    pub fn new(budget: usize, cx: &mut App) -> Entity<Self> {
        let e = cx.new(|_| BoundedImageCache { slots: HashMap::new(), budget, total: 0, last_trim: None });
        cx.observe_release(&e, |cache, cx| {
            for (_, slot) in cache.slots.drain() {
                if let Some(Ok(image)) = slot.item.get() {
                    cx.drop_image(image, None);
                }
            }
        })
        .detach();
        e
    }

    fn trim(&mut self, now: Instant, window: &mut Window, cx: &mut App) {
        self.last_trim = Some(now);
        let victims = victims(self.slots.iter().map(|(k, s)| (k.clone(), s.used, s.bytes)), self.total, self.budget, now);
        for key in victims {
            if let Some(slot) = self.slots.remove(&key) {
                self.total -= slot.bytes.unwrap_or(0);
                if let Some(Ok(image)) = slot.item.get() {
                    cx.drop_image(image, Some(window));
                }
            }
        }
    }
}

impl ImageCache for BoundedImageCache {
    fn load(&mut self, resource: &Resource, window: &mut Window, cx: &mut App) -> Option<Result<Arc<RenderImage>, ImageCacheError>> {
        let now = Instant::now();
        if !self.slots.contains_key(resource) {
            self.slots.insert(resource.clone(), Slot { item: ImageCacheItem::new(resource, cx), used: now, bytes: None });
        }
        let slot = self.slots.get_mut(resource)?;
        slot.used = now;
        let result = slot.item.use_image(window);
        if slot.bytes.is_none()
            && let Some(r) = &result
        {
            let bytes = r.as_ref().map(|i| image_bytes(i)).unwrap_or(0);
            slot.bytes = Some(bytes);
            self.total += bytes;
        }
        if self.total > self.budget && self.last_trim.is_none_or(|t| now.duration_since(t) >= TRIM_EVERY) {
            self.trim(now, window, cx);
        }
        result
    }
}

/// Decoded size of all frames.
fn image_bytes(i: &RenderImage) -> usize {
    (0..i.frame_count())
        .map(|f| {
            let s = i.size(f);
            s.width.0.max(0) as usize * s.height.0.max(0) as usize * 4
        })
        .sum()
}

/// The pictures to let go of, least recently drawn first, until `total` fits `budget`:
/// only loaded ones, and none drawn within [`IN_USE`] of `now`.
fn victims<K>(slots: impl Iterator<Item = (K, Instant, Option<usize>)>, total: usize, budget: usize, now: Instant) -> Vec<K> {
    let mut old: Vec<(K, Instant, usize)> = slots.filter_map(|(k, used, bytes)| bytes.filter(|_| now.duration_since(used) >= IN_USE).map(|b| (k, used, b))).collect();
    old.sort_by_key(|(_, used, _)| *used);
    let mut total = total;
    let mut out = Vec::new();
    for (k, _, b) in old {
        if total <= budget {
            break;
        }
        total -= b;
        out.push(k);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_oldest_pictures_go_first_and_shown_ones_stay() {
        let now = Instant::now();
        let ago = |s: u64| now - Duration::from_secs(s);
        let slots = vec![("shown", now, Some(50)), ("old", ago(30), Some(40)), ("older", ago(60), Some(40)), ("loading", ago(90), None)];
        // 130 held, 60 allowed: the two oldest loaded ones go, the one on screen stays.
        assert_eq!(victims(slots.clone().into_iter(), 130, 60, now), vec!["older", "old"]);
        assert_eq!(victims(slots.clone().into_iter(), 130, 95, now), vec!["older"]);
        assert!(victims(slots.into_iter(), 130, 200, now).is_empty());
        // Everything on screen: nothing goes, even over budget.
        assert!(victims(vec![("a", now, Some(500))].into_iter(), 500, 10, now).is_empty());
    }
}
