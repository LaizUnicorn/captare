//! Global upload progress, readable from any window.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

use gpui::App;

static ACTIVE: AtomicUsize = AtomicUsize::new(0);
static DONE: AtomicU64 = AtomicU64::new(0);
static TOTAL: AtomicU64 = AtomicU64::new(0);
static HOST: Mutex<String> = Mutex::new(String::new());
/// A timer redraws the bar while uploads run.
static TICKING: AtomicBool = AtomicBool::new(false);

pub fn begin(host: &str, cx: &mut App) {
    ACTIVE.fetch_add(1, Ordering::SeqCst);
    DONE.store(0, Ordering::Relaxed);
    TOTAL.store(0, Ordering::Relaxed);
    if let Ok(mut h) = HOST.lock() {
        *h = host.to_string();
    }
    cx.refresh_windows();
    if TICKING.swap(true, Ordering::SeqCst) {
        return;
    }
    cx.spawn(async move |cx| {
        let mut shown = None;
        loop {
            cx.background_executor().timer(std::time::Duration::from_millis(200)).await;
            let Some((_, fraction)) = current() else { break };
            if fraction != shown {
                shown = fraction;
                cx.update(crate::ui::main_window::redraw);
            }
        }
        TICKING.store(false, Ordering::SeqCst);
    })
    .detach();
}

/// Called from upload threads.
pub fn report(done: u64, total: u64) {
    DONE.store(done, Ordering::Relaxed);
    TOTAL.store(total, Ordering::Relaxed);
}

pub fn end(cx: &mut App) {
    let _ = ACTIVE.try_update(Ordering::SeqCst, Ordering::SeqCst, |v| Some(v.saturating_sub(1)));
    cx.refresh_windows();
}

/// `(host, fraction 0..1 or None if unknown)` while an upload runs.
pub fn current() -> Option<(String, Option<f32>)> {
    if ACTIVE.load(Ordering::SeqCst) == 0 {
        return None;
    }
    let t = TOTAL.load(Ordering::Relaxed);
    let d = DONE.load(Ordering::Relaxed);
    let host = HOST.lock().map(|h| h.clone()).unwrap_or_default();
    Some((host, (t > 0).then(|| (d as f64 / t as f64).clamp(0.0, 1.0) as f32)))
}
