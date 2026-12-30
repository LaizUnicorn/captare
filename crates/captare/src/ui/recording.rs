//! Screen recording: region selection, the countdown, the floating control bar (pause,
//! stop, discard), the border around the recorded region, stop/abort.

use gpui::AppContext as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use captare_capture::record::{self, Recorder, RecordingOptions, SoundSource};
use captare_core::history::EntryKind;
use captare_core::naming::NameContext;
use captare_core::{Rect, TaskSettings, fsutil};
use gpui::{App, Bounds, Context, Global, Window, WindowBounds, WindowHandle, WindowKind, WindowOptions, div, point, prelude::*, px, size};

use crate::command::{Reply, Responder};
use crate::state::AppState;
use crate::i18n::tr;
use crate::theme::{Theme, with_alpha};
use crate::trail::{Task, ms};
use crate::ui::overlay::OverlayMode;
use crate::ui::widgets::{icon_button, with_key};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    Region,
    Fullscreen,
    ActiveWindow,
    /// The fixed region from settings (falls back to interactive selection).
    CustomRegion,
    /// The last selected recording/capture region.
    LastRegion,
    /// No pictures, only the sound.
    Audio,
}

/// What a recording started from, to start it again.
#[derive(Clone)]
struct Origin {
    gif: bool,
    target: Target,
    area: Area,
}

/// What a recording shows: a region, a window or everything.
#[derive(Clone, Default)]
struct Area {
    region: Option<Rect>,
    /// The focused window, or `chosen`.
    window: bool,
    /// The window chosen in the overlay, or the one the video mostly shows: the file is named
    /// after its program.
    chosen: Option<captare_capture::WindowInfo>,
}

/// Where a recording keeps its recorder. Each recording has its own: one that is still being
/// stopped (it waits for a pause to end) and one started meanwhile never meet in it.
type Slot<R = Recorder> = Arc<Mutex<Option<R>>>;

/// The recording that runs, known by its slot; `None` while nothing is recorded.
struct Current<R = Recorder>(Option<Slot<R>>);

impl<R> Current<R> {
    /// Whether `slot` belongs to the recording that runs, not to one before it.
    fn is(&self, slot: &Slot<R>) -> bool {
        self.0.as_ref().is_some_and(|s| Arc::ptr_eq(s, slot))
    }
}

struct RecordingGlobal {
    current: Current,
    bar: Option<WindowHandle<Bar>>,
    borders: Vec<WindowHandle<Border>>,
    cam: Option<gpui::AnyWindowHandle>,
    origin: Option<Origin>,
    workflow: Option<String>,
    /// For the log.
    task: Option<Task>,
    output: Option<Reserved>,
    /// The recorded window, for the History entry.
    names: NameContext,
}
impl Global for RecordingGlobal {}

pub fn is_recording(cx: &App) -> bool {
    cx.try_global::<RecordingGlobal>().is_some_and(|g| g.current.0.is_some())
}

/// The slot of the recording that runs.
fn current_slot(cx: &App) -> Option<Slot> {
    cx.try_global::<RecordingGlobal>().and_then(|g| g.current.0.clone())
}

/// Whether the recording that runs is the one of `slot`.
fn is_current(slot: &Slot, cx: &App) -> bool {
    cx.try_global::<RecordingGlobal>().is_some_and(|g| g.current.is(slot))
}

/// The recorder in `slot` once it has started, if the recording was cancelled by then: it is
/// taken out again, to be discarded. Asked on the UI thread, where every cancel comes from, in
/// the same step that makes the recording the current one, so no cancel falls in between.
fn cancelled_start<R>(slot: &Slot<R>, cancel: &AtomicBool) -> Option<R> {
    if cancel.load(Ordering::SeqCst) { slot.lock().ok()?.take() } else { None }
}

/// A recording is being set up (region selection, countdown, portal dialog).
static STARTING: AtomicBool = AtomicBool::new(false);

/// The recording being set up should not start (Cancel on the bar, the hotkey again,
/// `captare record stop`).
static CANCEL: AtomicBool = AtomicBool::new(false);

/// Start the recording from the pre-recording toolbar.
static GO: AtomicBool = AtomicBool::new(false);

/// The screen is being grabbed for a recording's region selection: its overlay is not
/// on the screen yet.
static SELECTING: AtomicBool = AtomicBool::new(false);

/// Clears [`SELECTING`] however the selection ends.
struct SelectingGuard;
impl Drop for SelectingGuard {
    fn drop(&mut self) {
        SELECTING.store(false, Ordering::SeqCst);
    }
}

/// What the record hotkey does while a recording is being set up and no overlay is open.
#[derive(Debug, PartialEq, Eq)]
enum Again {
    /// The screen is grabbed for the region selection: the press is ignored. It used to
    /// cancel the recording, which only showed once a region had been chosen.
    Ignore,
    /// Counting down or starting the recorder: cancel.
    Cancel,
}

fn hotkey_again(selecting: bool) -> Again {
    if selecting { Again::Ignore } else { Again::Cancel }
}

/// Let the user choose the region to record. `captare record stop` before the overlay
/// shows skips it (`None`); the record hotkey then is ignored (see [`hotkey_again`]).
async fn select_region(workflow: Option<&str>, cx: &mut gpui::AsyncApp) -> anyhow::Result<Option<crate::ui::overlay::OverlayResult>> {
    SELECTING.store(true, Ordering::SeqCst);
    let selecting = SelectingGuard;
    let (shots, windows) = crate::pipeline::grab(cx, true).await?;
    if CANCEL.load(Ordering::SeqCst) {
        return Ok(None);
    }
    // From here the overlay is open (`run_overlay` says so before it yields), and the
    // hotkey is ignored for that reason.
    drop(selecting);
    let shown = windows.clone();
    let settings = cx.update(|cx| AppState::config(cx).for_workflow(workflow).region);
    let mut res = crate::pipeline::run_overlay_with(OverlayMode::Select, shots, windows, settings, cx).await;
    // A drawn region has no window: the one it shows most of, from before the overlay opened
    // (after it, Captare itself is the active one, and every recording was named after that).
    if let Some(r) = &mut res
        && r.window.is_none()
    {
        r.window = crate::pipeline::window_in(&shown, r.region, None);
    }
    Ok(res)
}

/// Clears [`STARTING`] however the start-up task ends.
struct StartingGuard;
impl Drop for StartingGuard {
    fn drop(&mut self) {
        STARTING.store(false, Ordering::SeqCst);
    }
}

/// Recordings whose file is being finished, and those whose finished file is going through
/// the after-capture tasks.
static WRITING: AtomicUsize = AtomicUsize::new(0);
static PROCESSING: AtomicUsize = AtomicUsize::new(0);

/// Counts one recording in [`WRITING`] or [`PROCESSING`] while it lives.
struct Counted(&'static AtomicUsize);
impl Counted {
    fn new(n: &'static AtomicUsize) -> Counted {
        n.fetch_add(1, Ordering::SeqCst);
        Counted(n)
    }
}
impl Drop for Counted {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// The files recordings in progress will write. Most appear only when the recording is
/// finished, and another one can start before that.
static OUTPUTS: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

/// Keeps a file name for one recording while it lives.
struct Reserved(PathBuf);
impl Reserved {
    /// `path`, or a name like it that neither a file nor another recording has.
    fn new(path: &Path) -> anyhow::Result<Reserved> {
        let same = |a: &Path, b: &Path| a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase();
        let mut outputs = OUTPUTS.lock().unwrap_or_else(|e| e.into_inner());
        let (path, f) = fsutil::create_unique_except(path, |p| outputs.iter().any(|o| same(o, p)))?;
        drop(f);
        let _ = std::fs::remove_file(&path);
        outputs.push(path.clone());
        Ok(Reserved(path))
    }
}
impl Drop for Reserved {
    fn drop(&mut self) {
        let mut outputs = OUTPUTS.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(i) = outputs.iter().position(|o| *o == self.0) {
            outputs.swap_remove(i);
        }
    }
}

/// A recording runs, is starting, or is still being finished.
pub fn is_busy(cx: &App) -> bool {
    is_recording(cx) || STARTING.load(Ordering::SeqCst) || WRITING.load(Ordering::SeqCst) > 0 || PROCESSING.load(Ordering::SeqCst) > 0
}

/// How long quitting waits for a recording to be finished, and then for its upload and
/// other tasks.
const QUIT_WRITING: Duration = Duration::from_secs(5 * 60);
const QUIT_PROCESSING: Duration = Duration::from_secs(15);

/// Whether quitting still has to wait, `waited` after it began and `saved` after the last
/// file was finished.
fn quit_waits(writing: bool, processing: bool, waited: Duration, saved: Duration) -> bool {
    if writing { waited < QUIT_WRITING } else { processing && saved < QUIT_PROCESSING }
}

type Then = Box<dyn FnOnce(&mut App)>;

thread_local! {
    /// What [`finish_then`] does once its wait ends, set only while it waits: that may fail
    /// (a restart), and quitting must work then.
    static THEN: std::cell::RefCell<Option<Then>> = const { std::cell::RefCell::new(None) };
}

/// Before quitting: stop and save a running recording and let one being finished end,
/// then call `quit`. At once when there is none. Asked again during the wait, the later
/// `quit` counts: Quit after Restart quits.
pub fn finish_then(quit: impl FnOnce(&mut App) + 'static, cx: &mut App) {
    // Counting down or starting the recorder (`stop` cancels that).
    fn starting(cx: &App) -> bool {
        STARTING.load(Ordering::SeqCst) && !AppState::get(cx).overlay_open
    }
    fn pending(cx: &App) -> bool {
        is_recording(cx) || starting(cx) || WRITING.load(Ordering::SeqCst) > 0
    }
    if THEN.with_borrow(Option::is_some) {
        log::info!("quitting waits already; what was asked for last counts");
        return THEN.set(Some(Box::new(quit)));
    }
    if !pending(cx) && PROCESSING.load(Ordering::SeqCst) == 0 {
        return quit(cx);
    }
    THEN.set(Some(Box::new(quit)));
    log::info!("quitting waits for a recording and its tasks");
    cx.spawn(async move |cx| {
        let begun = Instant::now();
        let mut saved = begun;
        loop {
            let writing = cx.update(|cx| {
                if is_recording(cx) || starting(cx) {
                    stop(false, cx);
                }
                pending(cx)
            });
            if writing {
                saved = Instant::now();
            }
            if !quit_waits(writing, PROCESSING.load(Ordering::SeqCst) > 0, begun.elapsed(), saved.elapsed()) {
                if writing {
                    // The recorder goes on by itself where it can; nothing is deleted.
                    record::let_finishing_recorders_go_on();
                    let dir = captare_core::paths::runtime_dir();
                    log::warn!("quitting before the recording was finished; its files are in {} and the recordings folder", dir.display());
                    cx.update(|cx| crate::pipeline::notify_text(tr("Recording not finished"), trf!("Its files are kept in the recordings folder and in {dir}", dir = dir.display()), cx));
                    // Let the notification show.
                    cx.background_executor().timer(Duration::from_secs(1)).await;
                }
                break;
            }
            cx.background_executor().timer(Duration::from_millis(100)).await;
        }
        cx.update(|cx| {
            if let Some(quit) = THEN.take() {
                quit(cx);
            }
        });
    })
    .detach();
}

/// Find out which hardware encoder works here before the first recording.
pub fn warm_up(cx: &App) {
    let r = &AppState::config(cx).recording;
    captare_capture::record::warm_up(r.encoder, r.codec);
}

pub fn start(gif: bool, target: Target, workflow: Option<String>, cx: &mut App) {
    start_with(gif, target, workflow, None, true, cx);
}

/// [`start`] answering `reply` once the recording runs (with its output path), failed
/// or was cancelled. `toggle`: when already recording, stop instead (the hotkey
/// behaviour), and during the countdown cancel it; otherwise that is an error.
pub fn start_with(gif: bool, target: Target, workflow: Option<String>, reply: Option<Responder>, toggle: bool, cx: &mut App) {
    begin(gif, target, None, workflow, reply, toggle, cx);
}

/// `again`: what to record is known (a recording is started again).
fn begin(gif: bool, target: Target, again: Option<Area>, workflow: Option<String>, reply: Option<Responder>, toggle: bool, cx: &mut App) {
    if is_recording(cx) {
        if !toggle {
            return crate::command::reply(reply, Reply::error("already recording (stop it with `captare record stop`)"));
        }
        // Pressing the record hotkey again stops the recording (ShareX behaviour).
        return stop_with(false, reply, cx);
    }
    // The hotkey again during the countdown cancels it.
    if toggle && STARTING.load(Ordering::SeqCst) && !AppState::get(cx).overlay_open {
        if hotkey_again(SELECTING.load(Ordering::SeqCst)) == Again::Ignore {
            log::info!("record pressed again while the region selection opens: ignored");
            return crate::command::reply(reply, Reply::error("a region is being selected for the recording"));
        }
        log::info!("record pressed again: the recording being started is cancelled");
        CANCEL.store(true, Ordering::SeqCst);
        return crate::command::reply(reply, Reply::cancelled());
    }
    // Ignore the action while a capture overlay is open or another recording is starting
    // (a second recorder would replace, and kill, the first).
    if AppState::get(cx).overlay_open || STARTING.swap(true, Ordering::SeqCst) {
        log::warn!("recording not started: an overlay is open or a recording is starting");
        return crate::command::reply(reply, Reply::error("an overlay is open or a recording is starting"));
    }
    CANCEL.store(false, Ordering::SeqCst);
    GO.store(false, Ordering::SeqCst);
    let t = Task::start();
    log::info!("{t}recording {target:?}{}{}", if gif { " as GIF" } else { "" }, crate::trail::workflow(workflow.as_deref()));
    t.spawn(cx, async move |cx| {
        let _starting = StartingGuard;
        let fail = |e: &anyhow::Error, reply: Option<Responder>, cx: &mut gpui::AsyncApp| {
            cx.update(|cx| crate::pipeline::error(tr("Cannot start recording"), e, cx));
            crate::command::reply(reply, Reply::error(format!("{e:#}")));
        };
        if let Err(e) = cx.background_spawn(async { captare_capture::record::check() }).await {
            return fail(&e, reply, cx);
        }
        // The hotkey again while the recorder was starting.
        if CANCEL.load(Ordering::SeqCst) {
            log::info!("{t}recording cancelled before it started");
            return crate::command::reply(reply, Reply::cancelled());
        }
        let known = again.is_some();
        let Area { region, window, mut chosen } = again.unwrap_or_default();
        let mut picked_interactively = false;
        let (mut region, window) = match target {
            _ if known => (region, window),
            Target::Region => {
                let res = match select_region(workflow.as_deref(), cx).await {
                    Ok(Some(res)) => res,
                    Ok(None) => {
                        log::info!("{t}recording cancelled: no region selected");
                        return crate::command::reply(reply, Reply::cancelled());
                    }
                    Err(e) => return fail(&e, reply, cx),
                };
                picked_interactively = true;
                cx.update(|cx| AppState::update_config(cx, |c| c.capture.set_last_region(res.region.as_array(), captare_capture::logical_unit())));
                chosen = res.window;
                (Some(res.region), false)
            }
            Target::CustomRegion | Target::LastRegion => {
                let r = cx.update(|cx| {
                    let c = &AppState::get(cx).config.capture;
                    if target == Target::CustomRegion { c.custom_region } else { c.last_region_in(captare_capture::logical_unit()) }
                });
                match r {
                    Some(r) => {
                        // Limited to the monitors there are now, as for a screenshot of it: a
                        // monitor unplugged or moved since must not leave the recorder an area
                        // that is off the screens.
                        let stored = Rect::from_array(r);
                        let r = match crate::ui::window::known_layout() {
                            Some(layout) => match crate::pipeline::checked_region(&layout, stored) {
                                Some(r) => r,
                                None => {
                                    let what = if target == Target::LastRegion { "The last region" } else { "The custom region" };
                                    let e = anyhow::anyhow!("{what} ({}, {}, {}×{}) is not on any monitor", stored.x, stored.y, stored.w, stored.h);
                                    return fail(&e, reply, cx);
                                }
                            },
                            None => stored,
                        };
                        chosen = crate::pipeline::recorded_window(Some(r), cx).await;
                        (Some(r), false)
                    }
                    None => {
                        let res = match select_region(workflow.as_deref(), cx).await {
                            Ok(Some(res)) => res,
                            Ok(None) => {
                                log::info!("{t}recording cancelled: no region selected");
                                return crate::command::reply(reply, Reply::cancelled());
                            }
                            Err(e) => return fail(&e, reply, cx),
                        };
                        picked_interactively = true;
                        cx.update(|cx| AppState::update_config(cx, |c| c.capture.set_last_region(res.region.as_array(), captare_capture::logical_unit())));
                        chosen = res.window;
                        (Some(res.region), false)
                    }
                }
            }
            Target::Fullscreen => {
                chosen = crate::pipeline::recorded_window(None, cx).await;
                (None, false)
            }
            Target::ActiveWindow => {
                // Named here, so the window is this one whatever gets the focus meanwhile.
                #[cfg(any(windows, target_os = "linux"))]
                {
                    chosen = crate::pipeline::active_window(cx).await;
                }
                (None, true)
            }
            Target::Audio => (None, false),
        };
        let audio = target == Target::Audio;
        let pre_enabled = cx.update(|cx| settings_for(workflow.as_deref(), cx).pre_record);
        // ShareX-style pre-recording phase: after picking a region interactively in the GUI,
        // frame the area with the capture marching-ants outline (movable and resizable) and
        // reuse the same bar & border windows cleanly into Countdown and Recording.
        let mut reused_bar: Option<WindowHandle<Bar>> = None;
        let mut reused_borders: Vec<WindowHandle<Border>> = Vec::new();
        let mut reused_cam: Option<gpui::AnyWindowHandle> = None;
        if picked_interactively && !audio && reply.is_none() && !known && pre_enabled {
            // Nothing is recorded yet: the bar gets the recording's own slot below.
            let slot = Slot::default();
            #[cfg(target_os = "linux")]
            let hidden = cx.background_spawn(async { captare_capture::can_hide_from_recording() }).await;
            #[cfg(not(target_os = "linux"))]
            let hidden = cfg!(windows);
            let pre_origin = Origin { gif, target, area: Area { region, window, chosen: chosen.clone() } };
            let editable = region.map(|r| std::sync::Arc::new(std::sync::Mutex::new(r)));
            let (pre_bar, pre_borders) = cx.update(|cx| {
                let preview_cam = {
                    let s = settings_for(workflow.as_deref(), cx).webcam;
                    crate::ui::webcam::open(&s, region, cx)
                };
                set_preview_cam(preview_cam, cx);
                let bar = open_bar_phase(&pre_origin, region, hidden, slot.clone(), 0, Instant::now(), workflow.clone(), Phase::PreRecord, cx);
                let above = preview_cam.into_iter().chain(bar.map(Into::into)).collect();
                (bar, open_borders_phase(region, region, window, hidden, true, editable.clone(), above, workflow.as_deref(), cx))
            });
            let mut go = false;
            let mut last_webcam = cx.update(|cx| settings_for(workflow.as_deref(), cx).webcam);
            while !CANCEL.load(Ordering::SeqCst) {
                if GO.load(Ordering::SeqCst) {
                    go = true;
                    break;
                }
                let cur_webcam = cx.update(|cx| settings_for(workflow.as_deref(), cx).webcam);
                if cur_webcam != last_webcam {
                    last_webcam = cur_webcam;
                    let cur_region = editable.as_ref().map(|ed| *ed.lock().unwrap_or_else(|e| e.into_inner())).or(region);
                    cx.update(|cx| refresh_preview_cam(workflow.as_deref(), cur_region, cx));
                }
                cx.background_executor().timer(Duration::from_millis(80)).await;
            }
            cx.update(close_option_menu);
            if !go || CANCEL.load(Ordering::SeqCst) {
                cx.update(|cx| {
                    let preview_cam = take_preview_cam(cx);
                    close_windows(pre_bar, pre_borders, preview_cam, cx);
                });
                log::info!("{t}recording cancelled in pre-recording phase");
                return crate::command::reply(reply, Reply::cancelled());
            }
            // Apply any move/resize the user made to the dotted frame before clicking Record.
            if let Some(ed) = &editable {
                let adjusted = *ed.lock().unwrap_or_else(|e| e.into_inner());
                if Some(adjusted) != region {
                    region = Some(adjusted);
                    cx.update(|cx| AppState::update_config(cx, |c| c.capture.set_last_region(adjusted.as_array(), captare_capture::logical_unit())));
                }
            }
            // Keep the exact same bar and border windows alive into Countdown/Recording!
            // Turn the border click-through immediately and switch it to the bolded countdown/red style.
            cx.update(|cx| {
                reused_cam = take_preview_cam(cx);
                for h in &pre_borders {
                    let _ = h.update(cx, |b, _window, cx| {
                        b.pre = false;
                        b.waiting = true;
                        b.editable = None;
                        b.drag = None;
                        #[cfg(windows)]
                        if let Some(hwnd) = crate::ui::overlay::win32_handle(_window) {
                            captare_capture::set_frame_interactive(hwnd, false);
                        }
                        cx.notify();
                    });
                }
            });
            reused_bar = pre_bar;
            reused_borders = pre_borders;
        }
        let task = cx.update(|cx| AppState::config(cx).task_for(workflow.as_deref()));
        // A window picked in the region selection is followed too.
        #[cfg(windows)]
        let (region, window) = match &chosen {
            Some(w) if region == Some(w.logical) && !w.part && cx.update(|cx| settings_for(workflow.as_deref(), cx).follow_window) => (None, true),
            _ => (region, window),
        };
        let origin = Origin { gif, target, area: Area { region, window, chosen: chosen.clone() } };
        // Where the video is, for the frame rate of its monitor.
        let shown = region.or_else(|| chosen.as_ref().map(|w| w.logical).filter(|r| !r.is_empty()));
        let names = if audio { NameContext::default() } else { crate::pipeline::window_names(&task, cx.update(|cx| { let h = &AppState::config(cx).history; h.enabled && h.note_windows }), chosen, None, cx).await };
        let recorded_names = names.clone();
        let opts = cx.update(|cx| options(&origin, shown, &task, names, cx));
        let (mut opts, reserved) = match opts {
            Ok(o) => o,
            Err(e) => {
                cx.update(|cx| close_windows(reused_bar, reused_borders, reused_cam, cx));
                return fail(&e, reply, cx);
            }
        };
        if !gif {
            check_devices(&mut opts, cx).await;
        }
        let output = opts.output.clone();
        log::info!(
            "{t}recording {} to {}: {:?}, {} frames/s, quality {}, encoder {:?}, cursor {}, system sound {}, microphone {}, limit {}",
            opts.region.map_or(if audio { "only the sound".to_string() } else if opts.window { "the active window".to_string() } else { "the whole screen".to_string() }, |r| format!("{}×{} at {},{}", r.w, r.h, r.x, r.y)),
            output.display(),
            opts.format,
            opts.fps,
            opts.quality,
            opts.encoder,
            opts.show_cursor,
            opts.system_audio && !opts.sound_off,
            opts.microphone && !opts.sound_off,
            if opts.max_duration_secs > 0 { format!("{} s", opts.max_duration_secs) } else { "none".into() }
        );
        // Wayland: the portal's dialog (which screen or window to share) comes before the
        // countdown, so the countdown ends when the recording starts.
        let ask = opts.clone();
        let prepared = match cx.background_spawn(t.follow(async move { record::prepare(&ask) })).await {
            Ok(p) => p,
            Err(e) => {
                cx.update(|cx| close_windows(reused_bar, reused_borders, reused_cam, cx));
                return fail(&e, reply, cx);
            }
        };
        if CANCEL.load(Ordering::SeqCst) {
            cx.update(|cx| close_windows(reused_bar, reused_borders, reused_cam, cx));
            log::info!("{t}recording cancelled before the countdown");
            return crate::command::reply(reply, Reply::cancelled());
        }
        // The window picked in the portal's dialog (Wayland): where it is isn't known.
        #[cfg(target_os = "linux")]
        let window = window || (!audio && region.is_none() && prepared.area().is_none() && captare_capture::session_kind() == captare_capture::SessionKind::Wayland);
        // What the video shows (for keeping the bar out of it where it can't be hidden):
        // the region, the shared screen, or (X11) every screen. Unknown for a window.
        let prepared_area = prepared.area();
        let recorded = region.or(prepared_area).or_else(|| if window || audio { None } else { crate::ui::window::known_layout().map(|l| l.bounds()) });
        let (countdown, max) = cx.update(|cx| {
            let r = settings_for(workflow.as_deref(), cx);
            (r.countdown.min(30), r.max_duration)
        });
        let slot = Slot::default();
        // Whether windows can be left out of the video: always on Windows, on Linux the desktop
        // says (KDE Plasma 6.6 and later).
        #[cfg(target_os = "linux")]
        let hidden = cx.background_spawn(async { captare_capture::can_hide_from_recording() }).await;
        #[cfg(not(target_os = "linux"))]
        let hidden = cfg!(windows);
        // The bar (with the countdown and Cancel) and the border show at once.
        let starts_at = Instant::now() + Duration::from_secs(countdown as u64);
        #[allow(unused_mut)]
        let (mut bar, mut borders) = cx.update(|cx| {
            let b = match reused_bar {
                Some(h) => {
                    let _ = h.update(cx, |bar, _, cx| {
                        bar.phase = Phase::Countdown;
                        bar.slot = slot.clone();
                        bar.max = max;
                        bar.starts_at = starts_at;
                        bar.shown = region;
                        cx.notify();
                    });
                    Some(h)
                }
                None => open_bar(&origin, recorded, hidden, slot.clone(), max, starts_at, workflow.clone(), cx),
            };
            let brs = if !reused_borders.is_empty() {
                reused_borders
            } else {
                open_borders(region, recorded, window || audio, hidden, workflow.as_deref(), cx)
            };
            (b, brs)
        });
        // Before anything is recorded: a window that can't be left out after all is put where
        // it isn't in the video, or closed.
        #[cfg(target_os = "linux")]
        if hidden {
            let sizes = cx.update(|cx| {
                let windows = bar.map(gpui::AnyWindowHandle::from).into_iter().chain(borders.iter().copied().map(Into::into));
                windows.filter_map(|h| h.update(cx, |_, w, _| w.bounds().size).ok()).map(|s| (f32::from(s.width).round() as i32, f32::from(s.height).round() as i32)).collect::<Vec<_>>()
            });
            if cx.background_spawn(async move { captare_capture::hide_from_recording(&sizes) }).await {
                log::debug!("{t}the recording bar and outline are left out of the video");
            } else {
                log::warn!("{t}the desktop didn't leave the recording bar and outline out of the video; they are kept outside what is recorded");
                (bar, borders) = cx.update(|cx| {
                    close_windows(bar, std::mem::take(&mut borders), None, cx);
                    (open_bar(&origin, recorded, false, slot.clone(), max, starts_at, workflow.clone(), cx), open_borders(region, recorded, window || audio, false, workflow.as_deref(), cx))
                });
            }
        }
        // The webcam, in the video: over what is recorded (reuse the pre-record camera when open).
        let cam = if audio {
            if let Some(c) = reused_cam {
                cx.update(|cx| {
                    let _ = c.update(cx, |_, w, _| w.remove_window());
                });
            }
            None
        } else if let Some(c) = reused_cam {
            let show = cx.update(|cx| settings_for(workflow.as_deref(), cx).webcam.show && !captare_capture::webcam::blocked());
            if show {
                Some(c)
            } else {
                cx.update(|cx| {
                    let _ = c.update(cx, |_, w, _| w.remove_window());
                });
                None
            }
        } else {
            cx.update(|cx| {
                let place = region.or_else(|| origin.area.chosen.as_ref().filter(|_| window).map(|w| w.logical).filter(|r| !r.is_empty())).or_else(|| prepared_area.filter(|_| !window));
                crate::ui::webcam::open(&settings_for(workflow.as_deref(), cx).webcam, place, cx)
            })
        };
        cx.update(|cx| crate::ui::tools_more::mark_mouse_while_recording(!audio, cx));
        let outlines = borders.clone();
        let close = move |cx: &mut gpui::AsyncApp| cx.update(|cx| close_windows(bar, outlines.clone(), cam, cx));
        while Instant::now() < starts_at && !CANCEL.load(Ordering::SeqCst) {
            cx.background_executor().timer(Duration::from_millis(100)).await;
        }
        if CANCEL.load(Ordering::SeqCst) {
            log::info!("{t}recording cancelled during the countdown");
            close(cx);
            return crate::command::reply(reply, Reply::cancelled());
        }
        // The sound and frame-rate buttons work during the countdown too.
        let r = cx.update(|cx| settings_for(workflow.as_deref(), cx));
        let asked = sources_of(&r, audio);
        if !gif {
            [opts.system_audio, opts.microphone] = asked;
            opts.sound_off = false;
        }
        opts.fps = if audio { opts.fps } else { frame_rate(&r, gif, shown) };
        let fps_used = opts.fps;
        // Play the start chime *before* opening audio capture so it never bleeds into
        // the recording (system loopback or microphone).
        let play_start = cx.update(|cx| crate::pipeline::wants_sound(&AppState::config(cx).task_for(workflow.as_deref()), cx));
        if play_start {
            if opts.system_audio || opts.microphone {
                cx.background_spawn(async { captare_tools::sound::play_blocking(captare_tools::sound::Sound::RecordStart) }).await;
                // Let the audio output buffer / loopback tail drain before capture opens.
                cx.background_executor().timer(Duration::from_millis(120)).await;
                if CANCEL.load(Ordering::SeqCst) {
                    log::info!("{t}recording cancelled while the start sound played");
                    close(cx);
                    return crate::command::reply(reply, Reply::cancelled());
                }
            } else {
                cx.update(|cx| crate::pipeline::play_for(&AppState::config(cx).task_for(workflow.as_deref()), captare_tools::sound::Sound::RecordStart, cx));
            }
        }
        // A sound button may have been pressed while the start sound played.
        let asked = sources_of(&cx.update(|cx| settings_for(workflow.as_deref(), cx)), audio);
        if !gif {
            [opts.system_audio, opts.microphone] = asked;
        }
        let own = slot.clone();
        let begun = Instant::now();
        let started = cx
            .background_spawn(t.follow(async move {
                let rec = Recorder::start_prepared(opts, prepared)?;
                // Cancelled while the recorder was starting.
                if CANCEL.load(Ordering::SeqCst) {
                    rec.abort();
                    return Ok(None);
                }
                let missing = rec.missing_sound().to_vec();
                *slot.lock().map_err(|_| anyhow::anyhow!("recorder lock poisoned"))? = Some(rec);
                anyhow::Ok(Some(missing))
            }))
            .await;
        match started {
            Ok(Some(missing)) => cx.update(|cx| {
                if let Some(rec) = cancelled_start(&own, &CANCEL) {
                    log::info!("{t}recording cancelled just as it started");
                    close_windows(bar, borders, cam, cx);
                    // It holds the file's name until its files are gone.
                    let writing = (reserved, Counted::new(&WRITING));
                    cx.background_spawn(async move {
                        rec.abort();
                        drop(writing);
                    })
                    .detach();
                    return crate::command::reply(reply, Reply::cancelled());
                }
                log::info!("{t}recording runs after {} ms", ms(begun));
                tell_missing(missing, cx);
                // A sound button may have been pressed while the recorder was starting.
                if !gif {
                    let now = sources_of(&settings_for(workflow.as_deref(), cx), audio);
                    for source in SoundSource::ALL.into_iter().filter(|s| now[*s as usize] != asked[*s as usize]) {
                        switch_sound(own.clone(), source, now[source as usize], cx);
                    }
                }
                AppState::update_config(cx, |c| c.output.auto_increment += 1);
                if let Some(h) = bar {
                    let _ = h.update(cx, |b, _, cx| {
                        b.phase = Phase::Recording;
                        b.fps = Some(fps_used);
                        cx.notify();
                    });
                }
                for h in &borders {
                    let _ = h.update(cx, |b, _, cx| {
                        b.waiting = false;
                        cx.notify();
                    });
                }
                cx.set_global(RecordingGlobal { current: Current(Some(own.clone())), bar, borders, cam, origin: Some(origin), workflow, task: Some(t), output: Some(reserved), names: recorded_names });
                crate::app::set_tray_recording(true, cx);
                watch(own, cx);
                crate::command::reply(reply, Reply::data(serde_json::json!({ "file": output })));
            }),
            Ok(None) => {
                log::info!("{t}recording cancelled while it started");
                close(cx);
                crate::command::reply(reply, Reply::cancelled());
            }
            Err(e) => {
                close(cx);
                fail(&e, reply, cx)
            }
        }
    })
    .detach();
}

/// Close the bar and the borders once the current update ends: Stop and Discard are
/// clicks on the bar, and a window can't be reached while it handles its own click (the bar
/// then stayed on the screen until Captare was closed).
fn close_windows(bar: Option<WindowHandle<Bar>>, borders: Vec<WindowHandle<Border>>, cam: Option<gpui::AnyWindowHandle>, cx: &mut App) {
    crate::ui::tools_more::mark_mouse_while_recording(false, cx);
    cx.defer(move |cx| {
        let handles = bar.map(gpui::AnyWindowHandle::from).into_iter().chain(borders.into_iter().map(Into::into)).chain(cam);
        for h in handles {
            if let Err(e) = h.update(cx, |_, w, _| w.remove_window()) {
                log::debug!("a recording window was already closed: {e:#}");
            }
        }
    });
}

/// Finish the recording when the recorder ends on its own: the maximum duration was
/// reached, or the pipeline exited (the shared screen went away, an encoder failed).
/// Say which sound sources are not recorded.
fn tell_missing(missing: Vec<SoundSource>, cx: &App) {
    for s in missing {
        log::warn!("{s:?} sound is not recorded: no device works");
        let what = match s {
            SoundSource::System => tr("The system sound is not being recorded: no output device works."),
            SoundSource::Microphone => tr("The microphone is not being recorded: none was found or it can't be used."),
        };
        crate::pipeline::notify_text(tr("Sound not recorded"), what, cx);
    }
}

/// Sound switches on their way to the recorder.
static SWITCHING: AtomicUsize = AtomicUsize::new(0);

/// Switch one sound source of the recording of `slot`.
fn switch_sound(slot: Slot, source: SoundSource, on: bool, cx: &App) {
    /// The last wish for each source: presses in a row end with it, in whatever order they
    /// get the lock.
    static WANTED: [AtomicBool; 2] = [AtomicBool::new(false), AtomicBool::new(false)];
    let wanted = &WANTED[source as usize];
    wanted.store(on, Ordering::SeqCst);
    let switching = Counted::new(&SWITCHING);
    cx.background_spawn(async move {
        if let Ok(mut g) = slot.lock()
            && let Some(r) = g.as_mut()
        {
            r.set_sound(source, wanted.load(Ordering::SeqCst));
            // While the recorder is still locked: whoever reads it next reads this.
            drop(switching);
        }
    })
    .detach();
}

fn watch(slot: Slot, cx: &mut App) {
    cx.spawn(async move |cx| {
        loop {
            cx.background_executor().timer(Duration::from_millis(500)).await;
            // Never wait for the lock here: a pause holds it while the recorder finishes.
            let mut missing = Vec::new();
            let running = match slot.try_lock() {
                Ok(mut s) => s.as_mut().map(|r| {
                    missing = r.take_late_missing();
                    r.is_running()
                }),
                Err(std::sync::TryLockError::WouldBlock) => Some(true),
                Err(_) => None,
            };
            if !missing.is_empty() {
                cx.update(|cx| tell_missing(missing, cx));
            }
            match running {
                Some(true) => {}
                // Stopped by the user (the slot was emptied) or the lock is poisoned.
                None => break,
                Some(false) => {
                    // Not when it is being stopped already: that would stop the next one.
                    cx.update(|cx| {
                        if is_current(&slot, cx) {
                            log::info!("recording ended on its own; finishing it");
                            stop(false, cx);
                        }
                    });
                    break;
                }
            }
        }
    })
    .detach();
}

/// The recording settings of `workflow`: its own, or the global ones.
pub(crate) fn settings_for(workflow: Option<&str>, cx: &App) -> captare_core::config::RecordingSettings {
    let c = AppState::config(cx);
    c.task_for(workflow).recording.unwrap_or_else(|| c.recording.clone())
}

/// The sources `r` asks for, muted or not, as (system, microphone). Only the sound (`audio`)
/// records the system's when none is chosen.
fn asked_for(r: &captare_core::config::RecordingSettings, audio: bool) -> [bool; 2] {
    [r.record_system_audio || audio && !r.record_microphone, r.record_microphone]
}

/// Which of them a recording with `r` begins with: only the sound is never muted.
fn sources_of(r: &captare_core::config::RecordingSettings, audio: bool) -> [bool; 2] {
    asked_for(r, audio).map(|asked| asked && (audio || !r.sound_off))
}

/// Choose whether recordings have `source`, leaving the other one as it is. `running` says
/// that the recording is under way, not still to begin.
fn choose_source(r: &mut captare_core::config::RecordingSettings, audio: bool, source: SoundSource, on: bool, running: bool) {
    if !audio {
        let mut chosen = sources_of(r, false);
        chosen[source as usize] = on;
        r.set_sources(chosen[0], chosen[1]);
        return;
    }
    // Only the sound needs a source to begin with: the only one stays.
    let mut left = sources_of(r, true);
    left[source as usize] = false;
    if !on && !running && left == [false; 2] {
        return;
    }
    // It ignores "sound off" and may take a source nobody chose: videos get neither change.
    match source {
        SoundSource::System => r.record_system_audio = on,
        SoundSource::Microphone => r.record_microphone = on,
    }
}

/// Update the recording settings of `workflow` (its own, or the global ones).
fn save_rec(c: &mut captare_core::Config, workflow: Option<&str>, f: impl FnOnce(&mut captare_core::config::RecordingSettings)) {
    use captare_core::task::TaskGroup;
    let own = workflow.and_then(|n| c.workflows.iter().position(|w| w.name == n)).filter(|i| c.workflow_has_own(*i, TaskGroup::Recording));
    match own {
        Some(i) => c.edit_workflow(i, TaskGroup::Recording, |c| f(&mut c.recording)),
        None => f(&mut c.recording),
    }
}

/// Switch the sound of the recordings of `workflow` (its own setting, or the global one).
fn save_sound(c: &mut captare_core::Config, workflow: Option<&str>, on: bool) {
    save_rec(c, workflow, |r| r.set_sound(on));
}

/// The frame rate of a recording showing `shown`: the one set, or its monitor's refresh rate.
fn frame_rate(r: &captare_core::config::RecordingSettings, gif: bool, shown: Option<Rect>) -> u32 {
    let (fixed, monitor) = if gif { (r.gif_fps, r.gif_fps_monitor) } else { (r.fps, r.fps_monitor) };
    let rate = if monitor { crate::ui::window::known_layout().and_then(|l| l.refresh_at(shown)).unwrap_or(fixed) } else { fixed };
    rate.clamp(1, 240)
}

/// A file name for a recording in `dir` under the task's names, its folder made.
/// Never an existing recording, or one still being finished.
fn reserve_in(task: &TaskSettings, ctx: &NameContext, ext: &str, dir: &Path) -> anyhow::Result<Reserved> {
    let output = crate::headless::output_path(task, ctx, ext, dir)?;
    if let Some(parent) = output.parent() {
        fsutil::ensure_dir(parent, 0o755)?;
    }
    Reserved::new(&output)
}

/// Use the default device where the chosen one isn't connected, also for a source that may be
/// switched on later, and say so for one that is asked for.
async fn check_devices(opts: &mut RecordingOptions, cx: &mut gpui::AsyncApp) {
    let wanted = |o: &RecordingOptions| [(SoundSource::System, o.system_audio, o.sound.system_device.clone()), (SoundSource::Microphone, o.microphone, o.sound.microphone_device.clone())];
    let chosen: Vec<_> = wanted(opts).into_iter().filter(|(_, _, id)| !id.is_empty()).collect();
    if chosen.is_empty() {
        return;
    }
    let there = match cx.background_spawn(async { record::sound_devices() }).await {
        Ok(d) => d,
        // The recorder falls back by itself where it can.
        Err(e) => return log::warn!("the sound devices could not be listed: {e:#}"),
    };
    for (source, asked, id) in chosen {
        if there.iter().any(|d| d.source == source && d.id == id) {
            continue;
        }
        log::warn!("the chosen {source:?} device is not connected: the default one is used");
        let what = match source {
            SoundSource::System => {
                opts.sound.system_device.clear();
                tr("The chosen output is not connected, so the default one is recorded.")
            }
            SoundSource::Microphone => {
                opts.sound.microphone_device.clear();
                tr("The chosen microphone is not connected, so the default one is recorded.")
            }
        };
        if asked {
            cx.update(|cx| crate::pipeline::notify_text(tr("Another sound device is used"), what, cx));
        }
    }
}

fn options(origin: &Origin, shown: Option<Rect>, task: &TaskSettings, names: NameContext, cx: &App) -> anyhow::Result<(RecordingOptions, Reserved)> {
    let c = AppState::config(cx);
    let r = task.recording.as_ref().unwrap_or(&c.recording);
    let (gif, audio) = (origin.gif, origin.target == Target::Audio);
    let format = if gif { r.gif_format } else { r.format };
    let extension = if audio { "m4a" } else { format.extension() };
    let ctx = NameContext { auto_increment: c.output.auto_increment + 1, ..names };
    let output = match reserve_in(task, &ctx, extension, &r.output_dir) {
        Ok(o) => o,
        Err(e) => {
            // The folder is missing, full or read-only: record into the second one, else into
            // Captare's own, rather than not at all.
            let flat = TaskSettings { subfolder_template: String::new(), ..task.clone() };
            let spares = c.output.spare_dirs();
            let reserve = |(i, spare): (usize, &std::path::PathBuf)| {
                let own = i + 1 == spares.len();
                let r = if own { fsutil::ensure_private_dir(spare).map_err(anyhow::Error::from).and_then(|_| reserve_in(&flat, &ctx, extension, spare)) } else { reserve_in(task, &ctx, extension, spare) };
                r.inspect_err(|e2| log::error!("{}no recording file in {} either: {e2:#}", crate::trail::current(), spare.display())).ok()
            };
            let Some(o) = spares.iter().enumerate().find_map(reserve) else { return Err(e) };
            let shown = anyhow::anyhow!("{e:#}\n{}", trf!("The recording is saved to {path}", path = o.0.display()));
            log::error!("{}the recordings folder can't be used: {shown:#}", crate::trail::current());
            crate::pipeline::show_error(tr("Cannot record into the recordings folder"), &shown, cx);
            o
        }
    };
    let [system, microphone] = asked_for(r, audio);
    let opts = RecordingOptions {
        region: origin.area.region,
        monitor: None,
        window: origin.area.window,
        window_id: origin.area.chosen.as_ref().filter(|_| origin.area.window).map(|w| w.id.clone()),
        follow_window: r.follow_window,
        audio_only: audio,
        sound: record::SoundOptions {
            system_device: r.speaker_device.id.clone(),
            microphone_device: r.microphone_device.id.clone(),
            system_volume: r.system_volume,
            microphone_volume: r.microphone_volume,
        },
        format,
        encoder: r.encoder,
        codec: r.codec,
        fps: frame_rate(r, gif, shown),
        quality: r.quality.min(51),
        show_cursor: r.show_cursor,
        system_audio: system && !gif,
        microphone: microphone && !gif,
        sound_off: r.sound_off && !audio,
        max_duration_secs: r.max_duration,
        upscale: captare_capture::record::Upscale { factor: r.resolution.factor(), sharp: r.resolution_filter == captare_core::config::ResolutionFilter::Sharp },
        output: output.0.clone(),
    };
    Ok((opts, output))
}

/// What the recording bar asks before the recording is thrown away.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ask {
    Discard,
    Restart,
}

/// Discard the recording, or start it again; the bar asks first (a second press is the
/// answer), unless that is switched off or no bar is shown.
pub fn discard(what: Ask, cx: &mut App) {
    if let Some(g) = cx.try_global::<RecordingGlobal>().filter(|g| g.current.0.is_some())
        && let Some(bar) = g.bar
        && settings_for(g.workflow.as_deref(), cx).confirm_discard
        && let Ok(true) = bar.update(cx, |b, _, cx| {
            cx.notify();
            b.ask.replace(what) != Some(what)
        })
    {
        return;
    }
    discard_now(what, cx);
}

fn discard_now(what: Ask, cx: &mut App) {
    match what {
        Ask::Discard => stop(true, cx),
        Ask::Restart => restart(cx),
    }
}

/// Throw the recording away and record the same again.
fn restart(cx: &mut App) {
    if !is_recording(cx) {
        return log::info!("nothing to restart: not recording");
    }
    // Asked first: the recorder is kept only here, so what is taken has to be stopped too.
    if STARTING.swap(true, Ordering::SeqCst) {
        return log::info!("restart skipped: another recording is already starting");
    }
    let Some(RecordingGlobal { current: Current(Some(slot)), origin: Some(o), workflow, task, output, .. }) = take_recording(cx) else {
        return STARTING.store(false, Ordering::SeqCst);
    };
    let t = task.unwrap_or_else(Task::start);
    log::info!("{t}recording discarded, to start again");
    cx.spawn(async move |cx| {
        // The old one is out of the way first: the new one takes its place and its name.
        cx.background_spawn(async move {
            if let Some(rec) = slot.lock().ok().and_then(|mut s| s.take()) {
                rec.abort();
            }
        })
        .await;
        drop(output);
        cx.update(|cx| {
            STARTING.store(false, Ordering::SeqCst);
            begin(o.gif, o.target, Some(o.area), workflow, None, false, cx);
        });
    })
    .detach();
}

/// The recording that runs, no longer Captare's current one: its windows close.
fn take_recording(cx: &mut App) -> Option<RecordingGlobal> {
    let none = RecordingGlobal { current: Current(None), bar: None, borders: Vec::new(), cam: None, origin: None, workflow: None, task: None, output: None, names: NameContext::default() };
    let mut g = std::mem::replace(cx.try_global::<RecordingGlobal>().is_some().then(|| cx.global_mut::<RecordingGlobal>())?, none);
    close_windows(g.bar.take(), std::mem::take(&mut g.borders), g.cam.take(), cx);
    crate::app::set_tray_recording(false, cx);
    Some(g)
}

pub fn stop(abort: bool, cx: &mut App) {
    stop_with(abort, None, cx);
}

/// [`stop`] answering `reply` once the file has been processed (with its path and link).
pub fn stop_with(abort: bool, reply: Option<Responder>, cx: &mut App) {
    let Some(slot) = current_slot(cx) else {
        // During the countdown: cancel it.
        if STARTING.load(Ordering::SeqCst) && !AppState::get(cx).overlay_open {
            log::info!("the recording being started is cancelled");
            CANCEL.store(true, Ordering::SeqCst);
            return crate::command::reply(reply, Reply::cancelled());
        }
        log::info!("nothing to stop: not recording");
        return crate::command::reply(reply, Reply::error("not recording"));
    };
    let Some(RecordingGlobal { workflow, task, output, names, .. }) = take_recording(cx) else { return };
    let t = task.unwrap_or_else(Task::start);
    log::info!("{t}recording {}", if abort { "discarded" } else { "stopped; finishing the file" });
    let task = AppState::config(cx).task_for(workflow.as_deref());
    let writing = Counted::new(&WRITING);
    t.spawn(cx, async move |cx| {
        // Its name is free for others once the file is there (or given up).
        let _output = output;
        // Off the UI thread: a pause in progress holds the lock until the recorder finishes.
        let rec = cx.background_spawn(async move { slot.lock().ok().and_then(|mut s| s.take()) }).await;
        let Some(rec) = rec else {
            log::warn!("{t}the recording had already ended");
            return crate::command::reply(reply, Reply::error("the recording already ended"));
        };
        if abort {
            cx.background_spawn(async move { rec.abort() }).await;
            cx.update(|cx| crate::pipeline::notify_text_for(&task, tr("Recording discarded"), "", cx));
            return crate::command::reply(reply, Reply::ok());
        }
        // Shown until the file is done (it took its full time, under the next pop-up).
        let busy = crate::ui::toast::busy_id();
        cx.update(|cx| crate::pipeline::notify_busy_for(&task, tr("Finishing recording…"), busy, cx));
        let begun = Instant::now();
        let res = cx.background_spawn(t.follow(async move { rec.stop() })).await;
        cx.update(|cx| crate::ui::toast::done(busy, cx));
        let _processing = Counted::new(&PROCESSING);
        drop(writing);
        cx.update(|cx| crate::pipeline::play_for(&task, captare_tools::sound::Sound::RecordStop, cx));
        match res {
            Ok(done) => {
                log::info!("{t}recording finished in {} ms: {}, {} bytes", ms(begun), done.file.display(), std::fs::metadata(&done.file).map(|m| m.len()).unwrap_or(0));
                if !done.separate_sound.is_empty() {
                    log::warn!("{t}the sound could not be added to the video; saved separately: {}", record::list(&done.separate_sound));
                    cx.update(|cx| crate::pipeline::notify_text_for(&task, tr("The sound could not be added to the video"), trf!("It was saved separately: {files}", files = record::list(&done.separate_sound)), cx));
                }
                let path = done.file;
                let kind = match path.extension().and_then(|e| e.to_str()) {
                    Some("gif" | "apng" | "webp") => EntryKind::Image,
                    Some("m4a" | "wav") => EntryKind::File,
                    _ => EntryKind::Video,
                };
                let out = crate::pipeline::process_file(path, kind, names, task, cx).await;
                crate::command::reply(reply, out.into_reply());
            }
            Err(e) => {
                cx.update(|cx| match e.downcast_ref::<record::Kept>() {
                    Some(k) => {
                        log::error!("{t}recording not finished: {e:#}; kept: {}", k.list());
                        let text = trf!("What was recorded is kept: {files}", files = k.list());
                        crate::pipeline::show_error(tr("Recording not finished"), &anyhow::anyhow!(text), cx)
                    }
                    None => crate::pipeline::error(tr("Recording failed"), &e, cx),
                });
                crate::command::reply(reply, Reply::error(format!("{e:#}")));
            }
        }
    })
    .detach();
}

/// Pause (`Some(true)`), resume (`Some(false)`) or toggle (`None`) the recording,
/// answering `reply` with whether it is paused.
pub fn pause_with(want: Option<bool>, reply: Option<Responder>, cx: &mut App) {
    let Some(slot) = current_slot(cx) else {
        log::info!("nothing to pause: not recording");
        return crate::command::reply(reply, Reply::error("not recording"));
    };
    let t = cx.try_global::<RecordingGlobal>().and_then(|g| g.task).unwrap_or_else(Task::start);
    t.spawn(cx, async move |cx| {
        let own = slot.clone();
        let res = cx
            .background_spawn(async move {
                let mut g = slot.lock().map_err(|_| anyhow::anyhow!("recorder lock poisoned"))?;
                let r = g.as_mut().ok_or_else(|| anyhow::anyhow!("the recording already ended"))?;
                // Already as asked: nothing to do (a second Pause click queued behind a
                // pause still finishing its part must not resume).
                let target = want.unwrap_or(!r.is_paused());
                if target != r.is_paused() {
                    if target {
                        r.pause()?;
                    } else {
                        r.resume()?;
                    }
                }
                anyhow::Ok(r.is_paused())
            })
            .await;
        cx.update(|cx| match res {
            Ok(paused) => {
                log::info!("{t}recording {}", if paused { "paused" } else { "goes on" });
                // Stopped meanwhile: the bar on the screen may be the next recording's.
                if let Some(g) = cx.try_global::<RecordingGlobal>().filter(|g| g.current.is(&own)) {
                    let (bar, borders) = (g.bar, g.borders.clone());
                    if let Some(h) = bar {
                        let _ = h.update(cx, |b, _, cx| {
                            b.paused = paused;
                            cx.notify();
                        });
                    }
                    for h in borders {
                        let _ = h.update(cx, |b, _, cx| {
                            b.paused = paused;
                            cx.notify();
                        });
                    }
                }
                crate::command::reply(reply, Reply::data(serde_json::json!({ "paused": paused })));
            }
            Err(e) => {
                crate::pipeline::error(tr("Cannot pause the recording"), &e, cx);
                crate::command::reply(reply, Reply::error(format!("{e:#}")));
            }
        });
    })
    .detach();
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// Framing the region and adjusting camera/audio/cursor before starting.
    PreRecord,
    /// Counting down to the start (or starting the recorder once it reaches zero).
    Countdown,
    Recording,
}

struct Bar {
    phase: Phase,
    /// The workflow that records (it may have its own sound setting).
    workflow: Option<String>,
    starts_at: Instant,
    slot: Slot,
    gif: bool,
    /// Only the sound is recorded.
    audio: bool,
    /// The question shown instead of the buttons.
    ask: Option<Ask>,
    /// Stop after this many seconds (0 = no limit): the timer then counts down.
    max: u32,
    paused: bool,
    /// Last values read from the recorder (it is locked while a pause finishes).
    elapsed: Duration,
    can_pause: bool,
    /// The sources switched on in the recording that runs, as (system, microphone); `None`
    /// until it is read, and where there is no sound to switch.
    heard: Option<[bool; 2]>,
    /// What is recorded, for the frame rate of its monitor.
    shown: Option<Rect>,
    /// The frame rate this recording has (set when it starts).
    fps: Option<u32>,
    /// Last window width applied so the bar stays tightly proportional to its items.
    last_w: f32,
    /// For the blinking dot.
    born: Instant,
    /// The bar takes the keys once it is clicked (it never takes them by itself: the
    /// recorded program keeps the keyboard).
    focus: gpui::FocusHandle,
}

/// What a key does on the recording bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BarKey {
    Pause,
    Stop,
    Discard,
    Sound,
    Cursor,
    FrameRate,
    Restart,
}

/// The single keys of the recording bar, like the capture overlay's: no modifiers.
fn bar_key(key: &str) -> Option<BarKey> {
    Some(match key {
        "p" | "space" => BarKey::Pause,
        "s" | "enter" => BarKey::Stop,
        "escape" => BarKey::Discard,
        "m" => BarKey::Sound,
        "c" => BarKey::Cursor,
        "f" => BarKey::FrameRate,
        "r" => BarKey::Restart,
        _ => return None,
    })
}

/// Live webcam preview shown during the pre-recording phase.
struct PreviewCam(Option<gpui::AnyWindowHandle>);
impl Global for PreviewCam {}

fn set_preview_cam(cam: Option<gpui::AnyWindowHandle>, cx: &mut App) {
    if let Some(old) = take_preview_cam(cx) {
        let _ = old.update(cx, |_, w, _| w.remove_window());
    }
    cx.set_global(PreviewCam(cam));
}

fn take_preview_cam(cx: &mut App) -> Option<gpui::AnyWindowHandle> {
    cx.has_global::<PreviewCam>().then(|| cx.global_mut::<PreviewCam>().0.take()).flatten()
}

fn refresh_preview_cam(workflow: Option<&str>, region: Option<Rect>, cx: &mut App) {
    let s = settings_for(workflow, cx).webcam;
    let cam = crate::ui::webcam::open(&s, region, cx);
    set_preview_cam(cam, cx);
}

impl Bar {
    /// What the recording that runs has on; before it runs, what it will have.
    fn sources(&self, r: &captare_core::config::RecordingSettings) -> [bool; 2] {
        self.heard.filter(|_| self.phase == Phase::Recording).unwrap_or_else(|| sources_of(r, self.audio))
    }

    /// A source's button: switches it for this recording, and the ones after it.
    fn set_source(&mut self, source: SoundSource, on: bool, cx: &mut Context<Self>) {
        log::info!("{source:?} sound switched {} on the recording bar", if on { "on" } else { "off" });
        let (workflow, audio, running) = (self.workflow.clone(), self.audio, self.phase == Phase::Recording);
        AppState::update_config(cx, move |c| save_rec(c, workflow.as_deref(), |r| choose_source(r, audio, source, on, running)));
        if running {
            self.switch_live(source, on, cx);
        }
        // Task Settings and the main window show the same switches.
        cx.refresh_windows();
    }

    /// Switch a source of the recording that runs.
    fn switch_live(&mut self, source: SoundSource, on: bool, cx: &App) {
        if let Some(heard) = &mut self.heard {
            heard[source as usize] = on;
        }
        switch_sound(self.slot.clone(), source, on, cx);
    }

    /// The sound key: all sound off, or back on, for this recording and the ones after it.
    fn toggle_sound(&mut self, cx: &mut Context<Self>) {
        if self.gif || self.audio || !cfg!(any(windows, target_os = "linux")) {
            return;
        }
        let on = self.sources(&settings_for(self.workflow.as_deref(), cx)) == [false; 2];
        log::info!("sound switched {} on the recording bar", if on { "on" } else { "off" });
        let workflow = self.workflow.clone();
        AppState::update_config(cx, move |c| save_sound(c, workflow.as_deref(), on));
        if self.phase == Phase::Recording {
            let now = sources_of(&settings_for(self.workflow.as_deref(), cx), false);
            for source in SoundSource::ALL {
                self.switch_live(source, now[source as usize], cx);
            }
        }
        cx.refresh_windows();
    }

    fn open_frame_rates(&self, (x, y): (f32, f32), cx: &mut Context<Self>) {
        let (gif, workflow, recording) = (self.gif, self.workflow.clone(), self.phase == Phase::Recording);
        log::info!("frame rates opened on the recording bar");
        cx.defer(move |cx| crate::ui::tray_menu::open_frame_rate_menu(x as i32, y as i32, gif, recording, workflow, cx));
    }

    fn key(&mut self, ev: &gpui::KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let m = &ev.keystroke.modifiers;
        if ev.is_held || m.control || m.alt || m.platform || m.shift || m.function {
            return;
        }
        let Some(k) = bar_key(ev.keystroke.key.as_str()) else { return };
        log::info!("recording bar key: {k:?}");
        // The question takes the keys: Enter (or R again for restart) does it; Esc and any other key keep the recording.
        if let Some(ask) = self.ask.take() {
            cx.notify();
            cx.stop_propagation();
            if ev.keystroke.key == "enter" || (ask == Ask::Restart && k == BarKey::Restart) {
                cx.defer(move |cx| discard_now(ask, cx));
            }
            return;
        }
        match (self.phase, k) {
            (Phase::PreRecord, BarKey::Stop | BarKey::Pause | BarKey::Restart) => GO.store(true, Ordering::SeqCst),
            (Phase::PreRecord, BarKey::Discard) => CANCEL.store(true, Ordering::SeqCst),
            (Phase::PreRecord, BarKey::Cursor) => {
                let wf = self.workflow.clone();
                AppState::update_config(cx, move |c| save_rec(c, wf.as_deref(), |r| r.show_cursor = !r.show_cursor));
                cx.notify();
            }
            // Before the recording it is the system sound's button.
            (Phase::PreRecord, BarKey::Sound) if !self.gif => {
                let on = !self.sources(&settings_for(self.workflow.as_deref(), cx))[SoundSource::System as usize];
                self.set_source(SoundSource::System, on, cx);
            }
            (Phase::Countdown, BarKey::Discard) => CANCEL.store(true, Ordering::SeqCst),
            (Phase::Recording, BarKey::Pause) if self.can_pause => pause_with(Some(!self.paused), None, cx),
            (Phase::Recording, BarKey::Stop) => stop(false, cx),
            (Phase::Recording, BarKey::Discard) => cx.defer(|cx| discard(Ask::Discard, cx)),
            (Phase::Recording, BarKey::Restart) => cx.defer(|cx| discard(Ask::Restart, cx)),
            (_, BarKey::Sound) => self.toggle_sound(cx),
            (_, BarKey::FrameRate) if !self.audio => {
                // Under the bar, at its frame rate.
                let b = window.bounds();
                let p = (f32::from(b.origin.x + b.size.width) - 150.0, f32::from(b.origin.y + b.size.height));
                self.open_frame_rates(p, cx);
            }
            _ => return,
        }
        cx.stop_propagation();
    }

    /// The bar without what is on it — matches the capture overlay's toolbar and quick
    /// action bar (`rounded_lg`, `p(4)`, `gap(2)`, `bg(0.96)`, `border_1`, `shadow_lg`).
    fn root(&self, t: &Theme, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        div()
            .id("recording-bar")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|b, ev: &gpui::KeyDownEvent, window, cx| b.key(ev, window, cx)))
            // A click hands the keys to the bar (see `BarKey`).
            .on_mouse_down(gpui::MouseButton::Left, cx.listener(|b, _, window, cx| b.focus.focus(window, cx)))
            .size_full()
            .flex()
            .items_center()
            .gap(px(2.0))
            .p(px(4.0))
            .rounded_lg()
            .bg(with_alpha(t.bg, 0.96))
            .border_1()
            .border_color(t.border)
            .shadow_lg()
            .text_color(t.text)
            .map(|d| crate::ui::widgets::ThemeFont::theme_font(d, t))
    }

    /// Asks before the recording, which goes on meanwhile, is thrown away.
    fn question(&self, ask: Ask, t: &Theme, cx: &mut Context<Self>) -> gpui::Div {
        use crate::ui::widgets::{ButtonKind, button};
        let (text, yes) = match ask {
            Ask::Discard => (tr("Discard the recording?"), tr("Discard")),
            Ask::Restart => (tr("Discard and start again?"), tr("Restart")),
        };
        div()
            .flex_1()
            .min_w_0()
            .flex()
            .items_center()
            .gap_2()
            .child(div().flex_1().min_w_0().truncate().text_sm().child(text))
            .child(button("bar-yes", yes, ButtonKind::Danger, t).on_click(move |_, _, cx| cx.defer(move |cx| discard_now(ask, cx))))
            .child(button("bar-no", tr("Keep"), ButtonKind::Normal, t).on_click(cx.listener(|b, _, _, cx| {
                b.ask = None;
                cx.notify();
            })))
    }
}

impl Render for Bar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = Theme::get(cx).clone();
        let r = settings_for(self.workflow.as_deref(), cx);
        if self.phase == Phase::Recording
            && let Ok(g) = self.slot.try_lock()
            && let Some(rec) = g.as_ref()
        {
            self.elapsed = rec.elapsed();
            self.paused = rec.is_paused();
            self.can_pause = rec.can_pause();
            // The icons say what the recorder does, whatever the settings say by now.
            if SWITCHING.load(Ordering::SeqCst) == 0 {
                self.heard = rec.sound();
            }
        }
        let cam_blocked = captare_capture::webcam::blocked();
        let asking = self.ask.filter(|_| self.phase == Phase::Recording);
        let mut target_w = bar_width(self.gif, self.audio, cam_blocked);
        if asking.is_some() {
            target_w = target_w.max(380.0);
        }
        if (target_w - self.last_w).abs() > 0.5 {
            self.last_w = target_w;
            window.resize(size(px(target_w), px(BAR_H)));
        }
        let mmss = |s: u64| format!("{:02}:{:02}", s / 60, s % 60);
        if let Some(ask) = asking {
            return self.root(&t, cx).px_2().child(crate::ui::widgets::icon("alert", t.warning, 16.0)).child(self.question(ask, &t, cx)).into_any_element();
        }
        let blink = (self.born.elapsed().as_millis() / 600).is_multiple_of(2);
        let (dot, label) = match self.phase {
            Phase::PreRecord => (t.text_muted, tr("Ready").to_string()),
            Phase::Countdown => {
                let left = self.starts_at.saturating_duration_since(Instant::now());
                let text = if left.is_zero() { tr("Starting…").to_string() } else { trf!("Starting in {n}", n = left.as_secs_f32().ceil() as u32) };
                (t.warning, text)
            }
            Phase::Recording => {
                let secs = self.elapsed.as_secs();
                let time = if self.max > 0 { mmss((self.max as u64).saturating_sub(secs)) } else { mmss(secs) };
                let gif = if self.gif { "GIF  " } else { "" };
                if self.paused {
                    (t.warning, format!("{gif}{time}  {}", tr("Paused")))
                } else {
                    (if blink { t.danger } else { with_alpha(t.danger, 0.35) }, format!("{gif}{time}"))
                }
            }
        };
        let cam_on = r.webcam.show && !cam_blocked;
        let [sys_on, mic_on] = self.sources(&r);
        let cursor_on = r.show_cursor;
        let hover = t.surface_hover;
        let wf = self.workflow.clone();
        let region = self.shown;
        let phase = self.phase;
        let sep = || div().flex_none().w(px(1.0)).h(px(20.0)).mx(px(3.0)).bg(t.border);
        let grip = div()
            .id("bar-grip")
            .flex_none()
            .w(px(16.0))
            .h(px(32.0))
            .flex()
            .items_center()
            .justify_center()
            .child(crate::ui::widgets::icon("grip", t.text_muted, 16.0));
        let chev = |id: &'static str, tip: &'static str, kind: OptionKind| {
            let wf = wf.clone();
            div()
                .id(id)
                .flex_none()
                .w(px(14.0))
                .h(px(32.0))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(t.radius))
                .cursor_pointer()
                .hover(move |s| s.bg(hover))
                .active(|s| s.opacity(0.8))
                .tooltip(crate::ui::widgets::tooltip_text(tip))
                .child(crate::ui::widgets::icon("chevron-down", t.text_muted, 12.0))
                .on_click(move |ev: &gpui::ClickEvent, window, cx| {
                    let p = window.bounds().origin + ev.position();
                    let wf = wf.clone();
                    cx.defer(move |cx| open_option_menu(kind, (f32::from(p.x) as i32, f32::from(p.y) as i32), wf, region, cx));
                })
        };
        // Exact same `tool_button`/`selectable` look as every floating bar (`32×32`, `42 px` tall).
        let toggle_icon = |id: &'static str, icon_name: &'static str, on: bool, enabled: bool, tip: &'static str| {
            let color = if !enabled {
                with_alpha(t.text_muted, 0.45)
            } else if on {
                t.accent
            } else {
                t.text
            };
            let btn = div()
                .id(id)
                .flex_none()
                .size(px(32.0))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(t.radius))
                .when(enabled, |d| d.cursor_pointer().hover(move |s| s.bg(hover)).active(|s| s.opacity(0.8)))
                .tooltip(crate::ui::widgets::tooltip_text(tip))
                .child(crate::ui::widgets::icon(icon_name, color, 18.0));
            crate::ui::widgets::selectable(btn, on && enabled, &t)
        };
        let wf_cam = self.workflow.clone();
        let wf_cur = self.workflow.clone();
        let mut el = self
            .root(&t, cx)
            .child(grip)
            .child(div().flex_none().size(px(10.0)).rounded_full().bg(dot))
            .child(div().flex_1().min_w_0().truncate().pl(px(2.0)).pr(px(2.0)).text_sm().font_weight(gpui::FontWeight::MEDIUM).child(label))
            .child(sep());
        if !self.audio {
            el = el.child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .child(
                        toggle_icon(
                            "bar-cam",
                            if cam_on { "video" } else { "video-off" },
                            cam_on,
                            !cam_blocked,
                            if cam_blocked {
                                tr("Webcam (Blocked in Settings)")
                            } else if cam_on {
                                tr("Turn Webcam Off")
                            } else {
                                tr("Turn Webcam On")
                            },
                        )
                        .when(!cam_blocked, |d| {
                            d.on_click(move |_, _, cx| {
                                let wf = wf_cam.clone();
                                AppState::update_config(cx, move |c| save_rec(c, wf.as_deref(), |r| r.webcam.show = !r.webcam.show));
                                if phase == Phase::PreRecord {
                                    refresh_preview_cam(wf_cam.as_deref(), region, cx);
                                }
                                cx.refresh_windows();
                            })
                        }),
                    )
                    .when(!cam_blocked, |d| d.child(chev("bar-cam-menu", tr("Webcam Options"), OptionKind::Webcam))),
            );
        }
        if !self.gif {
            el = el
                .child(
                    div()
                        .flex_none()
                        .flex()
                        .items_center()
                        .child(
                            toggle_icon(
                                "bar-sys",
                                if sys_on { "sound" } else { "sound-off" },
                                sys_on,
                                true,
                                {
                                    let tip = if sys_on { tr("Turn System Audio Off") } else { tr("Turn System Audio On") };
                                    // Afterwards the key switches all sound.
                                    if phase == Phase::PreRecord { with_key(tip, "M") } else { tip }
                                },
                            )
                            // What the button shows is what it does.
                            .on_click(cx.listener(move |b, _, _, cx| b.set_source(SoundSource::System, !sys_on, cx))),
                        )
                        .child(chev("bar-sys-menu", tr("System Audio Options"), OptionKind::Speaker)),
                )
                .child(
                    div()
                        .flex_none()
                        .flex()
                        .items_center()
                        .child(
                            toggle_icon(
                                "bar-mic",
                                if mic_on { "mic" } else { "mic-off" },
                                mic_on,
                                true,
                                if mic_on { tr("Turn Microphone Off") } else { tr("Turn Microphone On") },
                            )
                            .on_click(cx.listener(move |b, _, _, cx| b.set_source(SoundSource::Microphone, !mic_on, cx))),
                        )
                        .child(chev("bar-mic-menu", tr("Microphone Options"), OptionKind::Microphone)),
                );
        }
        if !self.audio {
            el = el.child(
                toggle_icon(
                    "bar-cursor",
                    "cursor",
                    cursor_on,
                    true,
                    with_key(if cursor_on { tr("Hide Cursor") } else { tr("Show Cursor") }, "C"),
                )
                .on_click(move |_, _, cx| {
                    let wf = wf_cur.clone();
                    AppState::update_config(cx, move |c| save_rec(c, wf.as_deref(), |r| r.show_cursor = !r.show_cursor));
                    cx.refresh_windows();
                }),
            );
            #[cfg(windows)]
            {
                let mark_on = AppState::config(cx).mouse_highlighter.while_recording;
                el = el.child(
                    div()
                        .flex_none()
                        .flex()
                        .items_center()
                        .child(
                            toggle_icon(
                                "bar-mark",
                                "highlighter",
                                mark_on,
                                true,
                                if mark_on { tr("Turn Mouse Highlighter Off") } else { tr("Turn Mouse Highlighter On") },
                            )
                            .on_click(|_, _, cx| {
                                AppState::update_config(cx, |c| c.mouse_highlighter.while_recording = !c.mouse_highlighter.while_recording);
                                cx.refresh_windows();
                            }),
                        )
                        .child(chev("bar-mark-menu", tr("Mouse Highlighter Options"), OptionKind::Highlighter)),
                );
            }
            // What this recording has; before recording, what it will have.
            let picked = frame_rate(&r, self.gif, self.shown);
            let now = if self.phase == Phase::Recording { self.fps.unwrap_or(picked) } else { picked };
            let tip = with_key(if self.phase == Phase::Recording { tr("Frame Rate (the next recordings)") } else { tr("Frame Rate") }, "F");
            el = el.child(
                div()
                    .id("bar-fps")
                    .flex_none()
                    .h(px(32.0))
                    .px_2()
                    .flex()
                    .items_center()
                    .rounded(px(t.radius))
                    .text_xs()
                    .text_color(t.text_muted)
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover))
                    .tooltip(crate::ui::widgets::tooltip_text(tip))
                    .child(trf!("{n} fps", n = now))
                    .on_click(cx.listener(move |b, ev: &gpui::ClickEvent, window, cx| {
                        let p = window.bounds().origin + ev.position();
                        b.open_frame_rates((f32::from(p.x), f32::from(p.y)), cx);
                    })),
            );
        }
        el = el
            .child(icon_button("settings", tr("Recording Settings"), &t).on_click(|_, _, cx| {
                AppState::get(cx).commands.from("the recording bar").send(crate::command::Command::ShowTaskSettings { page: Some(crate::ui::task_settings::TaskPage::Recording) });
            }))
            .child(sep());
        el = match self.phase {
            Phase::PreRecord => el
                .child(
                    div()
                        .id("bar-record-go")
                        .flex_none()
                        .size(px(32.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(t.radius))
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover))
                        .active(|s| s.opacity(0.8))
                        .tooltip(crate::ui::widgets::tooltip_text(with_key(tr("Start Recording"), "Enter")))
                        .child(crate::ui::widgets::icon("record", t.danger, 18.0))
                        .on_click(|_, _, _| GO.store(true, Ordering::SeqCst)),
                )
                .child(icon_button("close", with_key(tr("Cancel"), "Esc"), &t).on_click(|_, _, _| CANCEL.store(true, Ordering::SeqCst))),
            Phase::Countdown => el.child(icon_button("close", with_key(tr("Cancel"), "Esc"), &t).on_click(|_, _, _| CANCEL.store(true, Ordering::SeqCst))),
            Phase::Recording => el
                .when(self.can_pause, |d| {
                    let (icon, tip) = if self.paused { ("play", tr("Resume")) } else { ("pause", tr("Pause")) };
                    // What the button shows is what it does: clicking Pause twice while the
                    // pause is still finishing pauses once, it does not resume.
                    let pause = !self.paused;
                    d.child(icon_button(icon, with_key(tip, "P"), &t).on_click(move |_, _, cx| pause_with(Some(pause), None, cx)))
                })
                .child(icon_button("stop", with_key(tr("Stop and Save"), "S"), &t).on_click(|_, _, cx| stop(false, cx)))
                .child(icon_button("restart", with_key(tr("Restart"), "R"), &t).on_click(|_, _, cx| cx.defer(|cx| discard(Ask::Restart, cx))))
                .child(icon_button("close", with_key(tr("Discard"), "Esc"), &t).on_click(|_, _, cx| cx.defer(|cx| discard(Ask::Discard, cx)))),
        };
        el.into_any_element()
    }
}

/// The place of a `w`×`h` bar just above region `r` on monitor `m`, or below it when there is
/// no room, in the bar's own units.
pub(crate) fn bar_position(m: Option<&captare_core::Monitor>, r: Rect, (w, h): (f32, f32)) -> (f32, f32) {
    let k = m.map(|m| m.units_per_window_px()).unwrap_or(1.0) as f32;
    let (left, top, width, bottom) = (r.x as f32 / k, r.y as f32 / k, r.w as f32 / k, r.bottom() as f32 / k);
    (left + (width - w) / 2.0, if top > 60.0 { top - h - 12.0 } else { bottom + 12.0 })
}

/// The place of a `w`×`h` bar for a recording of region `r`, all in the bar's own units: just
/// above it, or below it, where `free` (the monitor without its taskbar) has room, and otherwise
/// at the top inside it. (`Bounds`, as the monitor's scale makes parts of units.)
fn bar_place(r: Bounds<gpui::Pixels>, free: Bounds<gpui::Pixels>, (w, h): (f32, f32)) -> (f32, f32) {
    let f = |p: gpui::Pixels| f32::from(p);
    let (top, bottom) = (f(free.top()) + 4.0, f(free.bottom()) - h - 4.0);
    let y = [f(r.top()) - h - 12.0, f(r.bottom()) + 12.0].into_iter().find(|y| (top..=bottom).contains(y)).unwrap_or(f(r.top()).max(f(free.top())) + 12.0);
    let left = f(free.left()) + 4.0;
    (f(r.center().x - px(w / 2.0)).clamp(left, (f(free.right()) - w - 4.0).max(left)), y.clamp(top, bottom.max(top)))
}

/// Where the bar goes when the video would show it (Linux, where it can't be left out).
#[derive(Debug, PartialEq, Eq)]
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) enum Spot {
    /// It is outside what is recorded.
    Keep,
    /// To this monitor, which isn't recorded.
    Move(usize),
    /// Nowhere: every monitor is recorded. The tray and the hotkey still stop it.
    Hide,
}

/// Where a bar at `bar` goes so it stays out of a video of `recorded` (all logical): a
/// monitor that isn't recorded, the primary one first.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn bar_spot(monitors: &[captare_core::Monitor], recorded: Rect, bar: Rect) -> Spot {
    if bar.intersect(&recorded).is_none() {
        return Spot::Keep;
    }
    let free = |m: &&captare_core::Monitor| m.logical.intersect(&recorded).is_none();
    match monitors.iter().filter(free).find(|m| m.primary).or_else(|| monitors.iter().find(free)) {
        Some(m) => Spot::Move(monitors.iter().position(|o| std::ptr::eq(o, m)).unwrap_or(0)),
        None => Spot::Hide,
    }
}

/// `recorded`: what the video shows (logical), when known. `hidden`: the bar is left out of the
/// video wherever it is.
#[allow(clippy::too_many_arguments)]
fn open_bar(origin: &Origin, recorded: Option<Rect>, hidden: bool, slot: Slot, max: u32, starts_at: Instant, workflow: Option<String>, cx: &mut App) -> Option<WindowHandle<Bar>> {
    open_bar_phase(origin, recorded, hidden, slot, max, starts_at, workflow, Phase::Countdown, cx)
}

const BAR_H: f32 = 42.0;

/// Fixed width for the recording bar in a given mode (matches `overlay/toolbar.rs` and
/// `overlay/view.rs`: `p(4)`, `gap(2)`, `32×32` buttons, `1×20 mx(3)` separators), sized to
/// the largest phase so clicking Record never resizes the bar.
fn bar_width(gif: bool, audio: bool, cam_blocked: bool) -> f32 {
    let mut w: f32 = 10.0 + 18.0; // padding(8) + border(2) + grip(16) + gap(2)
    // Reserve the widest status label across PreRecord/Countdown/Recording/Paused.
    let label_w = if gif { 116.0 } else { 88.0 };
    w += 10.0 + 4.0 + label_w + 4.0;
    w += 9.0; // sep
    if !audio {
        w += if cam_blocked { 32.0 } else { 46.0 } + 2.0; // cam
    }
    if !gif {
        w += 48.0 + 48.0; // sys + mic
    }
    if !audio {
        w += 34.0; // cursor
        if cfg!(windows) {
            w += 48.0; // highlighter
        }
        w += 54.0; // fps pill
    }
    w += 34.0; // settings
    w += 9.0; // sep
    // Reserve all 4 recording action buttons (Pause, Stop, Restart, Discard).
    w += 4.0 * 32.0 + 3.0 * 2.0;
    w.ceil()
}

#[allow(clippy::too_many_arguments)]
fn open_bar_phase(origin: &Origin, recorded: Option<Rect>, hidden: bool, slot: Slot, max: u32, starts_at: Instant, workflow: Option<String>, phase: Phase, cx: &mut App) -> Option<WindowHandle<Bar>> {
    let (region, gif, audio) = (origin.area.region, origin.gif, origin.target == Target::Audio);
    let w = bar_width(gif, audio, captare_capture::webcam::blocked());
    let h = BAR_H;
    // Place it at the top centre of the primary display, or just above the region (on
    // the region's monitor: layer surfaces are positioned relative to their output).
    let region_monitor = region.and_then(|r| crate::ui::window::known_layout()?.monitor_at(r.x + r.w / 2, r.y + r.h / 2).cloned());
    let disp = match &region_monitor {
        Some(m) => Some(crate::ui::window::monitor_area(m)),
        None => crate::ui::window::primary_area(cx),
    };
    #[allow(unused_mut)]
    let mut display_id = region_monitor.as_ref().and_then(|m| crate::ui::overlay::match_display(&cx.displays(), m));
    // The taskbar covers what is behind it, and so would the bar be.
    #[cfg(windows)]
    let free = {
        let of = |a: &captare_capture::WorkArea| region_monitor.as_ref().map_or(a.monitor.primary, |m| a.monitor.name == m.name);
        let f = |n: i32| px(n as f32);
        captare_capture::work_areas().iter().find(|a| of(a)).map(|a| Bounds::new(point(f(a.area.x), f(a.area.y)), size(f(a.area.w), f(a.area.h)))).or(disp)
    };
    #[cfg(not(windows))]
    let free = disp;
    // A region as high as the monitor has no room above or below it: the bar then sits inside
    // it, which is fine on Windows, where it is left out of the video.
    #[allow(unused_mut)]
    let (mut x, mut y) = match (region, free) {
        (Some(r), Some(free)) => {
            let r = match &region_monitor {
                Some(m) => crate::ui::window::window_area(m, r),
                None => Bounds::new(point(px(r.x as f32), px(r.y as f32)), size(px(r.w as f32), px(r.h as f32))),
            };
            bar_place(r, free, (w, h))
        }
        (Some(r), None) => bar_position(region_monitor.as_ref(), r, (w, h)),
        (None, Some(b)) => (f32::from(b.center().x) - w / 2.0, f32::from(b.origin.y) + 12.0),
        _ => (100.0, 12.0),
    };
    #[cfg(target_os = "linux")]
    let mut disp = disp;
    // Where the desktop can't leave the bar out of the video: put it on a monitor that isn't
    // recorded, or show none. (Window units are logical units on Linux.)
    #[cfg(target_os = "linux")]
    if !hidden && let (Some(area), Some(layout)) = (recorded, crate::ui::window::known_layout()) {
        let bar = Rect::new(x.floor() as i32, y.floor() as i32, w.ceil() as i32, h.ceil() as i32);
        match bar_spot(&layout.monitors, area, bar) {
            Spot::Keep => {}
            Spot::Move(i) => {
                let m = &layout.monitors[i];
                let b = crate::ui::window::monitor_area(m);
                log::info!("the recording bar goes to {}, which isn't recorded", m.name);
                (x, y) = (f32::from(b.center().x) - w / 2.0, f32::from(b.origin.y) + 12.0);
                disp = Some(b);
                display_id = crate::ui::overlay::match_display(&cx.displays(), m);
            }
            Spot::Hide => {
                log::info!("no recording bar: every screen is recorded and it would be in the video; the tray menu and the record hotkey stop the recording");
                return None;
            }
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = (recorded, hidden);
    // On Wayland compositors without layer-shell (GNOME) the bar is a plain undecorated
    // window placed by the compositor; on X11 an override-redirect popup at (x, y).
    #[allow(unused_mut)]
    let mut kind = WindowKind::PopUp;
    #[cfg(target_os = "linux")]
    if captare_capture::has_layer_shell() {
        use gpui::layer_shell::{Anchor, KeyboardInteractivity, Layer, LayerShellOptions};
        let ox = disp.map(|b| f32::from(b.origin.x)).unwrap_or(0.0);
        let oy = disp.map(|b| f32::from(b.origin.y)).unwrap_or(0.0);
        kind = WindowKind::LayerShell(LayerShellOptions {
            namespace: captare_capture::layer_namespace("captare-recording"),
            layer: Layer::Overlay,
            anchor: Anchor::TOP | Anchor::LEFT,
            exclusive_zone: None,
            exclusive_edge: None,
            margin: Some((px((y - oy).max(0.0)), px(0.0), px(0.0), px((x - ox).max(0.0)))),
            // Keys only once the bar is clicked (`BarKey`).
            keyboard_interactivity: KeyboardInteractivity::OnDemand,
        });
    }
    let opts = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(point(px(x), px(y)), size(px(w), px(h))))),
        titlebar: None,
        kind,
        focus: false,
        show: true,
        is_movable: true,
        is_resizable: false,
        is_minimizable: false,
        app_id: Some(format!("{}.Recording", captare_core::APP_ID)),
        display_id,
        window_decorations: Some(gpui::WindowDecorations::Client),
        // The bar is round: without this its corners are white.
        #[cfg(windows)]
        windows_window_background: gpui::WindowsWindowBackground::Transparent,
        #[cfg(target_os = "linux")]
        linux_window_background: gpui::LinuxWindowBackground::Transparent,
        ..Default::default()
    };
    match cx.open_window(opts, move |_, cx| {
        cx.new(|cx| {
            // Repaint four times a second for the timer and the countdown (no continuous
            // animation frames).
            cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(Duration::from_millis(250)).await;
                    if this.update(cx, |_, cx| cx.notify()).is_err() {
                        break;
                    }
                }
            })
            .detach();
            Bar { phase, workflow, starts_at, slot, gif, audio, ask: None, max, paused: false, elapsed: Duration::ZERO, can_pause: false, heard: None, shown: region, fps: None, last_w: w, born: Instant::now(), focus: cx.focus_handle() }
        })
    }) {
        Ok(h) => {
            // Keep the bar out of the video (full-screen and window recordings, or a
            // region it overlaps).
            #[cfg(windows)]
            if let Some(hwnd) = h.update(cx, |_, window, _| crate::ui::overlay::win32_handle(window)).ok().flatten() {
                cx.spawn(async move |_| captare_capture::frameless_window(hwnd)).detach();
                if !crate::debug_hooks::flash_visible_to_capture() {
                    captare_capture::exclude_from_capture(hwnd);
                }
            }
            Some(h)
        }
        Err(e) => {
            log::warn!("recording bar unavailable: {e:#}");
            None
        }
    }
}

/// Edge or interior drag mode for the interactive pre-recording frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PreEdge {
    Move,
    N,
    S,
    E,
    W,
    NW,
    NE,
    SW,
    SE,
}

#[derive(Clone, Copy, Debug)]
struct PreDrag {
    edge: PreEdge,
    start_cursor: (i32, i32),
    orig: Rect,
    /// Where the frame is by now.
    last: Rect,
}

/// Whether `r` covers a whole monitor.
#[cfg(any(windows, test))]
fn fills_a_monitor(r: Rect, mut monitors: impl Iterator<Item = Rect>) -> bool {
    monitors.any(|m| m.intersect(&r) == Some(m))
}

const PRE_HIT: f32 = 10.0;
const PRE_MIN: i32 = 32;

fn pre_edge_at(p: gpui::Point<gpui::Pixels>, s: gpui::Size<gpui::Pixels>) -> PreEdge {
    let (x, y, w, h) = (f32::from(p.x), f32::from(p.y), f32::from(s.width), f32::from(s.height));
    let left = x <= PRE_HIT;
    let right = x >= w - PRE_HIT;
    let top = y <= PRE_HIT;
    let bottom = y >= h - PRE_HIT;
    match (left, right, top, bottom) {
        (true, _, true, _) => PreEdge::NW,
        (_, true, true, _) => PreEdge::NE,
        (true, _, _, true) => PreEdge::SW,
        (_, true, _, true) => PreEdge::SE,
        (_, _, true, _) => PreEdge::N,
        (_, _, _, true) => PreEdge::S,
        (true, _, _, _) => PreEdge::W,
        (_, true, _, _) => PreEdge::E,
        _ => PreEdge::Move,
    }
}

fn apply_pre_drag(orig: Rect, edge: PreEdge, dx: i32, dy: i32) -> Rect {
    match edge {
        PreEdge::Move => Rect::new(orig.x + dx, orig.y + dy, orig.w, orig.h),
        _ => {
            let (mut l, mut t, mut r, mut b) = (orig.x, orig.y, orig.right(), orig.bottom());
            if matches!(edge, PreEdge::W | PreEdge::NW | PreEdge::SW) {
                l = (l + dx).min(r - PRE_MIN);
            }
            if matches!(edge, PreEdge::E | PreEdge::NE | PreEdge::SE) {
                r = (r + dx).max(l + PRE_MIN);
            }
            if matches!(edge, PreEdge::N | PreEdge::NW | PreEdge::NE) {
                t = (t + dy).min(b - PRE_MIN);
            }
            if matches!(edge, PreEdge::S | PreEdge::SW | PreEdge::SE) {
                b = (b + dy).max(t + PRE_MIN);
            }
            Rect::new(l, t, (r - l).max(PRE_MIN), (b - t).max(PRE_MIN))
        }
    }
}

fn pre_cursor(edge: PreEdge, dragging: bool) -> gpui::CursorStyle {
    match edge {
        PreEdge::N | PreEdge::S => gpui::CursorStyle::ResizeUpDown,
        PreEdge::E | PreEdge::W => gpui::CursorStyle::ResizeLeftRight,
        PreEdge::NW | PreEdge::SE => gpui::CursorStyle::ResizeUpLeftDownRight,
        PreEdge::NE | PreEdge::SW => gpui::CursorStyle::ResizeUpRightDownLeft,
        PreEdge::Move if dragging => gpui::CursorStyle::ClosedHand,
        PreEdge::Move => gpui::CursorStyle::OpenHand,
    }
}

/// The frame around what is recorded: exact capture marching-ants during pre-recording
/// (movable and resizable before recording starts on Windows), bolded marching-ants while
/// waiting/paused (amber) and recording (red).
#[cfg_attr(not(any(windows, target_os = "linux")), allow(dead_code))]
struct Border {
    waiting: bool,
    paused: bool,
    pre: bool,
    workflow: Option<String>,
    /// Shared editable region while `pre` is active on Windows.
    editable: Option<std::sync::Arc<std::sync::Mutex<Rect>>>,
    drag: Option<PreDrag>,
    hover_edge: PreEdge,
    born: Instant,
    /// The sides it has: left, top, right, bottom.
    sides: [bool; 4],
}

/// Width of the frame, drawn just outside the region (inside at the edge of the screen).
#[cfg_attr(not(any(windows, target_os = "linux")), allow(dead_code))]
const BORDER: f32 = 3.0;

#[cfg_attr(not(any(windows, target_os = "linux")), allow(dead_code))]
fn spawn_ants_timer(cx: &mut Context<Border>) {
    cx.spawn(async move |this, cx| {
        loop {
            cx.background_executor().timer(Duration::from_millis(50)).await;
            if this.update(cx, |_, cx| cx.notify()).is_err() {
                break;
            }
        }
    })
    .detach();
}

impl Render for Border {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = Theme::get(cx).clone();
        let cfg_accent = crate::theme::from_core(AppState::config(cx).region.border_color);
        let dotted = settings_for(self.workflow.as_deref(), cx).border_style == captare_core::config::RecordingBorderStyle::Dotted;
        let phase = self.born.elapsed().as_secs_f32() * 28.0;
        let (pre, waiting, paused, sides) = (self.pre, self.waiting, self.paused, self.sides);
        let interactive = pre && self.editable.is_some();
        let cursor = pre_cursor(self.drag.map_or(self.hover_edge, |d| d.edge), self.drag.is_some());
        let painted = gpui::canvas(
            |_, _, _| {},
            move |b, _, win, _| {
                // Keep a tiny non-zero alpha inside the pre-record box so Windows delivers
                // move/resize drags without hiding the live desktop underneath.
                if interactive {
                    win.paint_quad(crate::ui::widgets::fill(b, with_alpha(gpui::rgb(0x000000), 0.01)));
                }
                if pre {
                    // Exact same dotted marching-ants line as regular capture.
                    crate::ui::overlay::paint::paint_marching_ants(win, b.dilate(px(-1.0)), phase, cfg_accent);
                } else {
                    let c = if waiting || paused { t.warning } else { t.danger };
                    if dotted && sides == [true; 4] {
                        // Bolded version of the exact same marching-ants line.
                        crate::ui::overlay::paint::paint_marching_ants_styled(win, b, phase, c, c, BORDER);
                    } else {
                        let [l, top, r, bot] = sides.map(|on| px(if on { BORDER } else { 0.0 }));
                        let outline_rect = b;
                        if l > px(0.0) {
                            win.paint_quad(crate::ui::widgets::fill(Bounds::new(outline_rect.origin, size(l, outline_rect.size.height)), c));
                        }
                        if r > px(0.0) {
                            win.paint_quad(crate::ui::widgets::fill(Bounds::new(point(outline_rect.right() - r, outline_rect.top()), size(r, outline_rect.size.height)), c));
                        }
                        if top > px(0.0) {
                            win.paint_quad(crate::ui::widgets::fill(Bounds::new(outline_rect.origin, size(outline_rect.size.width, top)), c));
                        }
                        if bot > px(0.0) {
                            win.paint_quad(crate::ui::widgets::fill(Bounds::new(point(outline_rect.left(), outline_rect.bottom() - bot), size(outline_rect.size.width, bot)), c));
                        }
                    }
                }
            },
        )
        .size_full();
        let mut root = div().id("rec-border").size_full().child(painted);
        if interactive {
            let bounds_size = window.bounds().size;
            root = root
                .cursor(cursor)
                .on_mouse_down(
                    gpui::MouseButton::Left,
                    cx.listener(move |b, ev: &gpui::MouseDownEvent, window, cx| {
                        let Some(ed) = &b.editable else { return };
                        let edge = pre_edge_at(ev.position, window.bounds().size);
                        let start_cursor = captare_capture::cursor_logical().unwrap_or((f32::from(window.bounds().origin.x + ev.position.x).round() as i32, f32::from(window.bounds().origin.y + ev.position.y).round() as i32));
                        let orig = *ed.lock().unwrap_or_else(|e| e.into_inner());
                        b.drag = Some(PreDrag { edge, start_cursor, orig, last: orig });
                        b.hover_edge = edge;
                        cx.notify();
                    }),
                )
                .on_mouse_move(cx.listener(move |b, ev: &gpui::MouseMoveEvent, window, cx| {
                    if let Some(drag) = b.drag {
                        if ev.pressed_button != Some(gpui::MouseButton::Left) {
                            b.drag = None;
                            cx.notify();
                            return;
                        }
                        let cur = captare_capture::cursor_logical().unwrap_or((f32::from(window.bounds().origin.x + ev.position.x).round() as i32, f32::from(window.bounds().origin.y + ev.position.y).round() as i32));
                        let next = apply_pre_drag(drag.orig, drag.edge, cur.0 - drag.start_cursor.0, cur.1 - drag.start_cursor.1);
                        if next == drag.last {
                            return;
                        }
                        b.drag = Some(PreDrag { last: next, ..drag });
                        if let Some(ed) = &b.editable {
                            *ed.lock().unwrap_or_else(|e| e.into_inner()) = next;
                        }
                        // (Outside the window update: the call moves the window, whose messages
                        // gpui handles at once.)
                        #[cfg(windows)]
                        if let Some(hwnd) = crate::ui::overlay::win32_handle(window) {
                            cx.spawn(async move |_, _| captare_capture::set_frame_rect(hwnd, next, BORDER)).detach();
                        }
                        cx.notify();
                    } else {
                        let edge = pre_edge_at(ev.position, bounds_size);
                        if edge != b.hover_edge {
                            b.hover_edge = edge;
                            cx.notify();
                        }
                    }
                }))
                .on_mouse_up(gpui::MouseButton::Left, cx.listener(|b, _: &gpui::MouseUpEvent, _, cx| {
                    b.drag = None;
                    cx.notify();
                }))
                .on_mouse_up_out(gpui::MouseButton::Left, cx.listener(|b, _: &gpui::MouseUpEvent, _, cx| {
                    b.drag = None;
                    cx.notify();
                }));
        }
        root
    }
}

/// The frame around the region, or with none one on every monitor (the whole screen is
/// recorded). A `window` has none: it can move.
///
/// Linux: only the recorded monitors have one, and where the desktop can't leave it out of the
/// video (`hidden` is false) only what is outside the recorded area is drawn.
#[cfg(target_os = "linux")]
fn open_borders(region: Option<Rect>, recorded: Option<Rect>, window: bool, hidden: bool, workflow: Option<&str>, cx: &mut App) -> Vec<WindowHandle<Border>> {
    open_borders_phase(region, recorded, window, hidden, false, None, Vec::new(), workflow, cx)
}

#[cfg(target_os = "linux")]
#[allow(clippy::too_many_arguments)]
fn open_borders_phase(region: Option<Rect>, recorded: Option<Rect>, window: bool, hidden: bool, pre: bool, _editable: Option<std::sync::Arc<std::sync::Mutex<Rect>>>, _above: Vec<gpui::AnyWindowHandle>, workflow: Option<&str>, cx: &mut App) -> Vec<WindowHandle<Border>> {
    // Only these surfaces let the mouse through to the programs under them.
    if window || !captare_capture::has_layer_shell() {
        return Vec::new();
    }
    let (Some(area), Some(layout)) = (region.or(recorded), crate::ui::window::known_layout()) else { return Vec::new() };
    let opened: Vec<_> = layout
        .monitors
        .iter()
        .filter_map(|m| {
            let (part, sides) = outline(area, m.logical, hidden)?;
            open_border(part, sides, pre, workflow, m, cx)
        })
        .collect();
    log::debug!("recording outline on {} screen(s)", opened.len());
    opened
}

/// The part of the frame around `area` on a monitor, and which of its sides (left, top, right,
/// bottom) are there. Outside `area`, a pixel away from it: with a fractional scale the video's
/// edge lies within a pixel. Along an edge of the monitor with no room outside, the side goes
/// inside, which only a frame that is left out of the video (`hidden`) can do.
#[cfg(any(target_os = "linux", test))]
fn outline(area: Rect, monitor: Rect, hidden: bool) -> Option<(Rect, [bool; 4])> {
    area.intersect(&monitor)?;
    let width = BORDER as i32;
    let room = width + 1;
    let part = Rect::new(area.x - room, area.y - room, area.w + 2 * room, area.h + 2 * room).intersect(&monitor)?;
    // `gap`: from the monitor's edge to the area's, negative when the area goes on past it.
    let side = |gap: i32| gap >= width || (hidden && gap >= 0);
    let sides = [side(area.x - monitor.x), side(area.y - monitor.y), side(monitor.right() - area.right()), side(monitor.bottom() - area.bottom())];
    sides.contains(&true).then_some((part, sides))
}

#[cfg(target_os = "linux")]
fn open_border(r: Rect, sides: [bool; 4], pre: bool, workflow: Option<&str>, m: &captare_core::Monitor, cx: &mut App) -> Option<WindowHandle<Border>> {
    use gpui::layer_shell::{Anchor, KeyboardInteractivity, Layer, LayerShellOptions};
    let f = |n: i32| px(n as f32);
    let opts = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(crate::ui::window::window_area(m, r))),
        titlebar: None,
        focus: false,
        show: true,
        kind: WindowKind::LayerShell(LayerShellOptions {
            namespace: captare_capture::layer_namespace("captare-outline"),
            layer: Layer::Overlay,
            anchor: Anchor::TOP | Anchor::LEFT,
            // -1: measured from the monitor's edge, not from a panel's.
            exclusive_zone: Some(px(-1.0)),
            exclusive_edge: None,
            margin: Some((f(r.y - m.logical.y), px(0.0), px(0.0), f(r.x - m.logical.x))),
            keyboard_interactivity: KeyboardInteractivity::None,
        }),
        is_movable: false,
        is_resizable: false,
        is_minimizable: false,
        app_id: Some(captare_core::APP_ID.to_string()),
        display_id: crate::ui::overlay::match_display(&cx.displays(), m),
        linux_window_background: gpui::LinuxWindowBackground::Transparent,
        window_decorations: Some(gpui::WindowDecorations::Client),
        ..Default::default()
    };
    let wf = workflow.map(str::to_string);
    match cx.open_window(opts, move |_, cx| {
        cx.new(|cx| {
            spawn_ants_timer(cx);
            Border { waiting: true, paused: false, pre, workflow: wf, editable: None, drag: None, hover_edge: PreEdge::Move, born: Instant::now(), sides }
        })
    }) {
        Ok(h) => {
            // The mouse goes through to the programs under it.
            let _ = h.update(cx, |_, window, _| window.set_input_region(Some(&[])));
            Some(h)
        }
        Err(e) => {
            log::debug!("no recording outline on {}: {e:#}", m.name);
            None
        }
    }
}

#[cfg(not(target_os = "linux"))]
fn open_borders(region: Option<Rect>, recorded: Option<Rect>, window: bool, hidden: bool, workflow: Option<&str>, cx: &mut App) -> Vec<WindowHandle<Border>> {
    open_borders_phase(region, recorded, window, hidden, false, None, Vec::new(), workflow, cx)
}

/// `above`: windows that stay in front of the frame, the last one foremost.
#[cfg(not(target_os = "linux"))]
#[allow(clippy::too_many_arguments)]
fn open_borders_phase(region: Option<Rect>, _recorded: Option<Rect>, window: bool, _hidden: bool, pre: bool, editable: Option<std::sync::Arc<std::sync::Mutex<Rect>>>, above: Vec<gpui::AnyWindowHandle>, workflow: Option<&str>, cx: &mut App) -> Vec<WindowHandle<Border>> {
    let areas = match region {
        Some(r) => vec![r],
        None if window => Vec::new(),
        None => crate::ui::window::known_layout().map(|l| l.monitors.iter().map(|m| m.logical).collect()).unwrap_or_default(),
    };
    let interactive = pre && region.is_some();
    areas.into_iter().filter_map(|r| open_border(r, pre, workflow, if interactive { editable.clone() } else { None }, &above, cx)).collect()
}

/// Not on macOS, where the windows could not be made click-through and kept out of the
/// recording.
#[cfg(not(target_os = "linux"))]
fn open_border(r: Rect, pre: bool, workflow: Option<&str>, editable: Option<std::sync::Arc<std::sync::Mutex<Rect>>>, above: &[gpui::AnyWindowHandle], cx: &mut App) -> Option<WindowHandle<Border>> {
    #[cfg(windows)]
    {
        // Around a whole monitor it lets the mouse through: it would take every click there.
        let editable = editable.filter(|_| !fills_a_monitor(r, crate::ui::window::known_layout().iter().flat_map(|l| l.monitors.iter().map(|m| m.logical))));
        let b = BORDER;
        // Opened on its monitor, so it has that monitor's scaling from the start.
        let monitor = crate::ui::window::known_layout().and_then(|l| l.monitor_at(r.x + r.w / 2, r.y + r.h / 2).cloned());
        let bounds = match &monitor {
            Some(m) => crate::ui::window::window_area(m, r),
            None => Bounds::new(point(px(r.x as f32), px(r.y as f32)), size(px(r.w as f32), px(r.h as f32))),
        }
        .dilate(px(b));
        // (Not on the next monitor, not even until `passive_frame` has placed it.)
        let bounds = match &monitor {
            Some(m) if m.logical.intersect(&r) == Some(r) => bounds.intersect(&crate::ui::window::monitor_area(m)),
            _ => bounds,
        };
        let display_id = monitor.as_ref().and_then(|m| crate::ui::overlay::match_display(&cx.displays(), m));
        let opts = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: None,
            focus: false,
            show: true,
            kind: WindowKind::PopUp,
            is_movable: false,
            is_resizable: false,
            is_minimizable: false,
            app_id: Some(captare_core::APP_ID.to_string()),
            display_id,
            windows_window_background: gpui::WindowsWindowBackground::Transparent,
            window_decorations: Some(gpui::WindowDecorations::Client),
            ..Default::default()
        };
        let is_editable = editable.is_some();
        let wf = workflow.map(str::to_string);
        match cx.open_window(opts, move |_, cx| {
            cx.new(|cx| {
                spawn_ants_timer(cx);
                Border { waiting: true, paused: false, pre, workflow: wf, editable, drag: None, hover_edge: PreEdge::Move, born: Instant::now(), sides: [true; 4] }
            })
        }) {
            Ok(h) => {
                let above: Vec<isize> = above.iter().filter_map(|h| h.update(cx, |_, window, _| crate::ui::overlay::win32_handle(window)).ok().flatten()).collect();
                if let Some(hwnd) = h.update(cx, |_, window, _| crate::ui::overlay::win32_handle(window)).ok().flatten() {
                    cx.spawn(async move |_| {
                        captare_capture::passive_frame(hwnd, r, BORDER);
                        for w in above {
                            captare_capture::set_topmost(w, true);
                        }
                        if is_editable {
                            captare_capture::set_frame_interactive(hwnd, true);
                        }
                    })
                    .detach();
                }
                Some(h)
            }
            Err(e) => {
                log::debug!("no recording border: {e:#}");
                None
            }
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (r, pre, workflow, editable, above, cx);
        None
    }
}

/// Which dropdown menu is open from the pre-recording toolbar.
#[derive(Clone, Copy, PartialEq, Eq)]
enum OptionKind {
    Webcam,
    Speaker,
    Microphone,
    Highlighter,
}

struct OpenOption(Option<WindowHandle<OptionMenu>>);
impl Global for OpenOption {}

fn close_option_menu(cx: &mut App) {
    if let Some(h) = cx.try_global::<OpenOption>().and_then(|o| o.0) {
        cx.set_global(OpenOption(None));
        let _ = h.update(cx, |_, w, _| w.remove_window());
    }
}

enum DevicesState {
    Loading,
    Ready(Vec<(String, String)>),
    Failed(String),
}

struct OptionMenu {
    kind: OptionKind,
    workflow: Option<String>,
    region: Option<Rect>,
    devices: DevicesState,
    opened: Instant,
    last_hover: Option<Instant>,
    was_active: bool,
    focus: gpui::FocusHandle,
}

fn open_option_menu(kind: OptionKind, (x, y): (i32, i32), workflow: Option<String>, region: Option<Rect>, cx: &mut App) {
    let was_same = cx.try_global::<OpenOption>().and_then(|o| o.0).and_then(|h| h.read_with(cx, |m, _| m.kind).ok()) == Some(kind);
    close_option_menu(cx);
    if was_same {
        return;
    }
    let width = 264.0;
    let est_h: f32 = match kind {
        OptionKind::Webcam => 320.0,
        OptionKind::Speaker | OptionKind::Microphone => 260.0,
        OptionKind::Highlighter => 160.0,
    };
    let displays = cx.displays();
    let (fx, fy) = (x as f32, y as f32);
    let display = displays
        .iter()
        .find(|d| {
            let b = d.bounds();
            let (l, t) = (f32::from(b.origin.x), f32::from(b.origin.y));
            fx >= l && fy >= t && fx < l + f32::from(b.size.width) && fy < t + f32::from(b.size.height)
        })
        .cloned();
    let (dl, dt, dr, db) = display
        .as_ref()
        .map(|d| {
            let b = d.bounds();
            let (l, t) = (f32::from(b.origin.x), f32::from(b.origin.y));
            (l, t, l + f32::from(b.size.width), t + f32::from(b.size.height))
        })
        .unwrap_or((0.0, 0.0, 1920.0, 1080.0));
    let left = if fx + width > dr { fx - width } else { fx }.clamp(dl, (dr - width).max(dl));
    let h = est_h.min((db - dt - 16.0).max(160.0));
    let top = if fy + h > db { fy - h } else { fy }.clamp(dt, (db - h).max(dt));
    let opts = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(point(px(left), px(top)), size(px(width), px(h))))),
        titlebar: None,
        kind: WindowKind::PopUp,
        is_resizable: false,
        is_minimizable: false,
        is_movable: false,
        focus: true,
        show: true,
        display_id: display.map(|d| d.id()),
        app_id: Some(format!("{}.RecordOptions", captare_core::APP_ID)),
        ..Default::default()
    };
    let res = cx.open_window(opts, move |window, cx| {
        cx.new(|cx| {
            let focus = cx.focus_handle();
            focus.focus(window, cx);
            let devices = if kind == OptionKind::Highlighter {
                DevicesState::Ready(Vec::new())
            } else if kind == OptionKind::Webcam && captare_capture::webcam::blocked() {
                DevicesState::Failed(tr("Webcam is blocked in Settings").into())
            } else {
                cx.spawn(async move |this, cx| {
                    let loaded = cx
                        .background_spawn(async move {
                            match kind {
                                OptionKind::Webcam => captare_capture::webcam::list().map(|v| v.into_iter().map(|c| (c.id, c.name)).collect::<Vec<_>>()),
                                OptionKind::Speaker => record::sound_devices().map(|v| v.into_iter().filter(|d| d.source == SoundSource::System).map(|d| (d.id, d.name)).collect()),
                                OptionKind::Microphone => record::sound_devices().map(|v| v.into_iter().filter(|d| d.source == SoundSource::Microphone).map(|d| (d.id, d.name)).collect()),
                                OptionKind::Highlighter => Ok(Vec::new()),
                            }
                        })
                        .await;
                    let _ = this.update(cx, |m: &mut OptionMenu, cx| {
                        m.devices = match loaded {
                            Ok(v) => DevicesState::Ready(v),
                            Err(e) => DevicesState::Failed(format!("{e:#}")),
                        };
                        cx.notify();
                    });
                })
                .detach();
                DevicesState::Loading
            };
            OptionMenu { kind, workflow, region, devices, opened: Instant::now(), last_hover: None, was_active: false, focus }
        })
    });
    if let Ok(handle) = res {
        #[cfg(windows)]
        if !crate::debug_hooks::flash_visible_to_capture()
            && let Some(hwnd) = handle.update(cx, |_, w, _| crate::ui::overlay::win32_handle(w)).ok().flatten()
        {
            captare_capture::exclude_from_capture(hwnd);
        }
        cx.set_global(OpenOption(Some(handle)));
        cx.spawn(async move |cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(200)).await;
                let keep = handle.update(cx, |m, w, _| {
                    if w.is_window_hovered() {
                        m.last_hover = Some(Instant::now());
                    }
                    if w.is_window_active() {
                        m.was_active = true;
                        return true;
                    } else if m.was_active {
                        return false;
                    }
                    match m.last_hover {
                        Some(t) => t.elapsed() < Duration::from_millis(1200),
                        None => m.opened.elapsed() < Duration::from_secs(6),
                    }
                });
                match keep {
                    Ok(true) => {}
                    _ => {
                        let _ = handle.update(cx, |_, w, _| w.remove_window());
                        break;
                    }
                }
            }
        })
        .detach();
    }
}

impl Render for OptionMenu {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        use captare_core::config::{Corner, Device};
        let t = Theme::get(cx).clone();
        let hover = t.surface_hover;
        let row = |id: String, label: String, checked: bool| {
            div()
                .id(gpui::ElementId::Name(id.into()))
                .h(px(28.0))
                .flex_none()
                .flex()
                .items_center()
                .gap_2()
                .px_2p5()
                .rounded(px(t.radius))
                .cursor_pointer()
                .hover(move |s| s.bg(hover))
                .child(div().w(px(16.0)).flex_none().flex().items_center().justify_center().when(checked, |d| d.child(crate::ui::widgets::icon("check", t.accent, 14.0))))
                .child(div().flex_1().min_w_0().truncate().text_sm().child(label))
        };
        let header = |label: &'static str| div().flex_none().px_2p5().pt_2().pb_1().text_xs().font_weight(gpui::FontWeight::SEMIBOLD).text_color(t.text_muted).child(label.to_uppercase());
        let sep = || div().flex_none().my_1().mx_2().h(px(1.0)).bg(t.border);
        let mut list = div().id("rec-opt-list").flex().flex_col().p_1p5().gap_0p5();
        let r = settings_for(self.workflow.as_deref(), cx);
        let wf = self.workflow.clone();
        let region = self.region;
        match self.kind {
            OptionKind::Webcam => {
                list = list.child(header(tr("Webcam")));
                match &self.devices {
                    DevicesState::Loading => list = list.child(div().px_2p5().py_1().text_xs().text_color(t.text_muted).child(tr("Loading…"))),
                    DevicesState::Failed(e) => list = list.child(div().px_2p5().py_1().text_xs().text_color(t.danger).child(e.clone())),
                    DevicesState::Ready(devs) => {
                        let wf0 = wf.clone();
                        list = list.child(row("opt-cam-default".into(), tr("Default Camera").into(), r.webcam.device.id.is_empty()).on_click(move |_, _, cx| {
                            let wf = wf0.clone();
                            AppState::update_config(cx, move |c| save_rec(c, wf.as_deref(), |r| r.webcam.device = Device::default()));
                            refresh_preview_cam(wf0.as_deref(), region, cx);
                            cx.refresh_windows();
                        }));
                        for (i, (id, name)) in devs.iter().enumerate() {
                            let (id_c, name_c, wf_c) = (id.clone(), name.clone(), wf.clone());
                            list = list.child(row(format!("opt-cam-{i}"), name.clone(), r.webcam.device.id == *id).on_click(move |_, _, cx| {
                                let (wf, id, name) = (wf_c.clone(), id_c.clone(), name_c.clone());
                                AppState::update_config(cx, move |c| save_rec(c, wf.as_deref(), |r| r.webcam.device = Device { id, name }));
                                refresh_preview_cam(wf_c.as_deref(), region, cx);
                                cx.refresh_windows();
                            }));
                        }
                    }
                }
                list = list.child(sep()).child(header(tr("Corner")));
                for (corner, label) in [(Corner::TopLeft, tr("Top Left")), (Corner::TopRight, tr("Top Right")), (Corner::BottomLeft, tr("Bottom Left")), (Corner::BottomRight, tr("Bottom Right"))] {
                    let wf_c = wf.clone();
                    list = list.child(row(format!("opt-corner-{corner:?}"), label.into(), r.webcam.corner == corner).on_click(move |_, _, cx| {
                        let wf = wf_c.clone();
                        AppState::update_config(cx, move |c| save_rec(c, wf.as_deref(), |r| r.webcam.corner = corner));
                        refresh_preview_cam(wf_c.as_deref(), region, cx);
                        cx.refresh_windows();
                    }));
                }
                list = list.child(sep()).child(header(tr("Shape")));
                for (round, label) in [(true, tr("Round")), (false, tr("Rectangle"))] {
                    let wf_c = wf.clone();
                    list = list.child(row(format!("opt-shape-{round}"), label.into(), r.webcam.round == round).on_click(move |_, _, cx| {
                        let wf = wf_c.clone();
                        AppState::update_config(cx, move |c| save_rec(c, wf.as_deref(), |r| r.webcam.round = round));
                        refresh_preview_cam(wf_c.as_deref(), region, cx);
                        cx.refresh_windows();
                    }));
                }
            }
            OptionKind::Speaker | OptionKind::Microphone => {
                let is_mic = self.kind == OptionKind::Microphone;
                let (title, def_label, cur_id, cur_vol) = if is_mic {
                    (tr("Microphone"), tr("Default Microphone"), r.microphone_device.id.clone(), r.microphone_volume)
                } else {
                    (tr("System Audio"), tr("Default Output"), r.speaker_device.id.clone(), r.system_volume)
                };
                list = list.child(header(title));
                match &self.devices {
                    DevicesState::Loading => list = list.child(div().px_2p5().py_1().text_xs().text_color(t.text_muted).child(tr("Loading…"))),
                    DevicesState::Failed(e) => list = list.child(div().px_2p5().py_1().text_xs().text_color(t.danger).child(e.clone())),
                    DevicesState::Ready(devs) => {
                        let wf0 = wf.clone();
                        list = list.child(row("opt-dev-default".into(), def_label.into(), cur_id.is_empty()).on_click(move |_, _, cx| {
                            let wf = wf0.clone();
                            AppState::update_config(cx, move |c| save_rec(c, wf.as_deref(), |r| {
                                if is_mic { r.microphone_device = Device::default(); } else { r.speaker_device = Device::default(); }
                            }));
                            cx.refresh_windows();
                        }));
                        for (i, (id, name)) in devs.iter().enumerate() {
                            let (id_c, name_c, wf_c) = (id.clone(), name.clone(), wf.clone());
                            list = list.child(row(format!("opt-dev-{i}"), name.clone(), cur_id == *id).on_click(move |_, _, cx| {
                                let (wf, id, name) = (wf_c.clone(), id_c.clone(), name_c.clone());
                                AppState::update_config(cx, move |c| save_rec(c, wf.as_deref(), |r| {
                                    let d = Device { id, name };
                                    if is_mic { r.microphone_device = d; } else { r.speaker_device = d; }
                                }));
                                cx.refresh_windows();
                            }));
                        }
                    }
                }
                list = list.child(sep()).child(header(tr("Volume")));
                for vol in [50u32, 100, 150, 200, 300, 400] {
                    let wf_c = wf.clone();
                    list = list.child(row(format!("opt-vol-{vol}"), format!("{vol}%"), cur_vol == vol).on_click(move |_, _, cx| {
                        let wf = wf_c.clone();
                        AppState::update_config(cx, move |c| save_rec(c, wf.as_deref(), |r| {
                            if is_mic { r.microphone_volume = vol; } else { r.system_volume = vol; }
                        }));
                        cx.refresh_windows();
                    }));
                }
            }
            OptionKind::Highlighter => {
                let m = AppState::config(cx).mouse_highlighter.clone();
                list = list.child(header(tr("Mouse Highlighter")));
                for (i, label) in [(0, tr("Left Click")), (1, tr("Right Click")), (2, tr("Middle Click"))] {
                    list = list.child(row(format!("opt-mark-{i}"), label.into(), m.buttons[i]).on_click(move |_, _, cx| {
                        AppState::update_config(cx, |c| c.mouse_highlighter.buttons[i] = !c.mouse_highlighter.buttons[i]);
                        cx.refresh_windows();
                    }));
                }
                list = list.child(row("opt-mark-spot".into(), tr("Cursor Spotlight").into(), m.spot).on_click(|_, _, cx| {
                    AppState::update_config(cx, |c| c.mouse_highlighter.spot = !c.mouse_highlighter.spot);
                    cx.refresh_windows();
                }));
            }
        }
        crate::ui::widgets::window_root(&t)
            .track_focus(&self.focus)
            .on_key_down(|ev: &gpui::KeyDownEvent, w, _| {
                if !ev.is_held && ev.keystroke.key == "escape" {
                    w.remove_window();
                }
            })
            .border_1()
            .border_color(t.border)
            .child(crate::ui::scroll::scrolls("rec-opt-scroll", list))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_source_button_switches_its_own_source_only() {
        use captare_core::config::RecordingSettings;
        let mut r = RecordingSettings::default();
        r.set_sources(true, true);
        choose_source(&mut r, false, SoundSource::Microphone, false, false);
        assert_eq!(sources_of(&r, false), [true, false]);
        // With all sound muted, switching one source on leaves the other off.
        for (on, expected) in [(SoundSource::System, [true, false]), (SoundSource::Microphone, [false, true])] {
            r.set_sources(true, true);
            r.set_sound(false);
            choose_source(&mut r, false, on, true, false);
            assert_eq!(sources_of(&r, false), expected);
        }
        // With the default settings, the microphone button gives the microphone alone.
        let mut r = RecordingSettings::default();
        choose_source(&mut r, false, SoundSource::Microphone, true, false);
        assert_eq!(sources_of(&r, false), [false, true]);
    }

    #[test]
    fn a_sound_recording_changes_only_the_source_pressed() {
        use captare_core::config::RecordingSettings;
        // With nothing chosen it takes the system's sound; choosing the microphone takes that.
        let mut r = RecordingSettings::default();
        assert_eq!(sources_of(&r, true), [true, false]);
        choose_source(&mut r, true, SoundSource::Microphone, true, false);
        assert!(!r.record_system_audio && sources_of(&r, true) == [false, true]);
        // Before it runs, the only source stays.
        choose_source(&mut r, true, SoundSource::Microphone, false, false);
        assert_eq!(sources_of(&r, true), [false, true]);
        r.set_sources(true, true);
        choose_source(&mut r, true, SoundSource::System, false, false);
        choose_source(&mut r, true, SoundSource::Microphone, false, false);
        assert_eq!(sources_of(&r, true), [false, true]);
        // While it runs, it can be muted too.
        choose_source(&mut r, true, SoundSource::Microphone, false, true);
        assert!(!r.record_system_audio && !r.record_microphone);
        // Videos stay muted.
        r.set_sources(true, true);
        r.set_sound(false);
        choose_source(&mut r, true, SoundSource::Microphone, false, true);
        choose_source(&mut r, true, SoundSource::Microphone, true, true);
        assert!(r.sound_off);
    }

    #[test]
    fn the_bar_keys() {
        assert_eq!(bar_key("p"), Some(BarKey::Pause));
        assert_eq!(bar_key("space"), Some(BarKey::Pause));
        assert_eq!(bar_key("s"), Some(BarKey::Stop));
        assert_eq!(bar_key("enter"), Some(BarKey::Stop));
        assert_eq!(bar_key("escape"), Some(BarKey::Discard));
        assert_eq!(bar_key("m"), Some(BarKey::Sound));
        assert_eq!(bar_key("f"), Some(BarKey::FrameRate));
        assert_eq!(bar_key("x"), None);
        let tip: &'static str = "Pause";
        let a = crate::ui::widgets::with_key(tip, "P");
        assert_eq!(a, "Pause (P)");
        assert!(std::ptr::eq(a, crate::ui::widgets::with_key(tip, "P")), "made once");
    }

    #[test]
    fn a_recording_still_being_stopped_never_gets_the_next_ones_recorder() {
        let start = |name: &'static str| Slot::<&str>::new(Mutex::new(Some(name)));
        let first = start("first");
        let mut current = Current(Some(first.clone()));
        // A pause holds the first one's recorder while it is stopped...
        let pause = first.lock().unwrap();
        let stopped = current.0.take().unwrap();
        let stopping = std::thread::spawn(move || stopped.lock().unwrap().take());
        // ...and another recording starts before the pause has ended.
        let second = start("second");
        current = Current(Some(second.clone()));
        drop(pause);
        assert_eq!(stopping.join().unwrap(), Some("first"));
        assert_eq!(*second.lock().unwrap(), Some("second"), "goes on");
        // What still watches the first one doesn't take the second for it.
        assert!(!current.is(&first) && current.is(&second));
        assert!(!Current(None).is(&first));
    }

    #[test]
    fn a_cancel_while_the_recorder_is_put_in_place_still_counts() {
        let slot = Slot::<&str>::new(Mutex::new(Some("recorder")));
        assert_eq!(cancelled_start(&slot, &AtomicBool::new(false)), None);
        assert!(slot.lock().unwrap().is_some(), "it runs");
        assert_eq!(cancelled_start(&slot, &AtomicBool::new(true)), Some("recorder"), "to be discarded");
        assert!(slot.lock().unwrap().is_none());
    }

    #[test]
    fn recordings_never_share_a_file() {
        let dir = std::env::temp_dir().join(format!("captare-reserve-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let first = Reserved::new(&dir.join("clip.gif")).unwrap();
        // The first one's file isn't written yet.
        assert!(!first.0.exists());
        let second = Reserved::new(&dir.join("Clip.gif")).unwrap();
        assert_eq!((first.0.clone(), second.0.clone()), (dir.join("clip.gif"), dir.join("Clip (1).gif")));
        drop(first);
        // Given up: the name is free again. Written: it isn't.
        assert_eq!(Reserved::new(&dir.join("clip.gif")).unwrap().0, dir.join("clip.gif"));
        std::fs::write(dir.join("clip.gif"), b"x").unwrap();
        assert_eq!(Reserved::new(&dir.join("clip.gif")).unwrap().0, dir.join("clip (2).gif"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_hotkey_again_only_cancels_once_the_region_is_chosen() {
        assert_eq!(hotkey_again(true), Again::Ignore);
        assert_eq!(hotkey_again(false), Again::Cancel);
    }

    fn monitor(name: &str, logical: Rect, primary: bool) -> captare_core::Monitor {
        captare_core::Monitor {
            name: name.into(),
            description: String::new(),
            logical,
            physical_width: logical.w as u32,
            physical_height: logical.h as u32,
            scale: 1.0,
            refresh_mhz: 60_000,
            primary,
        }
    }

    #[test]
    fn the_bar_is_always_in_sight() {
        let area = |x: f32, y: f32, w: f32, h: f32| Bounds::new(point(px(x), px(y)), size(px(w), px(h)));
        let place = |r, free| bar_place(r, free, (300.0, 44.0));
        // A second monitor with a taskbar at its bottom.
        let free = area(1920.0, 0.0, 1920.0, 1032.0);
        // The whole monitor: at the top, not behind the taskbar.
        assert_eq!(place(area(1920.0, 0.0, 1920.0, 1080.0), free), (2730.0, 12.0));
        // Room above, only below, and only behind the taskbar.
        assert_eq!(place(area(2000.0, 200.0, 800.0, 600.0), free), (2250.0, 144.0));
        assert_eq!(place(area(2000.0, 20.0, 800.0, 600.0), free), (2250.0, 632.0));
        assert_eq!(place(area(2000.0, 20.0, 800.0, 980.0), free), (2250.0, 32.0));
        // At the edge of the monitor: not on the one beside it.
        assert_eq!(place(area(1920.0, 200.0, 100.0, 100.0), free), (1924.0, 144.0));
        // A taskbar at the top, and a monitor below another one.
        assert_eq!(place(area(0.0, 0.0, 1920.0, 1080.0), area(0.0, 48.0, 1920.0, 1032.0)), (810.0, 60.0));
        assert_eq!(place(area(0.0, 1080.0, 1920.0, 1080.0), area(0.0, 1080.0, 1920.0, 1032.0)), (810.0, 1092.0));
    }

    #[test]
    fn the_bar_stays_out_of_the_video() {
        let left = monitor("DP-1", Rect::new(0, 0, 1920, 1080), false);
        let right = monitor("DP-2", Rect::new(1920, 0, 1920, 1080), true);
        let both = [left.clone(), right.clone()];
        let bar = Rect::new(830, 12, 260, 44);
        // A region below the bar: it stays.
        assert_eq!(bar_spot(&both, Rect::new(100, 200, 800, 600), bar), Spot::Keep);
        // The left screen whole: to the right one.
        assert_eq!(bar_spot(&both, left.logical, bar), Spot::Move(1));
        // The right one whole: to the left one.
        assert_eq!(bar_spot(&both, right.logical, Rect::new(2750, 12, 260, 44)), Spot::Move(0));
        // Every screen (X11 full screen), or the only one: none.
        assert_eq!(bar_spot(&both, Rect::new(0, 0, 3840, 1080), bar), Spot::Hide);
        assert_eq!(bar_spot(std::slice::from_ref(&left), left.logical, bar), Spot::Hide);
        // A free primary screen comes first.
        let third = monitor("HDMI-1", Rect::new(-1920, 0, 1920, 1080), false);
        assert_eq!(bar_spot(&[third, left.clone(), right], left.logical, bar), Spot::Move(2));
    }

    #[test]
    fn the_outline_stays_out_of_the_video() {
        let (left, right) = (Rect::new(0, 0, 1536, 864), Rect::new(1536, 0, 1536, 864));
        let all = [true; 4];
        // A region in the middle: around it, on its monitor only.
        let r = Rect::new(100, 200, 800, 600);
        for hidden in [false, true] {
            assert_eq!(outline(r, left, hidden), Some((Rect::new(96, 196, 808, 608), all)));
            assert_eq!(outline(r, right, hidden), None);
        }
        // Against the left and top edges: those sides only where the video doesn't show them,
        // and never on the monitor beside it.
        let r = Rect::new(1536, 0, 400, 300);
        assert_eq!(outline(r, right, true), Some((Rect::new(1536, 0, 404, 304), all)));
        assert_eq!(outline(r, right, false), Some((Rect::new(1536, 0, 404, 304), [false, false, true, true])));
        assert_eq!(outline(r, left, true), None);
        // Just enough room for a side.
        assert_eq!(outline(Rect::new(3, 2, 400, 300), left, false).map(|o| o.1), Some([true, false, true, true]));
        // Over both monitors: no line where they meet.
        let r = Rect::new(1400, 100, 400, 300);
        assert_eq!(outline(r, left, true), Some((Rect::new(1396, 96, 140, 308), [true, true, false, true])));
        assert_eq!(outline(r, right, true), Some((Rect::new(1536, 96, 268, 308), [false, true, true, true])));
        // A whole screen: along its edges, or not at all.
        assert_eq!(outline(left, left, true), Some((left, all)));
        assert_eq!(outline(left, left, false), None);
        assert_eq!(outline(left, right, true), None);
    }

    #[test]
    fn a_frame_around_a_whole_monitor_leaves_the_mouse_alone() {
        let monitors = [Rect::new(0, 0, 1536, 864), Rect::new(-1536, 0, 1536, 864)];
        let fills = |r| fills_a_monitor(r, monitors.into_iter());
        assert!(fills(monitors[1]));
        // Picked a pixel too wide, and both.
        assert!(fills(Rect::new(-1536, 0, 1537, 864)));
        assert!(fills(Rect::new(-1536, 0, 3072, 864)));
        assert!(!fills(Rect::new(-1518, 10, 1467, 803)));
        assert!(!fills(Rect::new(-1536, 0, 1536, 816)));
    }

    #[test]
    fn pre_record_drag_moves_and_resizes_with_min_size() {
        let orig = Rect::new(100, 100, 200, 150);
        assert_eq!(apply_pre_drag(orig, PreEdge::Move, 25, -10), Rect::new(125, 90, 200, 150));
        assert_eq!(apply_pre_drag(orig, PreEdge::SE, 50, 30), Rect::new(100, 100, 250, 180));
        assert_eq!(apply_pre_drag(orig, PreEdge::NW, -20, -15), Rect::new(80, 85, 220, 165));
        let shrunk = apply_pre_drag(orig, PreEdge::NW, 500, 500);
        assert_eq!(shrunk.w, PRE_MIN);
        assert_eq!(shrunk.h, PRE_MIN);
    }

    #[test]
    fn quitting_waits_for_the_file_but_not_forever() {
        let s = Duration::from_secs;
        assert!(quit_waits(true, false, s(200), s(0)));
        assert!(!quit_waits(true, false, s(301), s(0)));
        // Saved after four minutes: its tasks get a little time of their own.
        assert!(quit_waits(false, true, s(245), s(5)));
        assert!(!quit_waits(false, true, s(275), s(31)));
        assert!(!quit_waits(false, false, s(1), s(0)));
    }
}
