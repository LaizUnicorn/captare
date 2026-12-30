//! The mouse highlighter: rings or dots where the buttons are pressed, and a spot under the
//! pointer. It listens to raw input (no hook, so the mouse is never slowed down) and draws with
//! small click-through windows, which screenshots and recordings show. Costs nothing while off.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Instant;

use super::layered::Layered;
use super::*;
use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONEAREST, MonitorFromPoint};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::{VK_MBUTTON, VK_RBUTTON};
use windows::Win32::UI::Input::{GetRawInputData, HRAWINPUT, RAWINPUT, RAWINPUTDEVICE, RAWINPUTHEADER, RID_INPUT, RIDEV_INPUTSINK, RIDEV_REMOVE, RIM_TYPEMOUSE, RegisterRawInputDevices};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, DispatchMessageW, GetMessageW, GetSystemMetrics, HWND_MESSAGE, KillTimer, MSG, PostThreadMessageW, SM_SWAPBUTTON, SetTimer, WINDOW_EX_STYLE,
    WINDOW_STYLE, WM_INPUT, WM_QUIT, WM_TIMER, WM_USER,
};

const WAKE_MSG: u32 = WM_USER + 1;

use crate::MouseMarks;

struct Running {
    thread: u32,
    marks: Arc<Mutex<MouseMarks>>,
    handle: std::thread::JoinHandle<()>,
}

static RUNNING: Mutex<Option<Running>> = Mutex::new(None);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Turn the highlighter on with these marks, change them, or turn it off.
pub fn mark_mouse(marks: Option<MouseMarks>) -> Result<()> {
    let mut running = lock(&RUNNING);
    if running.as_ref().is_some_and(|r| r.handle.is_finished()) {
        *running = None;
    }
    match (marks, running.take()) {
        (Some(m), Some(r)) => {
            *lock(&r.marks) = m;
            // SAFETY: wakes the message loop of our own thread to redraw at once.
            unsafe {
                let _ = PostThreadMessageW(r.thread, WAKE_MSG, Default::default(), Default::default());
            }
            *running = Some(r);
        }
        (Some(m), None) => {
            let marks = Arc::new(Mutex::new(m));
            let (tx, rx) = std::sync::mpsc::channel();
            let own = marks.clone();
            let handle = std::thread::Builder::new().name("mouse-marks".into()).spawn(move || run(&own, &tx))?;
            let thread = rx.recv().context("the mouse highlighter ended at once")??;
            *running = Some(Running { thread, marks, handle });
        }
        (None, Some(r)) => {
            // SAFETY: ends the loop of our own thread.
            unsafe { PostThreadMessageW(r.thread, WM_QUIT, Default::default(), Default::default()) }.context("stopping the mouse highlighter")?;
            let _ = r.handle.join();
        }
        (None, None) => {}
    }
    Ok(())
}

/// Whether the highlighter is on.
pub fn marking_mouse() -> bool {
    lock(&RUNNING).as_ref().is_some_and(|r| !r.handle.is_finished())
}

fn register(flags: windows::Win32::UI::Input::RAWINPUTDEVICE_FLAGS, target: HWND) -> windows::core::Result<()> {
    // The generic mouse.
    let d = RAWINPUTDEVICE { usUsagePage: 1, usUsage: 2, dwFlags: flags, hwndTarget: target };
    // SAFETY: one well-formed device.
    unsafe { RegisterRawInputDevices(&[d], std::mem::size_of::<RAWINPUTDEVICE>() as u32) }
}

/// One press, shown until a moment after the button is let go.
struct Mark {
    /// 0 left, 1 right, 2 middle.
    button: usize,
    at: (i32, i32),
    started: Instant,
    released: Option<Instant>,
    window: Layered,
}

fn run(marks: &Mutex<MouseMarks>, started: &std::sync::mpsc::Sender<Result<u32>>) {
    // SAFETY: a message-only window of a system class, destroyed below.
    let sink = unsafe { CreateWindowExW(WINDOW_EX_STYLE(0), windows::core::w!("STATIC"), PCWSTR::null(), WINDOW_STYLE(0), 0, 0, 0, 0, Some(HWND_MESSAGE), None, None, None) };
    let ready = sink.and_then(|w| register(RIDEV_INPUTSINK, w).map(|()| w));
    let sink = match ready {
        Ok(w) => w,
        Err(e) => {
            let _ = started.send(Err(anyhow!(e).context("listening to the mouse")));
            return;
        }
    };
    let _ = started.send(Ok(unsafe { GetCurrentThreadId() }));
    log::debug!("mouse highlighter on");
    let mut shown: Vec<Mark> = Vec::new();
    let mut spot: Option<(Layered, (i32, i32))> = None;
    let (mut timer, mut quiet) = (0usize, 0);
    // A spot already there before the mouse moves.
    let mut wake = true;
    let mut msg = MSG::default();
    // SAFETY: a plain message loop.
    loop {
        if wake && timer == 0 {
            (timer, quiet) = (unsafe { SetTimer(None, 0, 16, None) }, 0);
        }
        wake = false;
        if unsafe { GetMessageW(&mut msg, None, 0, 0) }.0 <= 0 {
            break;
        }
        if msg.message == WM_INPUT {
            let m = lock(marks).clone();
            for (button, down) in pressed(HRAWINPUT(msg.lParam.0 as *mut _)) {
                if !down {
                    shown.iter_mut().filter(|k| k.button == button && k.released.is_none()).for_each(|k| k.released = Some(Instant::now()));
                } else if m.buttons[button].is_some() && shown.len() < 16 {
                    let mut p = POINT::default();
                    let _ = unsafe { GetCursorPos(&mut p) };
                    match Layered::new(true) {
                        Ok(window) => shown.push(Mark { button, at: (p.x, p.y), started: Instant::now(), released: None, window }),
                        Err(e) => log::warn!("mouse highlighter: {e:#}"),
                    }
                    wake = true;
                }
            }
            wake |= m.spot.is_some() || !shown.is_empty();
        } else if msg.message == WAKE_MSG {
            wake = true;
            continue;
        } else if msg.message == WM_TIMER && msg.hwnd.0.is_null() {
            let m = lock(marks).clone();
            let mut p = POINT::default();
            let _ = unsafe { GetCursorPos(&mut p) };
            let moved = step(&m, (p.x, p.y), &mut shown, &mut spot);
            quiet = if moved || !shown.is_empty() { 0 } else { quiet + 1 };
            if quiet > 5 {
                let _ = unsafe { KillTimer(None, timer) };
                timer = 0;
            }
            continue;
        }
        unsafe { DispatchMessageW(&msg) };
    }
    if timer != 0 {
        let _ = unsafe { KillTimer(None, timer) };
    }
    let _ = register(RIDEV_REMOVE, HWND::default());
    drop((shown, spot));
    let _ = unsafe { DestroyWindow(sink) };
    log::debug!("mouse highlighter off");
}

/// The buttons that went down or up with this input: (button, down).
fn pressed(input: HRAWINPUT) -> Vec<(usize, bool)> {
    let mut raw = RAWINPUT::default();
    let mut size = std::mem::size_of::<RAWINPUT>() as u32;
    // SAFETY: the buffer has the size given; the union is read as the type it tells.
    let flags = unsafe {
        let n = GetRawInputData(input, RID_INPUT, Some((&mut raw as *mut RAWINPUT).cast()), &mut size, std::mem::size_of::<RAWINPUTHEADER>() as u32);
        if n == u32::MAX || raw.header.dwType != RIM_TYPEMOUSE.0 {
            return Vec::new();
        }
        raw.data.mouse.Anonymous.Anonymous.usButtonFlags as u32
    };
    if flags == 0 {
        return Vec::new();
    }
    // Raw input doesn't know about swapped buttons.
    let swapped = unsafe { GetSystemMetrics(SM_SWAPBUTTON) } != 0;
    buttons(flags, swapped)
}

fn buttons(flags: u32, swapped: bool) -> Vec<(usize, bool)> {
    [(0, true), (0, false), (1, true), (1, false), (2, true), (2, false)]
        .into_iter()
        .enumerate()
        .filter(|(bit, _)| flags & (1 << bit) != 0)
        .map(|(_, (b, down))| (if swapped && b < 2 { 1 - b } else { b }, down))
        .collect()
}

/// Draw everything as it is now. Whether the spot moved.
fn step(m: &MouseMarks, pointer: (i32, i32), shown: &mut Vec<Mark>, spot: &mut Option<(Layered, (i32, i32))>) -> bool {
    let millis = m.millis.clamp(60, 5000) as f32;
    let scale = |at: (i32, i32)| {
        let (mut x, mut y) = (96, 96);
        // SAFETY: plain queries.
        let _ = unsafe { GetDpiForMonitor(MonitorFromPoint(POINT { x: at.0, y: at.1 }, MONITOR_DEFAULTTONEAREST), MDT_EFFECTIVE_DPI, &mut x, &mut y) };
        x as f32 / 96.0
    };
    let around = |at: (i32, i32), side: i32| Rect::new(at.0 - side / 2, at.1 - side / 2, side, side);
    let swapped = unsafe { GetSystemMetrics(SM_SWAPBUTTON) } != 0;
    shown.retain_mut(|k| {
        let held = match (k.button, swapped) {
            (0, true) => VK_RBUTTON,
            (1, true) => VK_LBUTTON,
            (b, _) => [VK_LBUTTON, VK_RBUTTON, VK_MBUTTON][b],
        };
        // A release that never came (the click opened a window of an administrator, say).
        // SAFETY: plain query.
        if k.released.is_none() && unsafe { GetAsyncKeyState(held.0 as i32) } as u16 & 0x8000 == 0 {
            k.released = Some(Instant::now());
        }
        if k.released.is_none() {
            k.at = pointer;
        }
        let gone = k.released.map_or(0.0, |r| r.elapsed().as_secs_f32() * 1000.0 / millis);
        let Some(color) = m.buttons[k.button].filter(|_| gone < 1.0) else { return false };
        let grown = (k.started.elapsed().as_secs_f32() * 1000.0 / millis).min(1.0);
        let s = scale(k.at);
        let (side, px) = if m.rings { ring(m.size as f32 * s, s, color, grown, 1.0 - gone) } else { dot(m.size as f32 * s, color, 0.65 * (1.0 - gone)) };
        if let Err(e) = k.window.show(around(k.at, side), &px) {
            log::debug!("mouse highlighter: {e:#}");
        }
        true
    });
    let Some(color) = m.spot else {
        *spot = None;
        return false;
    };
    if spot.as_ref().is_some_and(|(_, at)| *at == pointer) {
        return false;
    }
    let window = match spot.take() {
        Some((w, _)) => w,
        None => match Layered::new(true) {
            Ok(w) => w,
            Err(_) => return false,
        },
    };
    let (side, px) = dot(m.size as f32 * scale(pointer), color, 0.35);
    if let Err(e) = window.show(around(pointer, side), &px) {
        log::debug!("mouse highlighter: {e:#}");
        window.hide();
    }
    *spot = Some((window, pointer));
    true
}

/// A square picture (BGRA, multiplied by the alpha) with the alpha `f` gives for each distance
/// from its middle.
fn round(side: i32, c: [u8; 3], f: impl Fn(f32) -> f32) -> (i32, Vec<u8>) {
    let mid = side as f32 / 2.0;
    let mut v = Vec::with_capacity((side * side * 4) as usize);
    for y in 0..side {
        for x in 0..side {
            let d = (x as f32 + 0.5 - mid).hypot(y as f32 + 0.5 - mid);
            let a = f(d).clamp(0.0, 1.0);
            v.extend([c[2], c[1], c[0]].map(|c| (c as f32 * a) as u8));
            v.push((a * 255.0).ceil() as u8);
        }
    }
    (side, v)
}

/// A filled circle `size` wide.
fn dot(size: f32, c: [u8; 3], alpha: f32) -> (i32, Vec<u8>) {
    let r = size / 2.0;
    round(size.ceil() as i32 + 2, c, |d| (r + 0.5 - d).clamp(0.0, 1.0) * alpha)
}

/// A ring that grows to `size`, with a soft glow.
fn ring(size: f32, scale: f32, c: [u8; 3], grown: f32, alpha: f32) -> (i32, Vec<u8>) {
    let (line, glow) = (1.5 * scale, 6.0 * scale);
    let r = size / 2.0 * (0.35 + 0.65 * grown);
    round((size + 2.0 * glow).ceil() as i32 + 2, c, |d| {
        let off = (d - r).abs();
        let soft = (1.0 - off / glow).max(0.0);
        ((line + 0.5 - off).clamp(0.0, 1.0) * 0.9).max(soft * soft * 0.4) * alpha
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buttons_of_an_input() {
        assert_eq!(buttons(1, false), [(0, true)]);
        assert_eq!(buttons(2 | 4, false), [(0, false), (1, true)]);
        assert_eq!(buttons(1 | 32, true), [(1, true), (2, false)]);
        assert!(buttons(0x400, false).is_empty());
    }

    #[test]
    fn marks_are_round_and_fade_out() {
        let at = |(side, v): &(i32, Vec<u8>), x: i32, y: i32| v[((y * side + x) * 4 + 3) as usize];
        let d = dot(20.0, [255, 0, 0], 0.65);
        assert!(at(&d, d.0 / 2, d.0 / 2) > 160 && at(&d, 0, 0) == 0);
        let r = ring(60.0, 1.0, [0, 255, 0], 1.0, 1.0);
        let (mid, edge) = (r.0 / 2, r.0 / 2 + 30);
        assert!(at(&r, edge, mid) > 180 && at(&r, mid, mid) == 0, "{}", at(&r, edge, mid));
        assert!(ring(60.0, 1.0, [0, 255, 0], 1.0, 0.0).1.iter().all(|b| *b == 0));
        // Never brighter than its alpha, or it would glow.
        assert!(r.1.as_chunks::<4>().0.iter().all(|p| p[0] <= p[3] && p[1] <= p[3] && p[2] <= p[3]));
    }
}
