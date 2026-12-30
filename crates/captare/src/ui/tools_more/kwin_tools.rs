//! Window tools: borderless window / keep above (KWin script), inspect window, and the
//! mouse highlighter (KWin's "mouseclick" and "trackmouse" effects over D-Bus).

use std::collections::HashMap;

use captare_capture::WindowInfo;
use gpui::{App, Context, ElementId, SharedString, Window, div, prelude::*, px};
use serde::Deserialize;

use super::*;
use crate::state::AppState;
use crate::ui::widgets::*;

/// Windows, where Captare does by itself what KWin does on KDE.
const WIN: bool = cfg!(windows);

fn is_kde() -> bool {
    cfg!(target_os = "linux") && captare_capture::desktop() == captare_capture::Desktop::Kde
}

/// Extra per-window properties only KWin knows.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
struct KwinWindow {
    id: String,
    resource_class: String,
    resource_name: String,
    desktop_file_name: String,
    window_role: String,
    window_type: String,
    output: String,
    no_border: bool,
    keep_above: bool,
    keep_below: bool,
    full_screen: bool,
    minimized: bool,
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
const JS_PRELUDE: &str = r#"
function report(o) { callDBus("@SERVICE@", "@PATH@", "io.github.captare.Tools", "Report", JSON.stringify(o)); }
function allWindows() { return workspace.windowList ? workspace.windowList() : workspace.clientList(); }
function describe(w) {
  var type = w.normalWindow ? "normal" : w.dialog ? "dialog" : w.utility ? "utility" : w.dock ? "dock" : w.splash ? "splash" : w.desktopWindow ? "desktop" : "other";
  return { id: String(w.internalId), resourceClass: String(w.resourceClass || ""), resourceName: String(w.resourceName || ""),
    desktopFileName: String(w.desktopFileName || ""), windowRole: String(w.windowRole || ""), windowType: type,
    output: w.output ? String(w.output.name || "") : "", noBorder: !!w.noBorder, keepAbove: !!w.keepAbove,
    keepBelow: !!w.keepBelow, fullScreen: !!w.fullScreen, minimized: !!w.minimized };
}
"#;

const LIST_SCRIPT: &str = r#"
(function () {
  var list = allWindows(); var out = [];
  for (var i = 0; i < list.length; i++) out.push(describe(list[i]));
  report(out);
})();
"#;

/// `@ID@` and `@WHAT@` are JSON string literals.
const TOGGLE_SCRIPT: &str = r#"
(function () {
  var id = @ID@, what = @WHAT@, list = allWindows(), res = null;
  for (var i = 0; i < list.length; i++) {
    var w = list[i];
    if (String(w.internalId) !== id) continue;
    if (what === "border") w.noBorder = !w.noBorder; else w.keepAbove = !w.keepAbove;
    res = describe(w);
  }
  report(res);
})();
"#;

/// The same for the window in front.
const TOGGLE_ACTIVE_SCRIPT: &str = r#"
(function () {
  var what = @WHAT@, w = workspace.windowList ? workspace.activeWindow : workspace.activeClient;
  if (!w || !w.normalWindow || w.pid === @PID@) return report(null);
  if (what === "border") w.noBorder = !w.noBorder; else w.keepAbove = !w.keepAbove;
  report(describe(w));
})();
"#;

/// Brings the window of `@PID@` to the front, unless another program is full screen.
#[cfg(target_os = "linux")]
const ACTIVATE_SCRIPT: &str = r#"
(function () {
  var list = allWindows(), six = !!workspace.windowList;
  var front = six ? workspace.activeWindow : workspace.activeClient;
  if (front && front.fullScreen && front.pid !== @PID@) return report(false);
  for (var i = 0; i < list.length; i++) {
    var w = list[i];
    if (w.pid !== @PID@ || !w.normalWindow) continue;
    if (six) workspace.activeWindow = w; else workspace.activeClient = w;
    return report(true);
  }
  report(false);
})();
"#;

/// On KDE Plasma, put Captare's window in front and give it the focus: after an update no
/// click or launcher opened it, and KWin would only mark it in the task bar.
#[cfg(target_os = "linux")]
pub fn activate_own_window() {
    if !is_kde() {
        return;
    }
    match dbus::run_script(&ACTIVATE_SCRIPT.replace("@PID@", &std::process::id().to_string())) {
        Ok(r) => log::debug!("KWin put the window in front: {r}"),
        Err(e) => log::warn!("KWin did not put the window in front: {e:#}"),
    }
}

#[cfg(target_os = "linux")]
mod dbus {
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::mpsc;
    use std::time::Duration;

    use anyhow::{Context as _, Result, anyhow, bail};
    use zbus::blocking::Connection;

    struct Receiver {
        tx: std::sync::Mutex<Option<mpsc::Sender<String>>>,
    }

    #[zbus::interface(name = "io.github.captare.Tools")]
    impl Receiver {
        fn report(&self, json: String) {
            if json.len() > 4 << 20 {
                return;
            }
            if let Some(tx) = self.tx.lock().ok().and_then(|mut g| g.take()) {
                let _ = tx.send(json);
            }
        }
    }

    static COUNTER: AtomicU32 = AtomicU32::new(0);

    /// Load, run and unload a KWin script; returns the JSON it passed to `report()`.
    pub fn run_script(body: &str) -> Result<String> {
        let conn = Connection::session()?;
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let obj_path = format!("/io/github/captare/Tools{n}");
        let service = conn.unique_name().ok_or_else(|| anyhow!("no unique bus name"))?.to_string();
        let (tx, rx) = mpsc::channel();
        conn.object_server().at(obj_path.as_str(), Receiver { tx: std::sync::Mutex::new(Some(tx)) }).context("registering D-Bus receiver")?;
        let dir = captare_core::paths::runtime_dir();
        captare_core::fsutil::ensure_private_dir(&dir)?;
        let pid = std::process::id();
        let script_path = dir.join(format!("kwin-tools-{pid}-{n}.js"));
        let full = format!("{}\n{}", super::JS_PRELUDE, body).replace("@SERVICE@", &service).replace("@PATH@", &obj_path);
        captare_core::fsutil::atomic_write(&script_path, full.as_bytes(), 0o600)?;
        let plugin = format!("captare-tools-{pid}-{n}");
        let result = (|| -> Result<String> {
            let reply =
                conn.call_method(Some("org.kde.KWin"), "/Scripting", Some("org.kde.kwin.Scripting"), "loadScript", &(script_path.to_string_lossy().as_ref(), plugin.as_str()))?;
            let id: i32 = reply.body().deserialize()?;
            if id < 0 {
                bail!("KWin refused to load the script");
            }
            // Plasma 6 uses /Scripting/Script<id>; Plasma 5 used /<id>.
            if conn.call_method(Some("org.kde.KWin"), format!("/Scripting/Script{id}").as_str(), Some("org.kde.kwin.Script"), "run", &()).is_err() {
                conn.call_method(Some("org.kde.KWin"), format!("/{id}").as_str(), Some("org.kde.kwin.Script"), "run", &())?;
            }
            rx.recv_timeout(Duration::from_secs(3)).context("KWin script did not report")
        })();
        let _ = conn.call_method(Some("org.kde.KWin"), "/Scripting", Some("org.kde.kwin.Scripting"), "unloadScript", &(plugin.as_str(),));
        let _ = std::fs::remove_file(&script_path);
        let _ = conn.object_server().remove::<Receiver, _>(obj_path.as_str());
        result
    }

    fn effects_call<R: serde::de::DeserializeOwned + zbus::zvariant::Type>(conn: &Connection, method: &str, name: &str) -> Result<R> {
        let reply = conn.call_method(Some("org.kde.KWin"), "/Effects", Some("org.kde.kwin.Effects"), method, &(name,))?;
        Ok(reply.body().deserialize()?)
    }

    pub fn effect_loaded(name: &str) -> Result<bool> {
        let conn = Connection::session()?;
        effects_call(&conn, "isEffectLoaded", name)
    }

    /// Load or unload a KWin effect for this session only (KWin's configuration is not
    /// changed). `activate` is a KWin global shortcut name invoked after loading.
    pub fn set_effect(name: &str, on: bool, activate: Option<&str>) -> Result<bool> {
        let conn = Connection::session()?;
        if !effects_call::<bool>(&conn, "isEffectSupported", name).unwrap_or(true) {
            bail!("the {name} effect is not supported by this compositor");
        }
        if on {
            if !effects_call::<bool>(&conn, "loadEffect", name)? && !effects_call::<bool>(&conn, "isEffectLoaded", name)? {
                bail!("KWin could not load the {name} effect");
            }
            if let Some(shortcut) = activate {
                // Give KWin a moment to register the effect's shortcuts.
                std::thread::sleep(Duration::from_millis(300));
                conn.call_method(Some("org.kde.kglobalaccel"), "/component/kwin", Some("org.kde.kglobalaccel.Component"), "invokeShortcut", &(shortcut,))
                    .with_context(|| format!("the {name} effect is loaded but could not be switched on"))?;
            }
        } else {
            conn.call_method(Some("org.kde.KWin"), "/Effects", Some("org.kde.kwin.Effects"), "unloadEffect", &(name,))?;
        }
        effects_call(&conn, "isEffectLoaded", name)
    }
}

#[cfg(not(target_os = "linux"))]
mod dbus {
    use anyhow::{Result, bail};
    pub fn run_script(_: &str) -> Result<String> {
        bail!("KWin is only available on Linux")
    }
    pub fn effect_loaded(_: &str) -> Result<bool> {
        bail!("KWin is only available on Linux")
    }
    pub fn set_effect(_: &str, _: bool, _: Option<&str>) -> Result<bool> {
        bail!("KWin is only available on Linux")
    }
}

fn kwin_windows() -> anyhow::Result<HashMap<String, KwinWindow>> {
    let json = dbus::run_script(LIST_SCRIPT)?;
    let list: Vec<KwinWindow> = serde_json::from_str(&json)?;
    Ok(list.into_iter().map(|w| (w.id.clone(), w)).collect())
}

fn toggle_script(id: &str, what: &str) -> anyhow::Result<String> {
    Ok(TOGGLE_SCRIPT.replace("@ID@", &serde_json::to_string(id)?).replace("@WHAT@", &serde_json::to_string(what)?))
}

// ---------------------------------------------------------------------------------------
// Window list (borderless + inspect).

#[derive(Clone, Copy, PartialEq, Eq)]
enum WinMode {
    Borderless,
    Inspect,
}

pub(super) struct WindowsView {
    mode: WinMode,
    windows: Vec<WindowInfo>,
    extras: HashMap<String, KwinWindow>,
    selected: Option<String>,
    status: String,
    busy: bool,
    /// Windows: a window without its border leaves the taskbar free.
    keep_taskbar: bool,
}

pub(super) fn open_borderless(cx: &mut App) {
    open_windows(WinMode::Borderless, cx);
}

pub(super) fn open_inspect(cx: &mut App) {
    open_windows(WinMode::Inspect, cx);
}

fn open_windows(mode: WinMode, cx: &mut App) {
    let (title, w, h) = match mode {
        WinMode::Borderless => (tr("Borderless Window"), 760.0, 520.0),
        WinMode::Inspect => (tr("Inspect Window"), 900.0, 600.0),
    };
    let opts = window_options(title, w, h, (560.0, 380.0), cx);
    let res = crate::ui::window::open(cx, opts, move |_, cx| {
        cx.new(|cx| {
            let mut v = WindowsView { mode, windows: vec![], extras: HashMap::new(), selected: None, status: String::new(), busy: false, keep_taskbar: false };
            if mode == WinMode::Inspect || is_kde() || WIN {
                v.refresh(cx);
            }
            v
        })
    });
    if let Err(e) = res {
        log::error!("cannot open {title}: {e:#}");
    }
}

/// What Windows tells about a window, in KWin's words.
fn own_frame(id: &str) -> Option<KwinWindow> {
    let (no_border, keep_above) = captare_capture::window_frame(id)?;
    Some(KwinWindow { id: id.to_string(), no_border, keep_above, ..Default::default() })
}

/// Switch the border (`"border"`) or staying above the others (`"above"`) of the window in
/// front, for a hotkey; says what it did.
pub fn toggle_active_window(what: &'static str, cx: &mut App) {
    if !WIN && !is_kde() {
        return crate::pipeline::notify_text(tr("Only on Windows and KDE Plasma"), "", cx);
    }
    let cap = AppState::get(cx).capturer.clone();
    cx.spawn(async move |cx| {
        let r = cx.background_spawn(async move { if WIN { toggle_front(what, &cap) } else { toggle_front_kwin(what) } }).await;
        cx.update(|cx| match r {
            Ok(Some(w)) => crate::pipeline::notify_text(changed(what, &w), "", cx),
            Ok(None) => crate::pipeline::notify_text(tr("No window is in front"), "", cx),
            Err(e) => crate::pipeline::error(tr("Cannot change the window"), &e, cx),
        });
    })
    .detach();
}

fn toggle_front(what: &str, cap: &std::sync::Mutex<Option<captare_capture::Capturer>>) -> anyhow::Result<Option<KwinWindow>> {
    let windows = match cap.lock().map_err(|_| anyhow::anyhow!("the screen capture is unavailable"))?.as_ref() {
        Some(c) => c.windows()?,
        None => return Ok(None),
    };
    let own = Some(std::process::id());
    let Some(w) = windows.into_iter().find(|w| w.active && w.pid != own && !matches!(w.title.as_str(), "Taskbar" | "Program Manager")) else { return Ok(None) };
    let k = own_frame(&w.id).unwrap_or_default();
    if what == "border" { captare_capture::set_borderless(&w.id, !k.no_border, false)? } else { captare_capture::set_above(&w.id, !k.keep_above)? }
    Ok(own_frame(&w.id))
}

fn toggle_front_kwin(what: &str) -> anyhow::Result<Option<KwinWindow>> {
    let script = TOGGLE_ACTIVE_SCRIPT.replace("@WHAT@", &serde_json::to_string(what)?).replace("@PID@", &std::process::id().to_string());
    Ok(serde_json::from_str(&dbus::run_script(&script)?)?)
}

fn changed(what: &str, w: &KwinWindow) -> String {
    match what {
        "border" if w.no_border => tr("Border hidden"),
        "border" => tr("Border shown"),
        _ if w.keep_above => tr("Keep above on"),
        _ => tr("Keep above off"),
    }
    .to_string()
}

impl WindowsView {
    fn refresh(&mut self, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.status = tr("Listing windows…").into();
        let (cap, backend) = {
            let st = AppState::get(cx);
            (st.capturer.clone(), st.config.capture.backend)
        };
        let kde = is_kde();
        cx.spawn(async move |this, cx| {
            let r = cx
                .background_spawn(async move {
                    let windows = AppState::with_capturer(&cap, backend, |c| c.windows())?;
                    let extras = if kde {
                        kwin_windows().unwrap_or_else(|e| {
                            log::warn!("KWin window details: {e:#}");
                            HashMap::new()
                        })
                    } else {
                        windows.iter().filter(|_| WIN).filter_map(|w| own_frame(&w.id).map(|k| (w.id.clone(), k))).collect()
                    };
                    Ok::<_, anyhow::Error>((windows, extras))
                })
                .await;
            let _ = this.update(cx, |v, cx| {
                v.busy = false;
                match r {
                    Ok((windows, extras)) => {
                        v.status = trn!("{n} window", "{n} windows", windows.len());
                        if v.selected.as_ref().is_none_or(|s| !windows.iter().any(|w| &w.id == s)) {
                            // Prefer a normal application window that is not Captare itself.
                            let normal = |w: &&WindowInfo| extras.get(&w.id).is_none_or(|e| e.window_type == "normal" || e.window_type == "dialog");
                            let foreign = |w: &&WindowInfo| !w.app_id.to_ascii_lowercase().contains("captare");
                            v.selected = windows.iter().find(|w| normal(w) && foreign(w)).or_else(|| windows.iter().find(normal)).or(windows.first()).map(|w| w.id.clone());
                        }
                        v.windows = windows;
                        v.extras = extras;
                        // Debug builds only: toggle the border of this tool's own window so
                        // the KWin script path can be checked without input injection.
                        #[cfg(debug_assertions)]
                        if v.mode == WinMode::Borderless
                            && crate::debug_hooks::flag(crate::debug_hooks::KWIN_TOGGLE)
                            && let Some(own) = v.windows.iter().find(|w| w.pid == Some(std::process::id()))
                        {
                            v.selected = Some(own.id.clone());
                            v.toggle("border", cx);
                        }
                    }
                    Err(e) => {
                        crate::trail::error("cannot list the windows", &e);
                        v.status = trf!("Cannot list windows: {error}", error = format!("{e:#}"))
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn toggle(&mut self, what: &'static str, cx: &mut Context<Self>) {
        // A second click before KWin answered would switch it straight back.
        if self.busy {
            return;
        }
        let Some(id) = self.selected.clone() else {
            return;
        };
        if WIN {
            let k = self.extras.get(&id).cloned().unwrap_or_default();
            let done = if what == "border" { captare_capture::set_borderless(&id, !k.no_border, self.keep_taskbar) } else { captare_capture::set_above(&id, !k.keep_above) };
            self.status = match done {
                Ok(()) => {
                    let now = own_frame(&id).unwrap_or_default();
                    let s = changed(what, &now);
                    self.extras.insert(id, now);
                    s
                }
                Err(e) => {
                    crate::trail::error("cannot change the window", &e);
                    trf!("Failed: {error}", error = format!("{e:#}"))
                }
            };
            return cx.notify();
        }
        let script = match toggle_script(&id, what) {
            Ok(s) => s,
            Err(e) => {
                crate::trail::error("cannot change the window", &e);
                self.status = format!("{e:#}");
                return;
            }
        };
        self.busy = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let r = cx.background_spawn(async move { dbus::run_script(&script) }).await;
            let _ = this.update(cx, |v, cx| {
                v.busy = false;
                match r.and_then(|json| Ok(serde_json::from_str::<Option<KwinWindow>>(&json)?)) {
                    Ok(Some(w)) => {
                        v.status = changed(what, &w);
                        v.extras.insert(w.id.clone(), w);
                    }
                    Ok(None) => v.status = tr("That window no longer exists").into(),
                    Err(e) => {
                        crate::trail::error("cannot change the window", &e);
                        v.status = trf!("Failed: {error}", error = format!("{e:#}"))
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn details(&self, w: &WindowInfo) -> Vec<(&'static str, String)> {
        let r = w.logical;
        let mut v = vec![
            (tr("Title"), w.title.clone()),
            (tr("App ID"), w.app_id.clone()),
            (tr("PID"), w.pid.map(|p| p.to_string()).unwrap_or_else(|| "-".into())),
            (tr("Position"), format!("{}, {}", r.x, r.y)),
            (tr("Size"), format!("{} × {}", r.w, r.h)),
            (tr("Active"), if w.active { tr("Yes") } else { tr("No") }.into()),
            (tr("Window ID"), w.id.clone()),
        ];
        if let Some(k) = self.extras.get(&w.id).filter(|_| !WIN) {
            let yes = |b: bool| if b { tr("Yes") } else { tr("No") }.to_string();
            v.extend([
                (tr("Resource Class"), k.resource_class.clone()),
                (tr("Resource Name"), k.resource_name.clone()),
                (tr("Desktop File"), k.desktop_file_name.clone()),
                (tr("Window Role"), k.window_role.clone()),
                (tr("Type"), k.window_type.clone()),
                (tr("Screen"), k.output.clone()),
                (tr("No Border"), yes(k.no_border)),
                (tr("Keep Above"), yes(k.keep_above)),
                (tr("Keep Below"), yes(k.keep_below)),
                (tr("Full Screen"), yes(k.full_screen)),
            ]);
        }
        v.into_iter().filter(|(_, s)| !s.is_empty()).collect()
    }

    fn list(&self, t: &Theme, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        let mut list =
            div().id("win-list").w(px(300.0)).flex_none().h_full().p_2().flex().flex_col().gap_0p5().bg(t.bg_alt).border_r_1().border_color(t.border);
        for (i, w) in self.windows.iter().enumerate() {
            let sel = self.selected.as_ref() == Some(&w.id);
            let id = w.id.clone();
            let extra = self.extras.get(&w.id);
            let title = if w.title.is_empty() { tr("(untitled)").to_string() } else { w.title.clone() };
            let hover = t.surface_hover;
            list = list.child(
                div()
                    .id(ElementId::Name(format!("win-{i}").into()))
                    .flex()
                    .flex_col()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .cursor_pointer()
                    .when(sel, |d| d.bg(t.selection_bg()))
                    .when(!sel, |d| d.hover(move |s| s.bg(hover)))
                    .on_click(cx.listener(move |v, _, _, cx| {
                        v.selected = Some(id.clone());
                        cx.notify();
                    }))
                    .child(div().text_sm().truncate().child(title))
                    .child(
                        div()
                            .flex()
                            .gap_1()
                            .items_center()
                            .child(div().text_xs().text_color(t.text_muted).truncate().child(w.app_id.clone()))
                            .when(w.active, |d| d.child(badge(tr("active"), t.success)))
                            .when(extra.is_some_and(|e| e.no_border), |d| d.child(badge(tr("no border"), t.warning)))
                            .when(extra.is_some_and(|e| e.keep_above), |d| d.child(badge(tr("above"), t.accent))),
                    ),
            );
        }
        if self.windows.is_empty() && !self.busy {
            list = list.child(muted(tr("No windows found"), t));
        }
        list
    }
}

impl Render for WindowsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let root = self.render_root(window, cx);
        crate::ui::csd::frame(root, window, cx)
    }
}

impl WindowsView {
    fn render_root(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement + gpui::Styled + use<> {
        let t = Theme::get(cx).clone();
        let kde = is_kde();
        if self.mode == WinMode::Borderless && !kde && !WIN {
            return window_root(&t).child(
                div().p_4().child(
                    card(Some(tr("KWin Only")), &t)
                        .child(muted(tr("Removing window borders and keeping windows above others uses KWin scripting, which is only available on KDE Plasma."), &t))
                        .child(muted(tr("On other desktops use the compositor's own window rules."), &t)),
                ),
            );
        }
        let selected = self.selected.as_ref().and_then(|id| self.windows.iter().find(|w| &w.id == id)).cloned();
        let detail: gpui::AnyElement = match &selected {
            None => div().flex_1().flex().items_center().justify_center().child(muted(tr("Select a window"), &t)).into_any_element(),
            Some(w) => {
                let rows = self.details(w);
                let all = rows.iter().map(|(k, v)| format!("{k}: {v}")).collect::<Vec<_>>().join("\n");
                let mut table = div().flex().flex_col().rounded_md().border_1().border_color(t.border).bg(t.surface);
                for (i, (k, v)) in rows.into_iter().enumerate() {
                    let copy_val = v.clone();
                    table = table.child(
                        div()
                            .flex()
                            .items_center()
                            .gap_3()
                            .px_3()
                            .py_0p5()
                            .when(i % 2 == 1, |d| d.bg(t.bg_alt))
                            .child(div().w(px(120.0)).flex_none().text_xs().text_color(t.text_muted).child(k))
                            .child(div().flex_1().min_w_0().text_sm().truncate().child(SharedString::from(v)))
                            .when(self.mode == WinMode::Inspect, |d| {
                                d.child(icon_button("copy", tr("Copy"), &t).id(ElementId::Name(format!("cp-{i}").into())).size(px(26.0)).on_click(move |_, _, cx| {
                                    let s = copy_val.clone();
                                    cx.background_spawn(async move { crate::trail::failed("cannot copy the text", captare_capture::clipboard::set_text(s)) }).detach();
                                }))
                            }),
                    );
                }
                let extra = self.extras.get(&w.id).cloned();
                crate::ui::scroll::scrolls("detail-bar", div()
                    .id("win-detail")
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .p_4()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .when(self.mode == WinMode::Borderless, |d| {
                        let nb = extra.as_ref().map(|e| e.no_border);
                        let ka = extra.as_ref().map(|e| e.keep_above);
                        d.child(div().text_lg().font_weight(gpui::FontWeight::SEMIBOLD).truncate().child(w.title.clone()))
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .gap_2()
                                    .child(
                                        button(
                                            "toggle-border",
                                            match nb {
                                                Some(true) => tr("Show Border"),
                                                Some(false) => tr("Remove Border"),
                                                None => tr("Toggle Border"),
                                            },
                                            ButtonKind::Primary,
                                            &t,
                                        )
                                        .on_click(cx.listener(|v, _, _, cx| v.toggle("border", cx))),
                                    )
                                    .child(
                                        button(
                                            "toggle-above",
                                            match ka {
                                                Some(true) => tr("Stop Keeping Above"),
                                                Some(false) => tr("Keep Above Others"),
                                                None => tr("Toggle Keep Above"),
                                            },
                                            ButtonKind::Normal,
                                            &t,
                                        )
                                        .on_click(cx.listener(|v, _, _, cx| v.toggle("above", cx))),
                                    ),
                            )
                            .when(WIN, |d| {
                                d.child(row(
                                    tr("Keep the Taskbar Free"),
                                    Some(tr("A window without its border fills the monitor, or all but the taskbar. Show Border puts it back as it was, while Captare runs")),
                                    switch("keep-taskbar", self.keep_taskbar, &t).on_click(cx.listener(|v, _, _, cx| {
                                        v.keep_taskbar = !v.keep_taskbar;
                                        cx.notify();
                                    })),
                                    &t,
                                ))
                            })
                            .when(!WIN, |d| d.child(muted(tr("Windows that draw their own title bar (client-side decorations) have no KWin border to remove."), &t)))
                    })
                    .child(table)
                    .when(self.mode == WinMode::Inspect, |d| {
                        d.child(div().flex().child(icon_text_button("copy-all", "copy", tr("Copy All"), ButtonKind::Normal, &t).on_click(move |_, _, cx| {
                            let s = all.clone();
                            cx.background_spawn(async move { crate::trail::failed("cannot copy the text", captare_capture::clipboard::set_text(s)) }).detach();
                        })))
                    })).into_any_element()
            }
        };
        window_root(&t)
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap_2()
                    .px_3()
                    .py_2()
                    .border_b_1()
                    .border_color(t.border)
                    .child(icon_text_button("refresh", "redo", tr("Refresh"), ButtonKind::Normal, &t).on_click(cx.listener(|v, _, _, cx| v.refresh(cx))))
                    .child(div().flex_1())
                    .when(!kde && cfg!(target_os = "linux") && self.mode == WinMode::Inspect, |d| d.child(muted(tr("KWin details are only available on KDE Plasma"), &t))),
            )
            .child(div().flex_1().min_h_0().flex().child(crate::ui::scroll::scrolls("win-bar", self.list(&t, cx))).child(detail))
            .children(status_bar(&self.status, self.busy, &t))
    }
}

// ---------------------------------------------------------------------------------------
// Mouse highlighter.

#[derive(Clone, Copy, PartialEq, Eq)]
enum Fx {
    Click,
    Track,
}

impl Fx {
    fn name(self) -> &'static str {
        match self {
            Fx::Click => "mouseclick",
            Fx::Track => "trackmouse",
        }
    }
    fn shortcut(self) -> &'static str {
        match self {
            Fx::Click => "ToggleMouseClick",
            Fx::Track => "TrackMouse",
        }
    }
    fn label(self) -> &'static str {
        match self {
            Fx::Click => tr("Click Animation"),
            Fx::Track => tr("Track Mouse"),
        }
    }
}

pub(super) struct MouseHighlighter {
    state: [Option<bool>; 2],
    status: String,
    busy: bool,
}

pub(super) fn open_mouse_highlighter(cx: &mut App) {
    let opts = if WIN { window_options(tr("Mouse Highlighter"), 560.0, 640.0, (460.0, 360.0), cx) } else { window_options(tr("Mouse Highlighter"), 460.0, 340.0, (380.0, 280.0), cx) };
    let res = crate::ui::window::open(cx, opts, |_, cx| {
        cx.new(|cx| {
            let mut v = MouseHighlighter { state: [None, None], status: String::new(), busy: false };
            if is_kde() {
                v.read_state(cx);
                // Debug builds only: switch the click effect on and back off again.
                #[cfg(debug_assertions)]
                if crate::debug_hooks::flag(crate::debug_hooks::MOUSE_TOGGLE) {
                    cx.spawn(async move |this, cx| {
                        for delay in [500u64, 3500] {
                            cx.background_executor().timer(std::time::Duration::from_millis(delay)).await;
                            let _ = this.update(cx, |v, cx| v.toggle(Fx::Click, cx));
                        }
                    })
                    .detach();
                }
            }
            v
        })
    });
    if let Err(e) = res {
        log::error!("cannot open mouse highlighter: {e:#}");
    }
}

impl MouseHighlighter {
    fn read_state(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let r = cx.background_spawn(async move { [dbus::effect_loaded(Fx::Click.name()), dbus::effect_loaded(Fx::Track.name())] }).await;
            let _ = this.update(cx, |v, cx| {
                let [a, b] = r;
                if let Err(e) = &a {
                    crate::trail::error("mouse highlighter: cannot reach KWin", e);
                    v.status = trf!("Cannot reach KWin: {error}", error = format!("{e:#}"));
                }
                v.state = [a.ok(), b.ok()];
                cx.notify();
            });
        })
        .detach();
    }

    fn toggle(&mut self, fx: Fx, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let i = fx as usize;
        let on = !self.state[i].unwrap_or(false);
        self.busy = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let r = cx.background_spawn(async move { dbus::set_effect(fx.name(), on, Some(fx.shortcut())) }).await;
            // Closed meanwhile: there is no status line left to say a failure in.
            let Some(v) = this.upgrade() else {
                if let Err(e) = r {
                    cx.update(|cx| crate::pipeline::error(tr("Mouse Highlighter"), &e, cx));
                }
                return;
            };
            v.update(cx, |v, cx| {
                v.busy = false;
                match r {
                    Ok(now) => {
                        v.state[i] = Some(now);
                        v.status = if now { trf!("{effect} on", effect = fx.label()) } else { trf!("{effect} off", effect = fx.label()) };
                    }
                    Err(e) => {
                        crate::trail::error("cannot switch the mouse highlighter", &e);
                        v.status = trf!("Failed: {error}", error = format!("{e:#}"))
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
}

impl Render for MouseHighlighter {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let root = self.render_root(window, cx);
        crate::ui::csd::frame(root, window, cx)
    }
}

impl MouseHighlighter {
    fn render_root(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement + gpui::Styled + use<> {
        let t = Theme::get(cx).clone();
        if WIN {
            let body = div().id("mouse-marks").flex_1().min_h_0().p_4().flex().flex_col().gap_3().child(self.own(&t, cx));
            return window_root(&t).child(crate::ui::scroll::scrolls("mouse-bar", body)).children(status_bar(&self.status, self.busy, &t));
        }
        let body = if !is_kde() {
            card(Some(tr("KWin Only")), &t).child(muted(tr("The mouse highlighter uses KWin's built-in effects and is only available on KDE Plasma."), &t))
        } else {
            let row_for = |fx: Fx, desc: &'static str, cx: &mut Context<Self>| {
                let on = self.state[fx as usize].unwrap_or(false);
                row(fx.label(), Some(desc), switch(ElementId::Name(format!("fx-{}", fx.name()).into()), on, &t).on_click(cx.listener(move |v, _, _, cx| v.toggle(fx, cx))), &t)
            };
            card(Some(tr("KWin Effects")), &t)
                .child(row_for(Fx::Click, tr("Rings at the cursor on every mouse click"), cx))
                .child(row_for(Fx::Track, tr("Highlight the pointer position (also Meta+Ctrl)"), cx))
                .child(muted(tr("Effects are enabled for this session only; System Settings › Desktop Effects is not changed."), &t))
        };
        window_root(&t).child(div().flex_1().p_4().child(body)).children(status_bar(&self.status, self.busy, &t))
    }
}

/// Colors to choose from.
const MARKS: [[u8; 3]; 8] = [[54, 169, 225], [89, 184, 106], [242, 193, 78], [235, 87, 87], [242, 153, 74], [155, 81, 224], [255, 255, 255], [40, 40, 40]];

fn marks(c: &captare_core::config::MouseHighlighter) -> captare_capture::MouseMarks {
    captare_capture::MouseMarks {
        rings: c.rings,
        buttons: [0, 1, 2].map(|i| c.buttons[i].then_some(c.colors[i])),
        spot: c.spot.then_some(c.spot_color),
        size: c.size.clamp(10, 300),
        millis: c.millis.clamp(100, 5000),
    }
}

/// On for this recording only (it wasn't on already).
static FOR_RECORDING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Turn the highlighter on with a recording when that is set, and off again after it.
pub fn mark_mouse_while_recording(on: bool, cx: &App) {
    use std::sync::atomic::Ordering::SeqCst;
    let c = &AppState::config(cx).mouse_highlighter;
    let r = if on && WIN && c.while_recording && !captare_capture::marking_mouse() {
        FOR_RECORDING.store(true, SeqCst);
        captare_capture::mark_mouse(Some(marks(c)))
    } else if !on && FOR_RECORDING.swap(false, SeqCst) {
        captare_capture::mark_mouse(None)
    } else {
        return;
    };
    crate::trail::failed("cannot switch the mouse highlighter", r);
}

impl MouseHighlighter {
    fn set_own(&mut self, on: bool, cx: &mut Context<Self>) {
        FOR_RECORDING.store(false, std::sync::atomic::Ordering::SeqCst);
        let m = marks(&AppState::config(cx).mouse_highlighter);
        self.status = match captare_capture::mark_mouse(on.then_some(m)) {
            Ok(()) => String::new(),
            Err(e) => {
                crate::trail::error("cannot switch the mouse highlighter", &e);
                trf!("Failed: {error}", error = format!("{e:#}"))
            }
        };
        cx.notify();
    }

    fn edit(&mut self, f: impl FnOnce(&mut captare_core::config::MouseHighlighter), cx: &mut Context<Self>) {
        f(&mut AppState::get_mut(cx).config.mouse_highlighter);
        crate::ui::main_window::save_soon(cx);
        if captare_capture::marking_mouse() {
            crate::trail::failed("cannot change the mouse highlighter", captare_capture::mark_mouse(Some(marks(&AppState::config(cx).mouse_highlighter))));
        }
        cx.notify();
    }

    /// A row of colors, and the switch that shows this mark; 3: the spot.
    fn mark_row(&self, i: usize, title: &'static str, on: bool, now: [u8; 3], t: &Theme, cx: &mut Context<Self>) -> gpui::Div {
        let colors = div().flex().gap_1().children(MARKS.into_iter().enumerate().map(|(n, c)| {
            let rgba = gpui::rgb(u32::from_be_bytes([0, c[0], c[1], c[2]]));
            color_swatch(ElementId::Name(format!("mark-{i}-{n}").into()), rgba, 18.0, c == now, if c == now { t.accent } else { t.border })
                .cursor_pointer()
                .on_click(cx.listener(move |v, _, _, cx| v.edit(|m| if i < 3 { m.colors[i] = c } else { m.spot_color = c }, cx)))
        }));
        let toggle = switch(ElementId::Name(format!("mark-{i}").into()), on, t).on_click(cx.listener(move |v, _, _, cx| v.edit(|m| if i < 3 { m.buttons[i] = !on } else { m.spot = !on }, cx)));
        row(title, None, div().flex().items_center().gap_3().when(on, |d| d.child(colors)).child(toggle), t)
    }

    /// The settings of Captare's own highlighter.
    fn own(&mut self, t: &Theme, cx: &mut Context<Self>) -> gpui::Div {
        let c = AppState::config(cx).mouse_highlighter.clone();
        let on = captare_capture::marking_mouse();
        let me = cx.entity();
        let style = segmented("mark-style", &[(true, tr("Rings")), (false, tr("Dots"))], &c.rings, move |v, cx| me.update(cx, |m, cx| m.edit(|s| s.rings = v, cx)), t);
        let size = stepper("mark-size", format!("{} px", c.size), 60.0, false, t, cx, |v: &mut Self, dir, shift, cx| {
            v.edit(|m| m.size = (m.size as i64 + dir * if shift { 50 } else { 10 }).clamp(10, 300) as u32, cx)
        });
        let time = stepper("mark-time", format!("{:.1} s", c.millis as f32 / 1000.0), 60.0, false, t, cx, |v: &mut Self, dir, shift, cx| {
            v.edit(|m| m.millis = (m.millis as i64 + dir * if shift { 1000 } else { 100 }).clamp(100, 5000) as u32, cx)
        });
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                card(None, t)
                    .child(row(tr("Highlight the Mouse"), Some(tr("Everywhere, until you turn it off or quit Captare. Screenshots and recordings show it")), switch("marks-on", on, t).on_click(cx.listener(move |v, _, _, cx| v.set_own(!on, cx))), t))
                    .child(row(
                        tr("On While Recording"),
                        Some(tr("Turns on with every screen recording, and off after it")),
                        switch("marks-rec", c.while_recording, t).on_click(cx.listener(|v, _, _, cx| v.edit(|m| m.while_recording = !m.while_recording, cx))),
                        t,
                    )),
            )
            .child(
                card(Some(tr("Clicks")), t)
                    .child(row(tr("Style"), None, style, t))
                    .child(self.mark_row(0, tr("Left Button"), c.buttons[0], c.colors[0], t, cx))
                    .child(self.mark_row(1, tr("Right Button"), c.buttons[1], c.colors[1], t, cx))
                    .child(self.mark_row(2, tr("Middle Button"), c.buttons[2], c.colors[2], t, cx))
                    .child(row(tr("Stays For"), None, time, t)),
            )
            .child(card(Some(tr("Pointer")), t).child(self.mark_row(3, tr("Spot Under the Pointer"), c.spot, c.spot_color, t, cx)).child(row(tr("Size"), None, size, t)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toggle_script_escapes_ids() {
        let s = toggle_script("{abc\"); evil(); (\"}", "border").unwrap();
        assert!(s.contains(r#"var id = "{abc\"); evil(); (\"}""#), "{s}");
        assert!(s.contains(r#"what = "border""#));
        let w: KwinWindow = serde_json::from_str(r#"{"id":"x","resourceClass":"org.kde.dolphin","noBorder":true}"#).unwrap();
        assert_eq!(w.resource_class, "org.kde.dolphin");
        assert!(w.no_border && !w.keep_above);
    }
}
