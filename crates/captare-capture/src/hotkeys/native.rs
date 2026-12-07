//! Windows / macOS hotkeys via `global-hotkey` (RegisterHotKey / Carbon RegisterEventHotKey).
//!
//! Windows: the manager lives on a dedicated thread running a Win32 message loop.
//! macOS: Carbon requires the main thread's run loop, so `start` must be called on the
//! main thread (the UI event loop drives it); events are delivered from a helper thread.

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
        "Print" => PrintScreen,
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

#[cfg(windows)]
enum Cmd {
    Rebind(Vec<Binding>, mpsc::Sender<Result<()>>),
}

pub(crate) struct NativeHotkeys {
    #[cfg(windows)]
    tx: mpsc::Sender<Cmd>,
    #[cfg(target_os = "macos")]
    state: std::sync::Mutex<MacState>,
    #[cfg(target_os = "macos")]
    ids: std::sync::Arc<std::sync::Mutex<HashMap<u32, String>>>,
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
        use windows::Win32::UI::WindowsAndMessaging::{DispatchMessageW, PeekMessageW, TranslateMessage, MSG, PM_REMOVE};
        let (tx, rx) = mpsc::channel::<Cmd>();
        let (ready_tx, ready_rx) = mpsc::channel();
        std::thread::Builder::new().name("captare-hotkeys".into()).spawn(move || {
            let manager = match GlobalHotKeyManager::new() {
                Ok(m) => m,
                Err(e) => {
                    let _ = ready_tx.send(Err(anyhow!("{e}")));
                    return;
                }
            };
            let mut registered = Vec::new();
            let mut ids = HashMap::new();
            let _ = ready_tx.send(register(&manager, &mut registered, &mut ids, &bindings));
            let events = GlobalHotKeyEvent::receiver();
            loop {
                // SAFETY: standard non-blocking message pump on this thread.
                unsafe {
                    let mut msg = MSG::default();
                    while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                        let _ = TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                }
                while let Ok(ev) = events.try_recv() {
                    if ev.state() == HotKeyState::Pressed {
                        if let Some(id) = ids.get(&ev.id()).cloned() {
                            let cb = cb.clone();
                            std::thread::spawn(move || cb(id));
                        }
                    }
                }
                match rx.try_recv() {
                    Ok(Cmd::Rebind(b, reply)) => {
                        let _ = reply.send(register(&manager, &mut registered, &mut ids, &b));
                    }
                    Err(mpsc::TryRecvError::Disconnected) => {
                        let _ = manager.unregister_all(&registered);
                        return;
                    }
                    Err(mpsc::TryRecvError::Empty) => {}
                }
                std::thread::sleep(std::time::Duration::from_millis(15));
            }
        })?;
        ready_rx.recv().map_err(|_| anyhow!("hotkey thread died"))??;
        Ok(NativeHotkeys { tx })
    }

    #[cfg(target_os = "macos")]
    pub fn start(bindings: Vec<Binding>, cb: Callback) -> Result<NativeHotkeys> {
        let manager = GlobalHotKeyManager::new().map_err(|e| anyhow!("{e}"))?;
        let mut registered = Vec::new();
        let ids = std::sync::Arc::new(std::sync::Mutex::new(HashMap::new()));
        register(&manager, &mut registered, &mut ids.lock().unwrap(), &bindings)?;
        let ids2 = ids.clone();
        std::thread::Builder::new().name("captare-hotkeys".into()).spawn(move || {
            let events = GlobalHotKeyEvent::receiver();
            while let Ok(ev) = events.recv() {
                if ev.state() == HotKeyState::Pressed {
                    let id = ids2.lock().ok().and_then(|m| m.get(&ev.id()).cloned());
                    if let Some(id) = id {
                        let cb = cb.clone();
                        std::thread::spawn(move || cb(id));
                    }
                }
            }
        })?;
        Ok(NativeHotkeys { state: std::sync::Mutex::new(MacState { manager, registered }), ids })
    }

    pub fn rebind(&self, bindings: Vec<Binding>) -> Result<()> {
        #[cfg(windows)]
        {
            let (tx, rx) = mpsc::channel();
            self.tx.send(Cmd::Rebind(bindings, tx)).map_err(|_| anyhow!("hotkey thread gone"))?;
            rx.recv().map_err(|_| anyhow!("hotkey thread gone"))?
        }
        #[cfg(target_os = "macos")]
        {
            let mut g = self.state.lock().map_err(|_| anyhow!("poisoned"))?;
            let MacState { manager, registered } = &mut *g;
            let mut ids = self.ids.lock().map_err(|_| anyhow!("poisoned"))?;
            register(manager, registered, &mut ids, &bindings)
        }
    }
}

