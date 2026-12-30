//! Global progress of uploads and saves: the bar in the main window's sidebar (uploads),
//! and a notification for what is expected to take a while.

use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use captare_capture::taskbar::Progress;
use captare_core::config::{NotificationSettings, ProgressNotification};
use gpui::App;

use crate::i18n::tr;
use crate::state::AppState;
use crate::ui::widgets::human_size;

/// One running upload (its destination's name) or save (no destination), and how far it is.
struct Running {
    id: u64,
    /// `None`: a save.
    host: Option<String>,
    what: String,
    done: u64,
    total: u64,
    begun: Instant,
    /// How to tell about it when it takes a while (`None`: don't).
    notify: Option<NotificationSettings>,
    /// It is in the notification.
    told: bool,
    /// Set to stop this upload alone.
    stop: Arc<AtomicBool>,
}

/// Each upload has its own entry: several running at once ("Simultaneous uploads") don't
/// overwrite each other's numbers, so the bar doesn't jump between them.
static RUNNING: Mutex<Vec<Running>> = Mutex::new(Vec::new());
static NEXT_ID: AtomicU64 = AtomicU64::new(1);
/// A timer redraws the bar while uploads run.
static TICKING: AtomicBool = AtomicBool::new(false);

/// How long work runs before anything is said about it.
const FIRST_LOOK: Duration = Duration::from_secs(1);
/// Work with at least this long to go is told about; without numbers, work that already
/// took this long.
const LONG: Duration = Duration::from_secs(2);

/// One upload's place in the bar, from [`begin`]; give it to [`report`] and [`end`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UploadId(u64);

/// A save under way, from [`saving`], until it is dropped.
pub struct Saving(UploadId);

impl Drop for Saving {
    fn drop(&mut self) {
        // The timer sees it is gone and closes its notification.
        remove(self.0);
    }
}

/// An upload of `what` to `host` begins.
pub fn begin(host: &str, what: &str, notify: Option<NotificationSettings>, cx: &mut App) -> UploadId {
    let id = add(Some(host), what, notify);
    cx.refresh_windows();
    watch(cx);
    id
}

/// `what` is being saved, until the answer is dropped.
pub fn saving(what: &str, notify: Option<NotificationSettings>, cx: &mut App) -> Saving {
    let told = notify.is_some();
    let id = add(None, what, notify);
    if told {
        watch(cx);
    }
    Saving(id)
}

/// Follow what runs, until nothing does.
fn watch(cx: &mut App) {
    if TICKING.swap(true, Ordering::SeqCst) {
        return;
    }
    cx.spawn(async move |cx| {
        let mut shown = None;
        let mut popup = None;
        let mut marks = Marks::default();
        loop {
            while !idle() {
                cx.background_executor().timer(Duration::from_millis(200)).await;
                let fraction = current().and_then(|(_, f)| f);
                if fraction != shown {
                    shown = fraction;
                    cx.update(crate::ui::main_window::redraw);
                }
                cx.update(|cx| {
                    tell(&mut popup, cx);
                    // Tokens an upload renewed, at once: quitting before it ends would lose them,
                    // and the ones they replace may be spent.
                    crate::ui::tools_remote::save_secrets(captare_upload::browse::take_updated_secrets(), cx);
                });
                marks.show(mark(&RUNNING.lock().unwrap_or_else(|e| e.into_inner()), Instant::now()), cx);
            }
            marks.show(Progress::None, cx);
            TICKING.store(false, Ordering::SeqCst);
            // An upload that began between the last look and now saw the timer still
            // running and started none: carry on for it.
            if idle() || TICKING.swap(true, Ordering::SeqCst) {
                break;
            }
        }
        if let Some(id) = popup {
            cx.update(|cx| crate::ui::toast::done(id, cx));
        }
    })
    .detach();
}

/// The progress on the taskbar button and the tray icon.
struct Marks {
    taskbar: Progress,
    tray: Progress,
}

impl Default for Marks {
    fn default() -> Self {
        Self { taskbar: Progress::None, tray: Progress::None }
    }
}

impl Marks {
    /// Show `p` on both, where Settings has them on; drawn only when it changes.
    fn show(&mut self, p: Progress, cx: &mut gpui::AsyncApp) {
        cx.update(|cx| {
            let g = &AppState::config(cx).general;
            let (bar, tray) = (if g.taskbar_progress { p } else { Progress::None }, if g.tray_progress { tray_step(p) } else { Progress::None });
            if bar != self.taskbar {
                self.taskbar = bar;
                #[cfg(windows)]
                if let Some(w) = AppState::get(cx).main_window
                    && let Ok(Some(hwnd)) = w.update(cx, |_, window, _| crate::ui::overlay::win32_handle(window))
                {
                    captare_capture::taskbar::show(hwnd, bar);
                }
                #[cfg(target_os = "linux")]
                captare_capture::taskbar::show_soon(bar);
            }
            if tray != self.tray {
                self.tray = tray;
                crate::icon::set_progress(match tray {
                    Progress::None => None,
                    Progress::Busy => Some(0),
                    Progress::Percent(n) => Some(n),
                });
                crate::app::refresh_tray_icon(cx);
            }
        });
    }
}

/// The tray icon is small: its bar moves in tenths.
fn tray_step(p: Progress) -> Progress {
    match p {
        Progress::Percent(n) => Progress::Percent(n / 10 * 10),
        p => p,
    }
}

/// What the uploads in `r` come to together. Those over in a moment show nothing.
fn mark(r: &[Running], now: Instant) -> Progress {
    let r: Vec<&Running> = r.iter().filter(|u| u.host.is_some()).collect();
    if !r.iter().any(|u| now - u.begun >= FIRST_LOOK) {
        return Progress::None;
    }
    let (done, total) = r.iter().fold((0u64, 0u64), |(d, t), u| (d.saturating_add(u.done.min(u.total)), t.saturating_add(u.total)));
    if total == 0 || done >= total {
        return Progress::Busy;
    }
    Progress::Percent((done as f64 / total as f64 * 100.0) as u8)
}

pub fn idle() -> bool {
    RUNNING.lock().map_or(true, |r| r.is_empty())
}

/// What the notification says.
#[derive(Debug, PartialEq)]
struct Told {
    summary: String,
    body: String,
    fraction: Option<f32>,
    upload: bool,
}

/// Open, bring up to date or close the notification `popup`.
fn tell(popup: &mut Option<u64>, cx: &mut App) {
    use crate::ui::toast;
    let now = Instant::now();
    let (new, told) = {
        let Ok(mut r) = RUNNING.lock() else { return };
        // Work newly known to take long joins the notification, or opens one.
        let mut new = None;
        for u in r.iter_mut().filter(|u| !u.told) {
            if let Some(n) = &u.notify
                && takes_long(now - u.begun, u.done, u.total)
            {
                u.told = true;
                new.get_or_insert_with(|| n.clone());
            }
        }
        (new, telling(&r, now))
    };
    let Some(told) = told else {
        if let Some(id) = popup.take() {
            toast::done(id, cx);
        }
        return;
    };
    if let Some(own) = new
        && !popup.is_some_and(|id| toast::is_open(id, cx))
    {
        // The last one was closed, or its time was up: this is about something new.
        let id = toast::busy_id();
        *popup = Some(id);
        let progress = toast::Progress { bar: own.progress == ProgressNotification::Bar, fraction: told.fraction, upload: told.upload };
        return crate::pipeline::notify_progress(told.summary, told.body, &own, id, progress, cx);
    }
    if let Some(id) = *popup {
        toast::set_progress(id, told.summary, told.body, told.fraction, cx);
    }
}

/// Whether work that ran for `ran` and did `done` of `total` (0: not known) is worth a
/// notification: it has a while to go at the speed it went so far.
fn takes_long(ran: Duration, done: u64, total: u64) -> bool {
    match time_left(ran, done, total) {
        Some(left) => ran >= FIRST_LOOK && left >= LONG,
        None => ran >= LONG,
    }
}

/// The time the rest takes at the speed so far; `None` when that is not known (also once
/// everything is sent: the server's answer takes what it takes).
fn time_left(ran: Duration, done: u64, total: u64) -> Option<Duration> {
    (done > 0 && done < total).then(|| Duration::try_from_secs_f64(ran.as_secs_f64() * (total - done) as f64 / done as f64).unwrap_or(Duration::MAX))
}

/// The text and bar for the work told about in `r`; `None` when none of it runs any more.
fn telling(r: &[Running], now: Instant) -> Option<Told> {
    let r: Vec<&Running> = r.iter().filter(|u| u.told).collect();
    let first = r.first()?;
    let summary = match (r.len(), &first.host) {
        (1, None) => tr("Saving…").to_string(),
        (1, Some(host)) => trf!("Uploading to {host}…", host),
        (n, _) => trn!("{n} file under way…", "{n} files under way…", n),
    };
    let known: Vec<_> = r.iter().filter(|u| u.total > 0).collect();
    let (done, total) = known.iter().fold((0u64, 0u64), |(d, t), u| (d.saturating_add(u.done.min(u.total)), t.saturating_add(u.total)));
    // All of it sent: waiting for the server has no number.
    let fraction = (total > 0 && done < total).then_some((done as f64 / total as f64) as f32);
    // Work that runs side by side is done when the slowest is.
    let left = known.iter().filter_map(|u| time_left(now - u.begun, u.done, u.total)).max();
    let mut line = Vec::new();
    if let Some(f) = fraction {
        line.push(format!("{} %", (f * 100.0).floor()));
        line.push(trf!("{done} of {total}", done = human_size(done), total = human_size(total)));
        line.extend(left.and_then(left_text));
    } else if total > 0 {
        line.push(human_size(total));
        if first.host.is_some() {
            line.push(tr("Waiting for the server").to_string());
        }
    }
    let names = r.iter().map(|u| u.what.as_str()).collect::<Vec<_>>().join(", ");
    let body = [names, line.join(" · ")].into_iter().filter(|l| !l.is_empty()).collect::<Vec<_>>().join("\n");
    Some(Told { summary, body, fraction, upload: r.iter().any(|u| u.host.is_some()) })
}

/// "About 20 s left", in steps that don't flicker; nothing for a time too long to mean much.
fn left_text(left: Duration) -> Option<String> {
    let s = left.as_secs();
    match s {
        0..60 => Some(trf!("About {n} s left", n = (s / 5 + 1) * 5)),
        60..86400 => Some(trf!("About {n} min left", n = s.div_ceil(60))),
        _ => None,
    }
}

fn add(host: Option<&str>, what: &str, notify: Option<NotificationSettings>) -> UploadId {
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    if let Ok(mut r) = RUNNING.lock() {
        r.push(Running { id, host: host.map(str::to_string), what: what.to_string(), done: 0, total: 0, begun: Instant::now(), notify, told: false, stop: Arc::default() });
    }
    UploadId(id)
}

/// Called from upload threads. `(0, 0)` starts the upload's bar over (a retry).
pub fn report(id: UploadId, done: u64, total: u64) {
    if let Ok(mut r) = RUNNING.lock()
        && let Some(u) = r.iter_mut().find(|u| u.id == id.0)
    {
        if (done, total) == (0, 0) {
            u.begun = Instant::now();
        }
        (u.done, u.total) = (done, total);
    }
}

/// What stops this upload, looked at by the thread that sends it.
pub fn stop_flag(id: UploadId) -> Arc<AtomicBool> {
    RUNNING.lock().ok().and_then(|r| r.iter().find(|u| u.id == id.0).map(|u| u.stop.clone())).unwrap_or_default()
}

/// Stop one upload; the others go on.
pub fn stop(id: UploadId) {
    log::info!("stopping one upload");
    stop_flag(id).store(true, Ordering::SeqCst);
}

/// One running upload, for the sidebar.
pub struct Row {
    pub id: UploadId,
    pub what: String,
    /// `None`: not known yet.
    pub percent: Option<u8>,
    /// Its speed, how long it has run and how long it still takes, as far as known.
    pub times: String,
    /// Told to stop, but not over yet.
    pub stopping: bool,
}

/// "2.1 MB/s · 0:12 · About 20 s left"; nothing for the first moment.
fn times(u: &Running, now: Instant) -> String {
    let ran = now - u.begun;
    if ran < FIRST_LOOK {
        return String::new();
    }
    let mut out = Vec::new();
    if u.done > 0 && u.done < u.total {
        out.push(trf!("{size}/s", size = human_size((u.done as f64 / ran.as_secs_f64()) as u64)));
    }
    out.push(format!("{}:{:02}", ran.as_secs() / 60, ran.as_secs() % 60));
    if u.total > 0 && u.done >= u.total {
        out.push(tr("Waiting for the server").to_string());
    }
    out.extend(time_left(ran, u.done, u.total).and_then(left_text));
    out.join(" · ")
}

pub fn uploads() -> Vec<Row> {
    let r = RUNNING.lock().unwrap_or_else(|e| e.into_inner());
    let now = Instant::now();
    r.iter()
        .filter(|u| u.host.is_some())
        .map(|u| Row { id: UploadId(u.id), what: u.what.clone(), times: times(u, now), percent: (u.total > 0).then(|| (u.done.min(u.total) as f64 / u.total as f64 * 100.0) as u8), stopping: u.stop.load(Ordering::SeqCst) })
        .collect()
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
    let mut hosts: Vec<&str> = Vec::new();
    for host in r.iter().filter_map(|u| u.host.as_deref()) {
        if !hosts.contains(&host) {
            hosts.push(host);
        }
    }
    if hosts.is_empty() {
        return None;
    }
    let (d, t) = r.iter().filter(|u| u.host.is_some() && u.total > 0).fold((0u64, 0u64), |(d, t), u| (d.saturating_add(u.done.min(u.total)), t.saturating_add(u.total)));
    Some((hosts.join(", "), (t > 0).then(|| (d as f64 / t as f64).clamp(0.0, 1.0) as f32)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Two uploads at once each keep their own numbers.
    #[test]
    fn parallel_uploads_keep_their_own_numbers() {
        let a = add(Some("Imgur"), "a.png", None);
        let b = add(Some("Catbox"), "a.png", None);
        // A save is no part of the uploads' bar.
        let s = add(None, "b.png", None);
        let c = add(Some("Imgur"), "a.png", None);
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
        assert!(!idle());
        drop(Saving(s));
        assert!(idle());
    }

    #[test]
    fn only_work_with_a_while_to_go_is_told_about() {
        let s = Duration::from_secs_f64;
        let mb = 1024 * 1024;
        // Half done after a second: another one to go.
        assert!(!takes_long(s(1.0), 5 * mb, 10 * mb));
        assert!(takes_long(s(1.0), mb, 10 * mb));
        assert!(!takes_long(s(0.6), mb, 100 * mb), "too early to tell");
        // Nearly done, however long it took.
        assert!(!takes_long(s(30.0), 99 * mb, 100 * mb));
        // No numbers: once it took a while.
        assert!(!takes_long(s(1.5), 0, 0));
        assert!(takes_long(s(2.0), 0, 0));
        assert!(takes_long(s(2.5), mb, mb), "waiting for the server");
    }

    #[test]
    fn what_the_notification_says() {
        let now = Instant::now();
        let u = |host: Option<&str>, what: &str, done, total, ran| Running {
            id: 0,
            host: host.map(str::to_string),
            what: what.into(),
            done,
            total,
            begun: now - Duration::from_secs(ran),
            notify: None,
            told: true,
            stop: Arc::default(),
        };
        let mb = 1024 * 1024;
        let t = telling(&[u(Some("Imgur"), "a.mp4", 10 * mb, 40 * mb, 10)], now).unwrap();
        assert_eq!((t.summary.as_str(), t.fraction, t.upload), ("Uploading to Imgur…", Some(0.25), true));
        assert_eq!(t.body, "a.mp4\n25 % · 10.0 MiB of 40.0 MiB · About 35 s left");
        // All sent: no number, the bar slides.
        let t = telling(&[u(Some("Imgur"), "a.mp4", mb, mb, 10)], now).unwrap();
        assert_eq!((t.fraction, t.body.as_str()), (None, "a.mp4\n1.0 MiB · Waiting for the server"));
        let t = telling(&[u(None, "Screenshot", 0, 0, 3)], now).unwrap();
        assert_eq!((t.summary.as_str(), t.body.as_str(), t.upload), ("Saving…", "Screenshot", false));
        // Two at once: one bar for both, done when the slower one is.
        let t = telling(&[u(Some("Imgur"), "a.mp4", 10 * mb, 40 * mb, 10), u(Some("Catbox"), "b.zip", 30 * mb, 40 * mb, 10)], now).unwrap();
        assert_eq!((t.summary.as_str(), t.fraction), ("2 files under way…", Some(0.5)));
        assert!(t.body.starts_with("a.mp4, b.zip\n") && t.body.ends_with("About 35 s left"));
        // Nothing told about.
        assert_eq!(telling(&[Running { told: false, ..u(None, "x", 0, 0, 9) }], now), None);
        assert_eq!(left_text(Duration::from_secs(61)).as_deref(), Some("About 2 min left"));
        assert_eq!(left_text(Duration::from_secs(200_000)), None);
    }

    #[test]
    fn the_taskbar_shows_uploads_that_take_a_while() {
        let now = Instant::now();
        let long = now.checked_sub(Duration::from_secs(5)).unwrap_or(now);
        let run = |host: Option<&str>, done, total, begun| Running { id: 1, host: host.map(Into::into), what: String::new(), done, total, begun, notify: None, told: false, stop: Arc::default() };
        assert_eq!(mark(&[], now), Progress::None);
        assert_eq!(mark(&[run(Some("a"), 5, 10, now)], now), Progress::None, "over in a moment");
        assert_eq!(mark(&[run(None, 5, 10, long)], now), Progress::None, "a save");
        assert_eq!(mark(&[run(Some("a"), 5, 10, long), run(Some("b"), 0, 90, now)], now), Progress::Percent(5));
        assert_eq!(mark(&[run(Some("a"), 10, 10, long)], now), Progress::Busy, "waiting for the server");
        assert_eq!(mark(&[run(Some("a"), 0, 0, long)], now), Progress::Busy);
        assert_eq!((tray_step(Progress::Percent(59)), tray_step(Progress::Busy)), (Progress::Percent(50), Progress::Busy));
    }
}
