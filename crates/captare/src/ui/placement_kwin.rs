//! Windows back in their place on KDE Plasma's Wayland session. Wayland programs can't
//! place their own windows or ask where they are, but KWin can do both: a small script
//! stays loaded in it while Captare runs. It asks Captare over D-Bus where a new window of
//! this process goes, and says where one was left. It does nothing between those moments.

use std::sync::Mutex;
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow, bail};
use gpui::{Bounds, Pixels, point, px, size};
use serde::{Deserialize, Serialize};
use zbus::blocking::Connection;

const PATH: &str = "/io/github/captare/Windows";
const KWIN: Option<&str> = Some("org.kde.KWin");
const SCRIPTING: Option<&str> = Some("org.kde.kwin.Scripting");

/// `@PID@`, `@SERVICE@` and `@PATH@` are filled in. Works with Plasma 6 and 5.27.
const SCRIPT: &str = r#"
(function () {
  var pid = @PID@;
  function call(method, w, answer) {
    var what = JSON.stringify(describe(w));
    if (answer) callDBus("@SERVICE@", "@PATH@", "io.github.captare.Windows", method, what, answer);
    else callDBus("@SERVICE@", "@PATH@", "io.github.captare.Windows", method, what);
  }
  function area(r) { return { x: r.x, y: r.y, w: r.width, h: r.height }; }
  function screens() {
    var out = [];
    if (workspace.screens) for (var i = 0; i < workspace.screens.length; i++) out.push(area(workspace.screens[i].geometry));
    else for (var n = 0; n < workspace.numScreens; n++) out.push(area(workspace.clientArea(KWin.ScreenArea, n, workspace.currentDesktop)));
    return out;
  }
  function maximized(w) {
    var a = workspace.clientArea(KWin.MaximizeArea, w), g = w.frameGeometry;
    return Math.abs(a.x - g.x) < 2 && Math.abs(a.y - g.y) < 2 && Math.abs(a.width - g.width) < 2 && Math.abs(a.height - g.height) < 2;
  }
  function describe(w) {
    var inner = w.clientGeometry || w.frameGeometry;
    return { title: String(w.caption || ""), frame: area(w.frameGeometry), inner: area(inner), filled: !!w.fullScreen || maximized(w), screens: screens() };
  }
  function place(w, to) {
    if (!to || w.deleted === true) return;
    var g = w.frameGeometry;
    if (!w.fullScreen && !maximized(w)) {
      w.frameGeometry = { x: to.x, y: to.y, width: g.width, height: g.height };
      return;
    }
    // Maximized or full screen: on the monitor it was left on.
    var all = workspace.screens || [];
    for (var i = 0; i < all.length; i++) {
      var s = all[i].geometry, cx = to.x + g.width / 4, cy = to.y + 20;
      if (cx >= s.x && cx < s.x + s.width && cy >= s.y && cy < s.y + s.height) {
        if (w.output !== all[i]) workspace.sendClientToScreen(w, all[i]);
        return;
      }
    }
  }
  function added(w) {
    if (!w || w.pid !== pid || !(w.normalWindow || w.dialog)) return;
    call("Place", w, function (answer) {
      var to = null;
      try { to = JSON.parse(answer); } catch (e) {}
      place(w, to);
      var left = function () { if (!w.move && !w.resize) call("Left", w); };
      var done = w.interactiveMoveResizeFinished || w.clientFinishUserMovedResized;
      if (done) done.connect(left);
      w.frameGeometryChanged.connect(left);
    });
  }
  (workspace.windowAdded || workspace.clientAdded).connect(added);
  var open = workspace.windowList ? workspace.windowList() : workspace.clientList();
  for (var i = 0; i < open.length; i++) added(open[i]);
})();
"#;

#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
struct Area {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}

impl Area {
    fn bounds(self) -> Bounds<Pixels> {
        Bounds::new(point(px(self.x), px(self.y)), size(px(self.w), px(self.h)))
    }
}

/// What the script says about a window.
#[derive(Debug, Deserialize)]
struct Seen {
    title: String,
    /// With the title bar KWin draws.
    frame: Area,
    /// Without it: the size Captare knows the window by.
    inner: Area,
    /// Maximized or full screen.
    filled: bool,
    screens: Vec<Area>,
}

impl Seen {
    fn parse(json: &str) -> Option<Seen> {
        if json.len() > 64 << 10 {
            return None;
        }
        serde_json::from_str(json).inspect_err(|e| log::debug!("KWin's window report makes no sense: {e}")).ok()
    }

    /// KWin numbers windows of the same title: "History - Captare <2>".
    fn title(&self) -> &str {
        match self.title.strip_suffix('>').and_then(|t| t.rsplit_once(" <")) {
            Some((t, n)) if !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) => t,
            _ => &self.title,
        }
    }

    fn screens(&self) -> Vec<Bounds<Pixels>> {
        self.screens.iter().map(|s| s.bounds()).collect()
    }
}

#[derive(Debug, PartialEq, Serialize)]
struct Place {
    x: f32,
    y: f32,
}

/// The answer to the script: the place as JSON, or "" to leave the window where it is.
fn place(json: &str) -> String {
    let Some(seen) = Seen::parse(json) else { return String::new() };
    let to = super::placement::place_for(seen.title(), seen.frame.bounds().size, &seen.screens());
    log::debug!("KWin asks where \"{}\" goes: {to:?}", seen.title());
    to.and_then(|p| serde_json::to_string(&Place { x: f32::from(p.x), y: f32::from(p.y) }).ok()).unwrap_or_default()
}

fn left(json: &str) {
    if let Some(seen) = Seen::parse(json) {
        super::placement::left_at(seen.title(), seen.frame.bounds(), seen.inner.bounds().size, seen.filled, &seen.screens());
    }
}

struct Windows;

#[zbus::interface(name = "io.github.captare.Windows")]
impl Windows {
    fn place(&self, window: &str) -> String {
        place(window)
    }

    fn left(&self, window: &str) {
        left(window);
    }
}

/// The connection the script talks to, and the script's name in KWin.
static LOADED: Mutex<Option<(Connection, String)>> = Mutex::new(None);

/// Load the script, in a Plasma Wayland session (elsewhere nothing happens). Blocks for
/// some milliseconds: called in the background as Captare starts.
pub fn load() {
    if captare_capture::session_kind() != captare_capture::SessionKind::Wayland || captare_capture::desktop() != captare_capture::Desktop::Kde {
        return;
    }
    match try_load() {
        Ok(()) => log::debug!("KWin puts windows back where they were left"),
        Err(e) => log::warn!("KWin can't put windows back where they were left: {e:#}"),
    }
}

fn try_load() -> Result<()> {
    let mut loaded = LOADED.lock().unwrap_or_else(|e| e.into_inner());
    if loaded.is_some() {
        return Ok(());
    }
    let conn = Connection::session()?;
    let service = conn.unique_name().ok_or_else(|| anyhow!("no unique bus name"))?.to_string();
    conn.object_server().at(PATH, Windows).context("registering the D-Bus receiver")?;
    let pid = std::process::id();
    let dir = captare_core::paths::runtime_dir();
    captare_core::fsutil::ensure_private_dir(&dir)?;
    let file = dir.join(format!("kwin-places-{pid}.js"));
    let body = SCRIPT.replace("@PID@", &pid.to_string()).replace("@SERVICE@", &service).replace("@PATH@", PATH);
    captare_core::fsutil::atomic_write(&file, body.as_bytes(), 0o600)?;
    let name = format!("captare-places-{pid}");
    let run = || -> Result<()> {
        let reply = conn.call_method(KWIN, "/Scripting", SCRIPTING, "loadScript", &(file.to_string_lossy().as_ref(), name.as_str()))?;
        let id: i32 = reply.body().deserialize()?;
        if id < 0 {
            bail!("KWin refused to load the script");
        }
        // Plasma 6 uses /Scripting/Script<id>; Plasma 5 used /<id>.
        if conn.call_method(KWIN, format!("/Scripting/Script{id}").as_str(), Some("org.kde.kwin.Script"), "run", &()).is_err() {
            conn.call_method(KWIN, format!("/{id}").as_str(), Some("org.kde.kwin.Script"), "run", &())?;
        }
        Ok(())
    };
    let result = run();
    // KWin has read it by the time `run` returns.
    let _ = std::fs::remove_file(&file);
    result?;
    *loaded = Some((conn, name));
    Ok(())
}

/// Take the script out of KWin (quitting). Never holds the quit up for long.
pub fn unload() {
    let Some((conn, name)) = LOADED.lock().unwrap_or_else(|e| e.into_inner()).take() else { return };
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = conn.call_method(KWIN, "/Scripting", SCRIPTING, "unloadScript", &(name.as_str(),));
        let _ = tx.send(());
    });
    let _ = rx.recv_timeout(Duration::from_millis(300));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seen(title: &str) -> Seen {
        let a = r#"{"x":0,"y":0,"w":10,"h":10}"#;
        Seen::parse(&format!(r#"{{"title":{title:?},"frame":{a},"inner":{a},"filled":false,"screens":[{a}]}}"#)).unwrap()
    }

    #[test]
    fn kwins_numbers_are_not_part_of_the_title() {
        for (title, want) in [("Captare", "Captare"), ("History - Captare <2>", "History - Captare"), ("a <b>", "a <b>"), ("a <>", "a <>"), ("<3>", "<3>")] {
            assert_eq!(seen(title).title(), want);
        }
    }

    #[test]
    fn nonsense_gets_no_answer() {
        assert_eq!(place("not json"), "");
        assert_eq!(place("{}"), "");
        left("[]");
    }
}
