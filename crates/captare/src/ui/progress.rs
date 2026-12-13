//! Global upload progress, readable from any window.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use gpui::App;

/// One running upload: its destination's name and how far it is.
struct Running {
    id: u64,
    host: String,
    done: u64,
    total: u64,
}

/// Each upload has its own entry: several running at once ("Simultaneous uploads") don't
/// overwrite each other's numbers, so the bar doesn't jump between them.
static RUNNING: Mutex<Vec<Running>> = Mutex::new(Vec::new());
static NEXT_ID: AtomicU64 = AtomicU64::new(1);
/// A timer redraws the bar while uploads run.
static TICKING: AtomicBool = AtomicBool::new(false);

/// One upload's place in the bar, from [`begin`]; give it to [`report`] and [`end`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UploadId(u64);

pub fn begin(host: &str, cx: &mut App) -> UploadId {
    let id = add(host);
    cx.refresh_windows();
    if TICKING.swap(true, Ordering::SeqCst) {
        return id;
    }
    cx.spawn(async move |cx| {
        let mut shown = None;
        loop {
            loop {
                cx.background_executor().timer(std::time::Duration::from_millis(200)).await;
                let Some((_, fraction)) = current() else { break };
                if fraction != shown {
                    shown = fraction;
                    cx.update(crate::ui::main_window::redraw);
                }
            }
            TICKING.store(false, Ordering::SeqCst);
            // An upload that began between the last look and now saw the timer still
            // running and started none: carry on for it.
            if current().is_none() || TICKING.swap(true, Ordering::SeqCst) {
                break;
            }
        }
    })
    .detach();
    id
}

fn add(host: &str) -> UploadId {
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    if let Ok(mut r) = RUNNING.lock() {
        r.push(Running { id, host: host.to_string(), done: 0, total: 0 });
    }
    UploadId(id)
}

/// Called from upload threads. `(0, 0)` starts the upload's bar over (a retry).
pub fn report(id: UploadId, done: u64, total: u64) {
    if let Ok(mut r) = RUNNING.lock()
        && let Some(u) = r.iter_mut().find(|u| u.id == id.0)
    {
        (u.done, u.total) = (done, total);
    }
}

pub fn end(id: UploadId, cx: &mut App) {
    remove(id);
    cx.refresh_windows();
}

fn remove(id: UploadId) {
    if let Ok(mut r) = RUNNING.lock() {
        r.retain(|u| u.id != id.0);
    }
}

/// `(host, fraction 0..1 or None if unknown)` while an upload runs. With several, each
/// host is named once and the fraction is of all their bytes together (uploads that
/// don't know their size yet are left out of it).
pub fn current() -> Option<(String, Option<f32>)> {
    let r = RUNNING.lock().ok()?;
    if r.is_empty() {
        return None;
    }
    let mut hosts: Vec<&str> = Vec::new();
    for u in r.iter() {
        if !hosts.contains(&u.host.as_str()) {
            hosts.push(&u.host);
        }
    }
    let (d, t) = r.iter().filter(|u| u.total > 0).fold((0u64, 0u64), |(d, t), u| (d.saturating_add(u.done.min(u.total)), t.saturating_add(u.total)));
    Some((hosts.join(", "), (t > 0).then(|| (d as f64 / t as f64).clamp(0.0, 1.0) as f32)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Two uploads at once each keep their own numbers.
    #[test]
    fn parallel_uploads_keep_their_own_numbers() {
        let a = add("Imgur");
        let b = add("Catbox");
        let c = add("Imgur");
        report(a, 50, 100);
        report(b, 0, 300);
        assert_eq!(current(), Some(("Imgur, Catbox".to_string(), Some(0.125))));
        // A retry starts its own bar over without touching the others.
        report(a, 0, 0);
        report(b, 150, 300);
        assert_eq!(current(), Some(("Imgur, Catbox".to_string(), Some(0.5))));
        remove(a);
        remove(b);
        assert_eq!(current(), Some(("Imgur".to_string(), None)));
        remove(c);
        assert_eq!(current(), None);
    }
}
