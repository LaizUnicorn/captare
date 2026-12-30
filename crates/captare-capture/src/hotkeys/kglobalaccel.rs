//! KDE Plasma's global shortcut service, `org.kde.kglobalaccel` (KWin on Plasma 6, the
//! kglobalaccel daemon on Plasma 5; X11 and Wayland alike).
//!
//! Plasma keeps every global shortcut there and shows them in System Settings →
//! Keyboard → Shortcuts. Captare registers each workflow as an action of its own
//! component (the app id, the same component the GlobalShortcuts portal used, so
//! shortcuts made through the portal are taken over, not duplicated) and keeps the two
//! sides in step:
//!
//! * A key set in Captare is written to Plasma at once (`setShortcutKeys` with
//!   `NoAutoloading`), keeping any alternate keys added in System Settings.
//! * A key changed in System Settings arrives as `yourShortcutsChanged` and is written
//!   to Captare's settings (through the change callback).
//! * At start, changes made on either side while Captare was not running are told
//!   apart with the keys Plasma had the last time ([`plan`], stored in the data dir).
//!
//! The portal can't do this: xdg-desktop-portal-kde only takes an app's keys for
//! shortcut ids it has never seen (later ones are ignored, `Autoloading`), and Captare
//! had no handler for its `ShortcutsChanged`.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use zbus::blocking::{Connection, MessageIterator};
use zbus::zvariant::OwnedValue;
use zbus::MatchRule;

use super::{Accelerator, Binding, Callback, ChangeCallback, KeyChange};

pub(crate) const SERVICE: &str = "org.kde.kglobalaccel";
const PATH: &str = "/kglobalaccel";
const IFACE: &str = "org.kde.KGlobalAccel";
const COMPONENT_IFACE: &str = "org.kde.kglobalaccel.Component";
/// The component unique name: the app id, as xdg-desktop-portal-kde names an app's
/// component (`GlobalShortcutsSession::componentName`).
const COMPONENT: &str = captare_core::APP_ID;
const FRIENDLY: &str = captare_core::APP_NAME;

/// `KGlobalAccelD::SetShortcutFlag`.
const SET_PRESENT: u32 = 2;
const NO_AUTOLOADING: u32 = 4;

/// One QKeySequence on the wire: `(ai)`, four Qt key combinations, zero-padded.
type WireSeq = (Vec<i32>,);
/// A key sequence without its padding: one Qt key combination per chord.
type Seq = Vec<i32>;

/// The component's object path: `/component/` + the unique name with every character
/// other than `[A-Za-z0-9_]` replaced by `_` (kglobalacceld `Component::dbusPath`).
fn component_path(unique: &str) -> String {
    let s: String = unique.chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' { c } else { '_' }).collect();
    format!("/component/{s}")
}

fn action_id(b: &Binding) -> Vec<String> {
    vec![COMPONENT.to_string(), b.id.clone(), FRIENDLY.to_string(), b.label.clone()]
}

fn trim(s: &[i32]) -> Seq {
    s.iter().copied().filter(|k| *k != 0).collect()
}

fn from_wire(keys: Vec<WireSeq>) -> Vec<Seq> {
    keys.into_iter().map(|(s,)| trim(&s)).filter(|s| !s.is_empty()).collect()
}

fn to_wire(seqs: &[Seq]) -> Vec<WireSeq> {
    seqs.iter()
        .map(|s| {
            let mut v: Vec<i32> = s.iter().copied().take(4).collect();
            v.resize(4, 0);
            (v,)
        })
        .collect()
}

/// The key sequence Captare wants for a binding (empty: no key, or one it can't parse).
fn wanted(b: &Binding) -> Seq {
    if b.accelerator.trim().is_empty() {
        return Vec::new();
    }
    Accelerator::parse(&b.accelerator).ok().and_then(|a| a.to_qt()).map(|q| vec![q]).unwrap_or_default()
}

/// What Plasma's first key means for Captare's settings: `Some(None)` no key,
/// `Some(Some(key))` that key, `None` a key Captare can't name (multi-chord, media key).
fn from_seq(s: &[i32]) -> Option<Option<String>> {
    match s {
        [] => Some(None),
        [q] => Accelerator::from_qt(*q).map(|a| Some(a.to_config())),
        _ => None,
    }
}

/// How to bring one action in line at registration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Plan {
    /// Both sides agree (or Plasma's key can't be named in Captare: left alone).
    Keep,
    /// Write Captare's key to Plasma.
    Push,
    /// Plasma's key was changed in System Settings: write it to Captare's settings.
    Adopt,
}

/// `known`: Plasma has the action; `wanted`: Captare's key; `current`: Plasma's first
/// key; `last`: Plasma's first key the last time Captare saw it.
pub(crate) fn plan(known: bool, wanted: &[i32], current: &[i32], last: Option<&[i32]>) -> Plan {
    if !known {
        return Plan::Push;
    }
    if wanted == current {
        return Plan::Keep;
    }
    match last {
        // Plasma still has what it had: the key was changed in Captare (or Plasma refused
        // it last time, taken by another shortcut). Try again.
        Some(l) if l == current => Plan::Push,
        // Changed in System Settings while Captare wasn't running.
        Some(_) if from_seq(current).is_some() => Plan::Adopt,
        Some(_) => Plan::Keep,
        // Never synced (first run, or shortcuts made through the portal, which kept the
        // first keys it saw): Captare's settings win.
        None => Plan::Push,
    }
}

/// Plasma's keys last seen per action, kept across runs.
fn load_last(path: Option<&PathBuf>) -> HashMap<String, Seq> {
    path.and_then(|p| std::fs::read(p).ok()).and_then(|d| serde_json::from_slice(&d).ok()).unwrap_or_default()
}

fn save_last(path: Option<&PathBuf>, last: &HashMap<String, Seq>) {
    let Some(p) = path else { return };
    let r = serde_json::to_vec_pretty(last).map_err(anyhow::Error::from).and_then(|data| {
        if let Some(dir) = p.parent() {
            captare_core::fsutil::ensure_dir(dir, 0o755)?;
        }
        captare_core::fsutil::atomic_write(p, &data, 0o644).map_err(anyhow::Error::from)
    });
    if let Err(e) = r {
        log::debug!("saving the KDE shortcut state: {e:#}");
    }
}

struct State {
    bindings: Vec<Binding>,
    last: HashMap<String, Seq>,
    /// Actions whose key Plasma didn't take (empty) or keeps different, for Hotkey Settings.
    assigned: Vec<(String, String)>,
    /// The daemon sends `pressed` (Plasma 6): ignore the older `globalShortcutPressed`.
    new_signals: bool,
}

struct Inner {
    conn: Connection,
    state: Mutex<State>,
    op_lock: Mutex<()>,
    stop: AtomicBool,
    cb: Callback,
    on_change: ChangeCallback,
    store: Option<PathBuf>,
    /// The daemon's unique bus name: only it may trigger shortcuts.
    owner: Mutex<Option<String>>,
}

pub(crate) struct KGlobalAccelHotkeys {
    inner: Arc<Inner>,
}

impl Drop for KGlobalAccelHotkeys {
    fn drop(&mut self) {
        self.inner.stop.store(true, Ordering::SeqCst);
        // Release the keys (Plasma keeps them, inactive, in System Settings).
        let bindings = self.inner.state.lock().map(|s| s.bindings.clone()).unwrap_or_default();
        for b in &bindings {
            if let Err(e) = self.inner.call("setInactive", &(action_id(b),)) {
                log::debug!("kglobalaccel setInactive {}: {e}", b.id);
            }
        }
    }
}

impl Inner {
    fn call<B>(&self, method: &str, body: &B) -> zbus::Result<zbus::Message>
    where
        B: serde::Serialize + zbus::zvariant::DynamicType,
    {
        self.conn.call_method(Some(SERVICE), PATH, Some(IFACE), method, body)
    }

    fn refresh_owner(&self) {
        let owner = self
            .conn
            .call_method(Some("org.freedesktop.DBus"), "/org/freedesktop/DBus", Some("org.freedesktop.DBus"), "GetNameOwner", &(SERVICE,))
            .ok()
            .and_then(|r| r.body().deserialize::<String>().ok());
        if let Ok(mut o) = self.owner.lock() {
            *o = owner;
        }
    }

    /// Register `bindings` with Plasma and bring both sides in line ([`plan`]).
    fn register(&self, bindings: Vec<Binding>) -> Result<()> {
        let _op = self.op_lock.lock().map_err(|_| anyhow!("hotkey state poisoned"))?;
        self.register_locked(bindings)
    }

    /// Re-register whatever bindings are currently stored (used when KWin restarts).
    fn reregister_current(&self) -> Result<()> {
        let _op = self.op_lock.lock().map_err(|_| anyhow!("hotkey state poisoned"))?;
        if self.stop.load(Ordering::SeqCst) {
            return Ok(());
        }
        let bindings = self.state.lock().map(|s| s.bindings.clone()).unwrap_or_default();
        self.register_locked(bindings)
    }

    fn register_locked(&self, bindings: Vec<Binding>) -> Result<()> {
        // One action per id (the app already keeps names unique).
        let mut seen = HashSet::new();
        let bindings: Vec<Binding> = bindings.into_iter().filter(|b| seen.insert(b.id.clone())).collect();
        let listed: Vec<Vec<String>> = self
            .call("allActionsForComponent", &(vec![COMPONENT, "", "", ""],))
            .and_then(|r| r.body().deserialize())
            .unwrap_or_else(|e| {
                // A component that doesn't exist yet is an error too.
                log::debug!("kglobalaccel allActionsForComponent: {e}");
                Vec::new()
            });
        let known: HashSet<String> = listed.into_iter().filter_map(|a| a.get(1).cloned()).collect();
        let mut st = self.state.lock().map_err(|_| anyhow!("hotkey state poisoned"))?;
        // Workflows removed, renamed or turned off in Captare: drop them from Plasma.
        for id in known.iter().filter(|id| !bindings.iter().any(|b| &b.id == *id)) {
            log::debug!("removing the KDE shortcut {id} (no such workflow any more)");
            if let Err(e) = self.call("unregister", &(COMPONENT, id.as_str())) {
                log::debug!("kglobalaccel unregister {id}: {e}");
            }
            st.last.remove(id);
        }
        let mut changes = Vec::new();
        let mut assigned = Vec::new();
        let mut out = Vec::with_capacity(bindings.len());
        let mut first_error = None;
        for mut b in bindings {
            let aid = action_id(&b);
            if let Err(e) = self.call("doRegister", &(&aid,)) {
                log::warn!("kglobalaccel doRegister {}: {e}", b.id);
                first_error.get_or_insert(anyhow::Error::from(e).context("kglobalaccel doRegister"));
                out.push(b);
                continue;
            }
            let is_known = known.contains(&b.id);
            let current: Vec<Seq> = if is_known {
                self.call("shortcutKeys", &(&aid,)).and_then(|r| r.body().deserialize::<Vec<WireSeq>>()).map(from_wire).unwrap_or_default()
            } else {
                Vec::new()
            };
            let p = current.first().cloned().unwrap_or_default();
            let c = wanted(&b);
            let plan = plan(is_known, &c, &p, st.last.get(&b.id).map(Vec::as_slice));
            let (keys, flags) = match plan {
                Plan::Push if c.is_empty() => (Vec::new(), SET_PRESENT | NO_AUTOLOADING),
                // Keep alternate keys added in System Settings.
                Plan::Push => (std::iter::once(c.clone()).chain(current.iter().skip(1).filter(|s| **s != c).cloned()).collect(), SET_PRESENT | NO_AUTOLOADING),
                // Autoloading: Plasma keeps what it has and only marks the action present.
                Plan::Keep | Plan::Adopt => (current.clone(), SET_PRESENT),
            };
            let now = match self.call("setShortcutKeys", &(&aid, to_wire(&keys), flags)).and_then(|r| r.body().deserialize::<Vec<WireSeq>>()) {
                Ok(k) => from_wire(k).into_iter().next().unwrap_or_default(),
                Err(e) => {
                    log::warn!("kglobalaccel setShortcutKeys {}: {e}", b.id);
                    first_error.get_or_insert(anyhow::Error::from(e).context("kglobalaccel setShortcutKeys"));
                    out.push(b);
                    continue;
                }
            };
            log::debug!("KDE shortcut {}: Captare {:?}, Plasma had {p:x?}, now {now:x?} ({plan:?})", b.id, b.accelerator);
            if plan == Plan::Adopt
                && let Some(key) = from_seq(&now)
            {
                log::info!("shortcut for {} changed in System Settings: {}", b.id, key.as_deref().unwrap_or("none"));
                b.accelerator = key.clone().unwrap_or_default();
                changes.push(KeyChange { id: b.id.clone(), accelerator: key });
            } else if !c.is_empty() && now != c {
                // Plasma kept another key or none (taken by another shortcut).
                let desc = from_seq(&now).flatten().unwrap_or_default();
                log::warn!("Plasma did not take {} for {} (another shortcut may use it)", b.accelerator, b.id);
                assigned.push((b.id.clone(), desc));
            }
            st.last.insert(b.id.clone(), now);
            out.push(b);
        }
        st.bindings = out;
        st.assigned = assigned.clone();
        save_last(self.store.as_ref(), &st.last);
        drop(st);
        super::set_assigned(assigned);
        if !changes.is_empty() {
            (self.on_change)(changes);
        }
        match first_error {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    /// A key changed in System Settings (or by another program).
    fn changed(&self, aid: &[String], seqs: Vec<Seq>) {
        if aid.first().map(String::as_str) != Some(COMPONENT) {
            return;
        }
        let Some(id) = aid.get(1).cloned() else { return };
        let p = seqs.into_iter().next().unwrap_or_default();
        let Ok(mut st) = self.state.lock() else { return };
        let Some(i) = st.bindings.iter().position(|b| b.id == id) else { return };
        st.last.insert(id.clone(), p.clone());
        save_last(self.store.as_ref(), &st.last);
        if wanted(&st.bindings[i]) == p {
            return;
        }
        let Some(key) = from_seq(&p) else {
            log::warn!("the shortcut for {id} was set to a key Captare can't name ({p:x?}); Captare's settings keep their key");
            return;
        };
        log::info!("shortcut for {id} changed in System Settings: {}", key.as_deref().unwrap_or("none"));
        st.bindings[i].accelerator = key.clone().unwrap_or_default();
        st.assigned.retain(|(a, _)| *a != id);
        let assigned = st.assigned.clone();
        drop(st);
        super::set_assigned(assigned);
        (self.on_change)(vec![KeyChange { id, accelerator: key }]);
    }

    fn trigger(&self, id: &str, token: Option<String>) {
        let ours = self.state.lock().map(|s| s.bindings.iter().any(|b| b.id == id)).unwrap_or(false);
        if !ours {
            return;
        }
        log::debug!("KDE shortcut {id} pressed (activation token: {})", if token.is_some() { "yes" } else { "no" });
        if let Some(t) = token {
            super::set_activation_token(t);
        }
        let (cb, id) = (self.cb.clone(), id.to_string());
        // Never block the signal loop on the app's handler.
        std::thread::spawn(move || cb(id));
    }

    fn handle(&self, msg: &zbus::Message) {
        let h = msg.header();
        let sender = h.sender().map(|s| s.to_string());
        let owner = self.owner.lock().ok().and_then(|o| o.clone());
        // Any session-bus peer can send a signal that looks like the daemon's.
        if owner.is_none() || sender != owner {
            return;
        }
        let (Some(member), Some(iface), Some(path)) = (h.member(), h.interface(), h.path()) else { return };
        let comp = component_path(COMPONENT);
        match (iface.as_str(), member.as_str()) {
            (COMPONENT_IFACE, "pressed") if path.as_str() == comp => {
                if let Ok(mut s) = self.state.lock() {
                    s.new_signals = true;
                }
                if let Ok((id, opts)) = msg.body().deserialize::<(String, HashMap<String, OwnedValue>)>() {
                    let token = opts.get("xdgActivationToken").and_then(|v| String::try_from(v.clone()).ok()).filter(|t| !t.is_empty());
                    self.trigger(&id, token);
                }
            }
            (COMPONENT_IFACE, "globalShortcutPressed") if path.as_str() == comp => {
                // Plasma 6 sends `pressed` first, then this one: act on one of them.
                if self.state.lock().map(|s| s.new_signals).unwrap_or(false) {
                    return;
                }
                if let Ok((component, id, _ts)) = msg.body().deserialize::<(String, String, i64)>()
                    && component == COMPONENT
                {
                    self.trigger(&id, None);
                }
            }
            (IFACE, "yourShortcutsChanged") => {
                if let Ok((aid, keys)) = msg.body().deserialize::<(Vec<String>, Vec<WireSeq>)>() {
                    self.changed(&aid, from_wire(keys));
                }
            }
            // Older daemons; a newer one sends both (the second finds nothing to do).
            (IFACE, "yourShortcutGotChanged") => {
                if let Ok((aid, keys)) = msg.body().deserialize::<(Vec<String>, Vec<i32>)>() {
                    self.changed(&aid, keys.into_iter().filter(|k| *k != 0).map(|k| vec![k]).collect());
                }
            }
            _ => {}
        }
    }
}

impl KGlobalAccelHotkeys {
    pub fn start(bindings: Vec<Binding>, cb: Callback, on_change: ChangeCallback) -> Result<KGlobalAccelHotkeys> {
        let conn = zbus::blocking::connection::Builder::session()
            .and_then(|b| b.method_timeout(Duration::from_secs(5)).build())
            .context("connecting to the D-Bus session bus")?;
        // Subscribe before registering so no change or press is missed.
        let signals = MatchRule::builder().msg_type(zbus::message::Type::Signal).sender(SERVICE)?.build();
        let signals = MessageIterator::for_match_rule(signals, &conn, Some(64))?;
        let owners = MatchRule::builder()
            .msg_type(zbus::message::Type::Signal)
            .sender("org.freedesktop.DBus")?
            .interface("org.freedesktop.DBus")?
            .member("NameOwnerChanged")?
            .arg(0, SERVICE)?
            .build();
        let owners = MessageIterator::for_match_rule(owners, &conn, Some(8))?;
        let store = Some(captare_core::paths::data_dir().join("kde-shortcuts.json"));
        let inner = Arc::new(Inner {
            conn,
            state: Mutex::new(State { bindings: Vec::new(), last: load_last(store.as_ref()), assigned: Vec::new(), new_signals: false }),
            op_lock: Mutex::new(()),
            stop: AtomicBool::new(false),
            cb,
            on_change,
            store,
            owner: Mutex::new(None),
        });
        // The first call starts the daemon where D-Bus activates it (Plasma 5).
        inner.call("allMainComponents", &()).context("kglobalaccel is not answering")?;
        inner.refresh_owner();
        inner.register(bindings)?;

        let i = inner.clone();
        std::thread::Builder::new().name("captare-kglobalaccel".into()).spawn(move || {
            for msg in signals {
                if i.stop.load(Ordering::SeqCst) {
                    break;
                }
                match msg {
                    Ok(m) => {
                        if i.stop.load(Ordering::SeqCst) {
                            break;
                        }
                        i.handle(&m);
                    }
                    Err(e) => {
                        log::warn!("kglobalaccel signal stream ended: {e}");
                        break;
                    }
                }
            }
        })?;
        let i = inner.clone();
        std::thread::Builder::new().name("captare-kglobalaccel-owner".into()).spawn(move || {
            for msg in owners {
                if i.stop.load(Ordering::SeqCst) {
                    break;
                }
                let Ok(msg) = msg else { break };
                if i.stop.load(Ordering::SeqCst) {
                    break;
                }
                let Ok((_, _, new)) = msg.body().deserialize::<(String, String, String)>() else { continue };
                if let Ok(mut o) = i.owner.lock() {
                    *o = (!new.is_empty()).then_some(new.clone());
                }
                // KWin (or the daemon) restarted: it lost the presence of our actions.
                if !new.is_empty() {
                    log::info!("kglobalaccel restarted; registering the shortcuts again");
                    if let Err(e) = i.reregister_current() {
                        log::warn!("registering the KDE shortcuts again: {e:#}");
                    }
                }
            }
        })?;
        Ok(KGlobalAccelHotkeys { inner })
    }

    pub fn rebind(&self, bindings: Vec<Binding>) -> Result<()> {
        self.inner.register(bindings)
    }

    /// Open System Settings on its Shortcuts page.
    pub fn configure(&self) -> Result<()> {
        for (program, args) in [("systemsettings", &["kcm_keys"][..]), ("kcmshell6", &["kcm_keys"][..]), ("kcmshell5", &["kcm_keys"][..])] {
            if crate::util::which(program).is_none() {
                continue;
            }
            let mut child = std::process::Command::new(program).args(args).stdin(std::process::Stdio::null()).spawn().with_context(|| format!("starting {program}"))?;
            std::thread::spawn(move || {
                let _ = child.wait();
            });
            return Ok(());
        }
        Err(anyhow!("System Settings (systemsettings or kcmshell6) was not found"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn q(s: &str) -> Seq {
        vec![Accelerator::parse(s).unwrap().to_qt().unwrap()]
    }

    #[test]
    fn component_path_matches_kglobalacceld() {
        assert_eq!(component_path("io.github.captare.Captare"), "/component/io_github_captare_Captare");
        assert_eq!(component_path("kwin"), "/component/kwin");
        assert_eq!(component_path("org.kde.spectacle.desktop"), "/component/org_kde_spectacle_desktop");
    }

    #[test]
    fn wire_sequences_are_padded_to_four_and_trimmed_back() {
        let w = to_wire(&[q("Ctrl+Print")]);
        assert_eq!(w, vec![(vec![0x0400_0000 | 0x0100_0009, 0, 0, 0],)]);
        assert_eq!(from_wire(w), vec![q("Ctrl+Print")]);
        // Empty sequences (a cleared slot) are dropped.
        assert_eq!(from_wire(vec![(vec![0, 0, 0, 0],), (vec![0x41, 0, 0, 0],)]), vec![vec![0x41]]);
        assert!(to_wire(&[]).is_empty());
    }

    #[test]
    fn wanted_and_named_keys() {
        let b = |k: &str| Binding { id: "Region".into(), label: "Region".into(), accelerator: k.into() };
        assert_eq!(wanted(&b("Ctrl+Shift+4")), vec![0x0400_0000 | 0x24]);
        assert!(wanted(&b("")).is_empty());
        assert!(wanted(&b("Ctrl+Bogus")).is_empty());
        assert_eq!(from_seq(&[]), Some(None));
        assert_eq!(from_seq(&q("Meta+Shift+Print")), Some(Some("Shift+Meta+Print".into())));
        assert_eq!(from_seq(&[0x0400_0000 | 0x24]), Some(Some("Ctrl+Shift+4".into())));
        // Multi-chord and media keys can't be named in Captare.
        assert_eq!(from_seq(&[0x0400_0000 | 0x4b, 0x0400_0000 | 0x43]), None);
        assert_eq!(from_seq(&[0x0100_0080]), None);
    }

    #[test]
    fn plan_decides_which_side_wins() {
        let (cp, mp, ap) = (q("Ctrl+Print"), q("Meta+Print"), q("Alt+Print"));
        let media = vec![0x0100_0080];
        // Plasma doesn't know the action yet.
        assert_eq!(plan(false, &cp, &[], None), Plan::Push);
        assert_eq!(plan(false, &cp, &[], Some(&mp)), Plan::Push);
        // Same key on both sides.
        assert_eq!(plan(true, &cp, &cp, None), Plan::Keep);
        assert_eq!(plan(true, &[], &[], Some(&cp)), Plan::Keep);
        // Changed in Captare (Plasma has what it had last time).
        assert_eq!(plan(true, &cp, &mp, Some(&mp)), Plan::Push);
        assert_eq!(plan(true, &[], &mp, Some(&mp)), Plan::Push);
        // Plasma refused the key last time (taken): try again.
        assert_eq!(plan(true, &cp, &[], Some(&[])), Plan::Push);
        // Changed in System Settings while Captare was closed.
        assert_eq!(plan(true, &cp, &ap, Some(&mp)), Plan::Adopt);
        assert_eq!(plan(true, &cp, &ap, Some(&cp)), Plan::Adopt);
        assert_eq!(plan(true, &cp, &[], Some(&cp)), Plan::Adopt);
        assert_eq!(plan(true, &[], &ap, Some(&[])), Plan::Adopt);
        // ...to a key Captare can't name: left alone on both sides.
        assert_eq!(plan(true, &cp, &media, Some(&cp)), Plan::Keep);
        // Never synced (the portal's stale first keys): Captare wins.
        assert_eq!(plan(true, &cp, &mp, None), Plan::Push);
        assert_eq!(plan(true, &cp, &media, None), Plan::Push);
    }

    #[test]
    fn last_keys_survive_a_restart() {
        let dir = std::env::temp_dir().join(format!("captare-kga-test-{}", std::process::id()));
        let path = dir.join("kde-shortcuts.json");
        let mut last = HashMap::new();
        last.insert("Region".to_string(), q("Ctrl+Print"));
        last.insert("Ocr".to_string(), Vec::new());
        save_last(Some(&path), &last);
        assert_eq!(load_last(Some(&path)), last);
        assert!(load_last(Some(&dir.join("missing.json"))).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
