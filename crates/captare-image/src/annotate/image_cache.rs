//! Decoded pixmaps of inserted images (Image shapes), so a re-render does not decode
//! every embedded PNG again. Entries are keyed by the PNG buffer's address and dropped
//! once no shape holds that buffer any more.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Weak};

use tiny_skia::Pixmap;

type Entry = (Weak<Vec<u8>>, Arc<Pixmap>);

static CACHE: Mutex<Vec<Entry>> = Mutex::new(Vec::new());

/// Decoded, premultiplied pixmap for an Image shape's PNG bytes.
pub(super) fn pixmap(png: &Arc<Vec<u8>>) -> Option<Arc<Pixmap>> {
    if let Ok(c) = CACHE.lock()
        && let Some((_, pm)) = c.iter().find(|(w, _)| w.upgrade().is_some_and(|a| Arc::ptr_eq(&a, png)))
    {
        return Some(pm.clone());
    }
    let img = match crate::encode::decode(png) {
        Ok(i) => i,
        Err(e) => {
            // Once, not at every render.
            static FAILED: AtomicUsize = AtomicUsize::new(0);
            let this = Arc::as_ptr(png) as usize;
            if FAILED.swap(this, Ordering::Relaxed) != this {
                log::warn!("an inserted image can't be drawn: {e:#}");
            }
            return None;
        }
    };
    let pm = Arc::new(crate::to_pixmap(&img)?);
    if let Ok(mut c) = CACHE.lock() {
        c.retain(|(w, _)| w.strong_count() > 0);
        c.push((Arc::downgrade(png), pm.clone()));
    }
    Some(pm)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn caches_while_referenced() {
        let png = Arc::new(crate::encode::encode_png(&image::RgbaImage::from_pixel(3, 2, image::Rgba([1, 2, 3, 255]))).unwrap());
        let a = pixmap(&png).unwrap();
        let b = pixmap(&png).unwrap();
        assert!(Arc::ptr_eq(&a, &b), "second lookup is a cache hit");
        assert_eq!((a.width(), a.height()), (3, 2));
        drop(png);
        let other = Arc::new(crate::encode::encode_png(&image::RgbaImage::new(1, 1)).unwrap());
        let _ = pixmap(&other);
        assert!(CACHE.lock().unwrap().iter().all(|(w, _)| w.strong_count() > 0), "dead entries pruned");
        assert!(pixmap(&Arc::new(vec![1, 2, 3])).is_none());
    }
}
