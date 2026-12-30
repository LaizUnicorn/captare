//! Windows / macOS hotkeys via `global-hotkey` (RegisterHotKey / Carbon RegisterEventHotKey).
//!
//! Windows: the manager lives on a dedicated thread running a Win32 message loop.
//! macOS: Carbon requires the main thread's run loop, so `start` must be called on the
//! main thread (the UI event loop drives it); events are delivered from a helper thread,
//! one for all managers, since they share one channel of events.

use std::collections::HashMap;
#[cfg(windows)]
use std::sync::mpsc;

use anyhow::{anyhow, Result};
use global_hotkey::hotkey::{Code, HotKey, Modifiers};
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};

use super::{parse_bindings, Accelerator, Binding, Callback};

fn to_hotkey(a: &Accelerator) -> Option<HotKey> {
    let mut m = Modifiers::empty();
    if a.mods.ctrl {
        m |= Modifiers::CONTROL;
    }
    if a.mods.alt {
        m |= Modifiers::ALT;
    }
    if a.mods.shift {
        m |= Modifiers::SHIFT;
    }
    if a.mods.meta {
        m |= Modifiers::SUPER;
    }
    let code = key_code(&a.key)?;
    Some(HotKey::new((!m.is_empty()).then_some(m), code))
}

fn key_code(k: &str) -> Option<Code> {
    use Code::*;
    let c = match k {
        // Macs have no Print Screen: on a PC keyboard its key arrives as F13.
        "Print" => if cfg!(target_os = "macos") { F13 } else { PrintScreen },
        "space" => Space,
        "Return" => Enter,
        "Escape" => Escape,
        "Tab" => Tab,
        "BackSpace" => Backspace,
        "Insert" => Insert,
        "Delete" => Delete,
        "Home" => Home,
        "End" => End,
        "Page_Up" => PageUp,
        "Page_Down" => PageDown,
        "Left" => ArrowLeft,
        "Right" => ArrowRight,
        "Up" => ArrowUp,
        "Down" => ArrowDown,
        "Pause" => Pause,
        "Scroll_Lock" => ScrollLock,
        "minus" => Minus,
        "equal" | "plus" => Equal,
        "comma" => Comma,
        "period" => Period,
        "slash" => Slash,
        "backslash" => Backslash,
        "semicolon" => Semicolon,
        "apostrophe" => Quote,
        "grave" => Backquote,
        "bracketleft" => BracketLeft,
        "bracketright" => BracketRight,
        _ => {
            if k.len() == 1 {
                let ch = k.chars().next()?.to_ascii_uppercase();
                let name = if ch.is_ascii_digit() { format!("Digit{ch}") } else { format!("Key{ch}") };
                return name.parse().ok();
            }
            if k.starts_with('F') {
                return k.parse().ok();
            }
            return None;
        }
    };
    Some(c)
}

/// Posted to the hotkey thread: a command is waiting (it sleeps in GetMessageW otherwise).
#[cfg(windows)]
const WAKE: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 1;

#[cfg(windows)]
fn wake(thread: u32) -> Result<()> {
    use windows::Win32::Foundation::{LPARAM, WPARAM};
    // SAFETY: posts a plain message without pointers to a thread of this process.
    unsafe { windows::Win32::UI::WindowsAndMessaging::PostThreadMessageW(thread, WAKE, WPARAM(0), LPARAM(0)) }.map_err(|e| anyhow!("cannot wake the hotkey thread: {e}"))
}

#[cfg(windows)]
enum Cmd {
    Rebind(Vec<Binding>, mpsc::Sender<Result<()>>),
}

pub(crate) struct NativeHotkeys {
    /// Taken on drop, so the woken thread sees the channel closed and ends.
    #[cfg(windows)]
    tx: Option<mpsc::Sender<Cmd>>,
    /// The hotkey thread, woken with [`WAKE`] when a command is waiting.
    #[cfg(windows)]
    thread: u32,
    #[cfg(windows)]
    ended: super::Ended,
    #[cfg(target_os = "macos")]
    state: std::sync::Mutex<MacState>,
    #[cfg(target_os = "macos")]
    keys: std::sync::Arc<Keys>,
}

/// What each hotkey of a manager does.
#[cfg(target_os = "macos")]
struct Keys {
    ids: std::sync::Mutex<HashMap<u32, String>>,
    cb: Callback,
}

/// The running manager's, for [`listen`].
#[cfg(target_os = "macos")]
static KEYS: std::sync::Mutex<Option<std::sync::Arc<Keys>>> = std::sync::Mutex::new(None);

/// Run what [`KEYS`] says for every hotkey pressed from now on. Its thread is started once and
/// stays: a second one would take events from the first.
#[cfg(target_os = "macos")]
fn listen() -> Result<()> {
    static LISTENING: std::sync::Mutex<bool> = std::sync::Mutex::new(false);
    let mut listening = LISTENING.lock().map_err(|_| anyhow!("poisoned"))?;
    if *listening {
        return Ok(());
    }
    std::thread::Builder::new().name("captare-hotkeys".into()).spawn(|| {
        while let Ok(ev) = GlobalHotKeyEvent::receiver().recv() {
            if ev.state() != HotKeyState::Pressed {
                continue;
            }
            let Some(keys) = KEYS.lock().ok().and_then(|k| k.clone()) else { continue };
            let id = keys.ids.lock().ok().and_then(|m| m.get(&ev.id()).cloned());
            if let Some(id) = id {
                std::thread::spawn(move || (keys.cb)(id));
            }
        }
    })?;
    *listening = true;
    Ok(())
}

#[cfg(target_os = "macos")]
struct MacState {
    manager: GlobalHotKeyManager,
    registered: Vec<HotKey>,
}

// SAFETY (macOS): the Carbon hotkey manager is only touched behind the mutex; Carbon
// registration calls are thread-safe with respect to the main run loop dispatching events.
#[cfg(target_os = "macos")]
unsafe impl Send for MacState {}

/// Accelerators the last registration couldn't take (another program holds them).
pub(crate) static UNAVAILABLE: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

fn register(manager: &GlobalHotKeyManager, registered: &mut Vec<HotKey>, ids: &mut HashMap<u32, String>, bindings: &[Binding]) -> Result<()> {
    if let Err(e) = manager.unregister_all(registered) {
        log::warn!("the old hotkeys could not all be released: {e}");
    }
    registered.clear();
    ids.clear();
    let mut errors = Vec::new();
    for (b, acc) in parse_bindings(bindings) {
        let Some(hk) = acc.as_ref().and_then(to_hotkey) else {
            if acc.is_some() {
                log::warn!("hotkey {} for {} is left out: this system has no such key", b.accelerator, b.id);
            }
            continue;
        };
        match manager.register(hk) {
            Ok(()) => {
                log::debug!("hotkey {} registered for {}", b.accelerator, b.id);
                ids.insert(hk.id(), b.id.clone());
                registered.push(hk);
            }
            Err(e) => errors.push((b.accelerator.clone(), e)),
        }
    }
    if let Ok(mut u) = UNAVAILABLE.lock() {
        *u = errors.iter().map(|(a, _)| a.clone()).collect();
    }
    let errors: Vec<String> = errors
        .into_iter()
        .map(|(a, e)| match e {
            global_hotkey::Error::AlreadyRegistered(_) => format!("{a} (another program uses it)"),
            e => format!("{a} ({e})"),
        })
        .collect();
    if !errors.is_empty() {
        log::warn!("some hotkeys could not be registered: {}", errors.join(", "));
    }
    Ok(())
}

impl NativeHotkeys {
    #[cfg(windows)]
    pub fn start(bindings: Vec<Binding>, cb: Callback) -> Result<NativeHotkeys> {
        use windows::Win32::System::Threading::GetCurrentThreadId;
        use windows::Win32::UI::WindowsAndMessaging::{DispatchMessageW, GetMessageW, PeekMessageW, TranslateMessage, MSG, PM_NOREMOVE};
        let (tx, rx) = mpsc::channel::<Cmd>();
        let (ready_tx, ready_rx) = mpsc::channel();
        let (running, ended) = super::Ended::new();
        std::thread::Builder::new().name("captare-hotkeys".into()).spawn(move || {
            let _running = running;
            let manager = match GlobalHotKeyManager::new() {
                Ok(m) => m,
                Err(e) => {
                    let _ = ready_tx.send(Err(anyhow!("{e}")));
                    return;
                }
            };
            // SAFETY: no preconditions. The peek makes sure the thread has its message
            // queue before anyone posts to it.
            let thread = unsafe {
                let mut msg = MSG::default();
                let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
                GetCurrentThreadId()
            };
            let mut registered = Vec::new();
            let mut ids = HashMap::new();
            let _ = ready_tx.send(register(&manager, &mut registered, &mut ids, &bindings).map(|()| thread));
            let events = GlobalHotKeyEvent::receiver();
            loop {
                // Sleeps until a message comes: a hotkey (WM_HOTKEY to the manager's
                // window, which sends the event while it is dispatched) or WAKE.
                // SAFETY: standard message loop on the thread that owns the window.
                let got = unsafe {
                    let mut msg = MSG::default();
                    let got = GetMessageW(&mut msg, None, 0, 0).0;
                    if got > 0 && !(msg.hwnd.is_invalid() && msg.message == WAKE) {
                        let _ = TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                    got
                };
                if got == 0 {
                    // WM_QUIT: nobody posts it, but end as asked.
                    let _ = manager.unregister_all(&registered);
                    return;
                }
                if got < 0 {
                    // Can't wait for messages: poll as before rather than spin.
                    std::thread::sleep(std::time::Duration::from_millis(15));
                }
                while let Ok(ev) = events.try_recv() {
                    if ev.state() == HotKeyState::Pressed
                        && let Some(id) = ids.get(&ev.id()).cloned()
                    {
                        let cb = cb.clone();
                        std::thread::spawn(move || cb(id));
                    }
                }
                loop {
                    match rx.try_recv() {
                        Ok(Cmd::Rebind(b, reply)) => {
                            let _ = reply.send(register(&manager, &mut registered, &mut ids, &b));
                        }
                        Err(mpsc::TryRecvError::Disconnected) => {
                            let _ = manager.unregister_all(&registered);
                            return;
                        }
                        Err(mpsc::TryRecvError::Empty) => break,
                    }
                }
            }
        })?;
        let thread = ready_rx.recv().map_err(|_| anyhow!("hotkey thread died"))??;
        Ok(NativeHotkeys { tx: Some(tx), thread, ended })
    }

    #[cfg(target_os = "macos")]
    pub fn start(bindings: Vec<Binding>, cb: Callback) -> Result<NativeHotkeys> {
        let manager = GlobalHotKeyManager::new().map_err(|e| anyhow!("{e}"))?;
        let mut registered = Vec::new();
        let mut ids = HashMap::new();
        register(&manager, &mut registered, &mut ids, &bindings)?;
        let keys = std::sync::Arc::new(Keys { ids: std::sync::Mutex::new(ids), cb });
        *KEYS.lock().map_err(|_| anyhow!("poisoned"))? = Some(keys.clone());
        listen()?;
        Ok(NativeHotkeys { state: std::sync::Mutex::new(MacState { manager, registered }), keys })
    }

    pub fn rebind(&self, bindings: Vec<Binding>) -> Result<()> {
        #[cfg(windows)]
        {
            let (tx, rx) = mpsc::channel();
            self.tx.as_ref().ok_or_else(|| anyhow!("hotkey thread gone"))?.send(Cmd::Rebind(bindings, tx)).map_err(|_| anyhow!("hotkey thread gone"))?;
            wake(self.thread)?;
            rx.recv().map_err(|_| anyhow!("hotkey thread gone"))?
        }
        #[cfg(target_os = "macos")]
        {
            let mut g = self.state.lock().map_err(|_| anyhow!("poisoned"))?;
            let MacState { manager, registered } = &mut *g;
            let mut ids = self.keys.ids.lock().map_err(|_| anyhow!("poisoned"))?;
            register(manager, registered, &mut ids, &bindings)
        }
    }
}

#[cfg(target_os = "macos")]
impl Drop for NativeHotkeys {
    fn drop(&mut self) {
        // The manager releases the hotkeys. Not when another one runs already.
        if let Ok(mut k) = KEYS.lock()
            && k.as_ref().is_some_and(|k| std::sync::Arc::ptr_eq(k, &self.keys))
        {
            *k = None;
        }
    }
}

#[cfg(windows)]
impl Drop for NativeHotkeys {
    fn drop(&mut self) {
        // Close the channel first: the woken thread then releases the hotkeys and ends.
        self.tx = None;
        match wake(self.thread) {
            // The next registration may want the same keys.
            Ok(()) => self.ended.wait(),
            Err(e) => log::debug!("{e}"),
        }
    }
}
