//! Window lists from compositor IPC sockets where Wayland itself offers no way to
//! enumerate windows with their positions: Hyprland, sway, niri and Wayfire.
//!
//! The sockets are spoken to directly (no `hyprctl` / `swaymsg` / `niri msg` processes),
//! every read and write has a timeout and replies are size-limited. Parsing is split out
//! into pure functions that are unit-tested against recorded replies.

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use captare_core::Rect;
use serde_json::Value;

use crate::WindowInfo;

const MAX_REPLY: usize = 32 << 20;
const IO_TIMEOUT: Duration = Duration::from_secs(2);

fn connect(path: &Path, what: &str) -> Result<UnixStream> {
    let s = UnixStream::connect(path).with_context(|| format!("connecting to the {what} IPC socket {}", path.display()))?;
    s.set_read_timeout(Some(IO_TIMEOUT))?;
    s.set_write_timeout(Some(IO_TIMEOUT))?;
    Ok(s)
}

/// A socket path from an environment variable: absolute, no `..`.
fn env_socket(var: &str) -> Option<PathBuf> {
    let p = PathBuf::from(std::env::var_os(var)?);
    (p.is_absolute() && !p.components().any(|c| matches!(c, std::path::Component::ParentDir))).then_some(p)
}

fn as_i32(v: &Value) -> Option<i32> {
    v.as_f64().map(|f| f.round() as i32)
}

fn note_reply(what: &str, request: &str, bytes: usize, started: std::time::Instant) {
    log::debug!("{what} IPC: {request} gave {bytes} bytes ({} ms)", started.elapsed().as_millis());
}

// ---------------------------------------------------------------- Hyprland

fn hyprland_socket() -> Option<PathBuf> {
    let sig = std::env::var("HYPRLAND_INSTANCE_SIGNATURE").ok()?;
    if sig.is_empty() || sig.contains('/') || sig.contains("..") {
        return None;
    }
    // Hyprland ≥ 0.40 uses $XDG_RUNTIME_DIR/hypr, older versions /tmp/hypr.
    let mut dirs = Vec::new();
    if let Some(rt) = std::env::var_os("XDG_RUNTIME_DIR") {
        dirs.push(PathBuf::from(rt).join("hypr"));
    }
    dirs.push(PathBuf::from("/tmp/hypr"));
    dirs.into_iter().map(|d| d.join(&sig).join(".socket.sock")).find(|p| p.exists())
}

fn hyprland_request(cmd: &str) -> Result<Value> {
    let t = std::time::Instant::now();
    let sock = hyprland_socket().ok_or_else(|| anyhow!("Hyprland IPC socket not found"))?;
    let mut s = connect(&sock, "Hyprland")?;
    s.write_all(cmd.as_bytes())?;
    let mut buf = Vec::new();
    s.take(MAX_REPLY as u64).read_to_end(&mut buf)?;
    note_reply("Hyprland", cmd, buf.len(), t);
    serde_json::from_slice(&buf).with_context(|| format!("parsing Hyprland's reply to {cmd}"))
}

pub(crate) fn hyprland_windows() -> Result<Vec<WindowInfo>> {
    let monitors = hyprland_request("j/monitors")?;
    let clients = hyprland_request("j/clients")?;
    parse_hyprland(&monitors, &clients)
}

pub(crate) fn hyprland_cursor() -> Option<(i32, i32)> {
    let v = hyprland_request("j/cursorpos").ok()?;
    Some((as_i32(&v["x"])?, as_i32(&v["y"])?))
}

/// `hyprctl -j monitors` + `hyprctl -j clients` → windows on visible workspaces, topmost
/// first (fullscreen, then floating, then tiled; most recently focused first in each).
pub(crate) fn parse_hyprland(monitors: &Value, clients: &Value) -> Result<Vec<WindowInfo>> {
    let mut visible_ws: Vec<i64> = Vec::new();
    for m in monitors.as_array().map(Vec::as_slice).unwrap_or_default() {
        visible_ws.extend(m["activeWorkspace"]["id"].as_i64());
        // An open special workspace ("scratchpad") is shown on top of the monitor.
        visible_ws.extend(m["specialWorkspace"]["id"].as_i64().filter(|id| *id != 0));
    }
    let clients = clients.as_array().ok_or_else(|| anyhow!("unexpected Hyprland clients reply"))?;
    let mut list: Vec<((u8, i64), WindowInfo)> = clients
        .iter()
        .filter(|c| c["mapped"].as_bool().unwrap_or(true) && !c["hidden"].as_bool().unwrap_or(false))
        .filter(|c| c["workspace"]["id"].as_i64().is_some_and(|id| visible_ws.is_empty() || visible_ws.contains(&id)))
        .filter_map(|c| {
            let at = c["at"].as_array()?;
            let size = c["size"].as_array()?;
            let focus = c["focusHistoryID"].as_i64().unwrap_or(i64::MAX);
            // `fullscreen` is a bool in old releases and a mode number (0 = none) in new ones.
            let fullscreen = c["fullscreen"].as_bool().unwrap_or(false) || c["fullscreen"].as_i64().is_some_and(|m| m > 0);
            let layer = if fullscreen {
                0
            } else if c["floating"].as_bool().unwrap_or(false) {
                1
            } else {
                2
            };
            Some((
                (layer, focus),
                WindowInfo {
                    id: c["address"].as_str().unwrap_or_default().to_string(),
                    title: c["title"].as_str().unwrap_or_default().to_string(),
                    app_id: c["class"].as_str().filter(|s| !s.is_empty()).or(c["initialClass"].as_str()).unwrap_or_default().to_string(),
                    logical: Rect::new(as_i32(at.first()?)?, as_i32(at.get(1)?)?, as_i32(size.first()?)?, as_i32(size.get(1)?)?),
                    pid: c["pid"].as_i64().and_then(|p| u32::try_from(p).ok()),
                    active: focus == 0,
                    part: false,
                },
            ))
        })
        .collect();
    list.sort_by_key(|(k, _)| *k);
    Ok(list.into_iter().map(|(_, w)| w).collect())
}

// ---------------------------------------------------------------- sway (i3 IPC)

pub(crate) fn sway_windows() -> Result<Vec<WindowInfo>> {
    let t = std::time::Instant::now();
    let sock = env_socket("SWAYSOCK").ok_or_else(|| anyhow!("SWAYSOCK is not set"))?;
    let mut s = connect(&sock, "sway")?;
    let mut msg = b"i3-ipc".to_vec();
    msg.extend_from_slice(&0u32.to_le_bytes());
    msg.extend_from_slice(&4u32.to_le_bytes()); // GET_TREE
    s.write_all(&msg)?;
    let mut header = [0u8; 14];
    s.read_exact(&mut header)?;
    if &header[..6] != b"i3-ipc" {
        bail!("bad sway IPC reply");
    }
    let len = u32::from_le_bytes([header[6], header[7], header[8], header[9]]) as usize;
    if len > MAX_REPLY {
        bail!("sway IPC reply too large");
    }
    let mut body = vec![0u8; len];
    s.read_exact(&mut body)?;
    note_reply("sway", "GET_TREE", len, t);
    let tree: Value = serde_json::from_slice(&body).context("parsing the sway tree")?;
    Ok(parse_sway_tree(&tree))
}

/// `swaymsg -t get_tree` → visible windows, topmost first.
pub(crate) fn parse_sway_tree(tree: &Value) -> Vec<WindowInfo> {
    let mut out = Vec::new();
    walk_sway(tree, &mut out);
    out
}

fn walk_sway(node: &Value, out: &mut Vec<WindowInfo>) {
    // The scratchpad workspace is never on screen.
    if node["type"] == "workspace" && node["name"] == "__i3_scratch" {
        return;
    }
    // Floating nodes are stacked above tiled ones: visit them first, last-added on top.
    if let Some(f) = node["floating_nodes"].as_array() {
        for n in f.iter().rev() {
            walk_sway(n, out);
        }
    }
    if let Some(ns) = node["nodes"].as_array() {
        for n in ns {
            walk_sway(n, out);
        }
    }
    let is_window = node["pid"].is_number() && (node["type"] == "con" || node["type"] == "floating_con");
    if is_window && node["visible"].as_bool().unwrap_or(false) {
        let r = &node["rect"];
        let app = node["app_id"].as_str().filter(|s| !s.is_empty()).or_else(|| node["window_properties"]["class"].as_str()).unwrap_or_default();
        out.push(WindowInfo {
            id: node["id"].to_string(),
            title: node["name"].as_str().unwrap_or_default().to_string(),
            app_id: app.to_string(),
            logical: Rect::new(as_i32(&r["x"]).unwrap_or(0), as_i32(&r["y"]).unwrap_or(0), as_i32(&r["width"]).unwrap_or(0), as_i32(&r["height"]).unwrap_or(0)),
            pid: node["pid"].as_u64().and_then(|p| u32::try_from(p).ok()),
            active: node["focused"].as_bool().unwrap_or(false),
            part: false,
        });
    }
}

// ---------------------------------------------------------------- niri

/// One niri IPC request (`"Windows"`, `"Workspaces"`, …) → the `Ok` payload.
fn niri_request(request: &str) -> Result<Value> {
    let t = std::time::Instant::now();
    let sock = env_socket("NIRI_SOCKET").ok_or_else(|| anyhow!("NIRI_SOCKET is not set"))?;
    let mut s = connect(&sock, "niri")?;
    s.write_all(format!("\"{request}\"\n").as_bytes())?;
    let _ = s.shutdown(std::net::Shutdown::Write);
    let mut line = String::new();
    BufReader::new(s.take(MAX_REPLY as u64)).read_line(&mut line)?;
    note_reply("niri", request, line.len(), t);
    let v: Value = serde_json::from_str(&line).with_context(|| format!("parsing niri's reply to {request}"))?;
    niri_ok(v, request)
}

fn niri_ok(v: Value, request: &str) -> Result<Value> {
    if let Some(e) = v.get("Err") {
        bail!("niri: {}", e.as_str().unwrap_or("error"));
    }
    v.get("Ok").and_then(|o| o.get(request)).cloned().ok_or_else(|| anyhow!("unexpected niri reply to {request}"))
}

pub(crate) fn niri_windows() -> Result<Vec<WindowInfo>> {
    let windows = niri_request("Windows")?;
    let workspaces = niri_request("Workspaces")?;
    let outputs = niri_request("Outputs")?;
    Ok(parse_niri(&windows, &workspaces, &outputs))
}

pub(crate) fn niri_focused_window() -> Result<Option<WindowInfo>> {
    // The full list gives the focused window its rectangle where niri reports one.
    let all = niri_windows()?;
    Ok(all.into_iter().find(|w| w.active))
}

/// niri `Windows` + `Workspaces` + `Outputs` replies → windows (focused first, then
/// floating, then tiled). niri only reports where a window is through
/// `layout.tile_pos_in_workspace_view` (niri ≥ 25.05) and only for windows on an active
/// workspace that are laid out on screen; other windows get an empty rectangle.
pub(crate) fn parse_niri(windows: &Value, workspaces: &Value, outputs: &Value) -> Vec<WindowInfo> {
    let active_ws: Vec<(i64, String)> = workspaces
        .as_array()
        .map(|a| a.iter().filter(|w| w["is_active"].as_bool().unwrap_or(false)).filter_map(|w| Some((w["id"].as_i64()?, w["output"].as_str()?.to_string()))).collect())
        .unwrap_or_default();
    let output_origin = |name: &str| -> Option<(f64, f64)> {
        let o = outputs.get(name)?;
        let l = &o["logical"];
        Some((l["x"].as_f64()?, l["y"].as_f64()?))
    };
    let pair = |v: &Value| -> Option<(f64, f64)> { Some((v.get(0)?.as_f64()?, v.get(1)?.as_f64()?)) };
    let mut list: Vec<((u8, u8), WindowInfo)> = windows
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default()
        .iter()
        .map(|w| {
            let focused = w["is_focused"].as_bool().unwrap_or(false);
            let floating = w["is_floating"].as_bool().unwrap_or(false);
            let ws = w["workspace_id"].as_i64();
            let layout = &w["layout"];
            let rect = ws
                .and_then(|id| active_ws.iter().find(|(wid, _)| *wid == id))
                .and_then(|(_, out)| output_origin(out))
                .and_then(|(ox, oy)| {
                    let (tx, ty) = pair(&layout["tile_pos_in_workspace_view"])?;
                    let (dx, dy) = pair(&layout["window_offset_in_tile"]).unwrap_or((0.0, 0.0));
                    let (w, h) = pair(&layout["window_size"])?;
                    Some(Rect::new((ox + tx + dx).round() as i32, (oy + ty + dy).round() as i32, w.round() as i32, h.round() as i32))
                })
                .unwrap_or_default();
            (
                (!focused as u8, !floating as u8),
                WindowInfo {
                    id: w["id"].to_string(),
                    title: w["title"].as_str().unwrap_or_default().to_string(),
                    app_id: w["app_id"].as_str().unwrap_or_default().to_string(),
                    logical: rect,
                    pid: w["pid"].as_i64().and_then(|p| u32::try_from(p).ok()),
                    active: focused,
                    part: false,
                },
            )
        })
        .collect();
    list.sort_by_key(|(k, _)| *k);
    list.into_iter().map(|(_, w)| w).collect()
}

// ---------------------------------------------------------------- Wayfire

/// One Wayfire `ipc` plugin request (length-prefixed JSON both ways).
fn wayfire_request(method: &str) -> Result<Value> {
    let t = std::time::Instant::now();
    let sock = env_socket("WAYFIRE_SOCKET").ok_or_else(|| anyhow!("WAYFIRE_SOCKET is not set (enable Wayfire's ipc plugin)"))?;
    let mut s = connect(&sock, "Wayfire")?;
    let body = serde_json::to_vec(&serde_json::json!({ "method": method, "data": {} }))?;
    s.write_all(&(body.len() as u32).to_le_bytes())?;
    s.write_all(&body)?;
    let mut len = [0u8; 4];
    s.read_exact(&mut len)?;
    let len = u32::from_le_bytes(len) as usize;
    if len > MAX_REPLY {
        bail!("Wayfire IPC reply too large");
    }
    let mut buf = vec![0u8; len];
    s.read_exact(&mut buf)?;
    note_reply("Wayfire", method, len, t);
    let v: Value = serde_json::from_slice(&buf).with_context(|| format!("parsing Wayfire's reply to {method}"))?;
    if v.get("result").and_then(Value::as_str) == Some("error") || v.get("error").is_some() {
        bail!("Wayfire {method}: {}", v.get("error").and_then(Value::as_str).unwrap_or("error (is the window-rules plugin enabled?)"));
    }
    Ok(v)
}

pub(crate) fn wayfire_windows() -> Result<Vec<WindowInfo>> {
    let views = wayfire_request("window-rules/list-views")?;
    let outputs = wayfire_request("window-rules/list-outputs").unwrap_or_else(|e| {
        log::warn!("window positions may be off, Wayfire did not list its outputs: {e:#}");
        Value::Null
    });
    Ok(parse_wayfire(&views, &outputs))
}

/// Wayfire `window-rules/list-views` (+ `list-outputs`) → mapped toplevels on the visible
/// workspace of their output, topmost first (Wayfire lists them bottom to top within
/// each layer; the focused one first).
pub(crate) fn parse_wayfire(views: &Value, outputs: &Value) -> Vec<WindowInfo> {
    let outs: Vec<(i64, String, Rect)> = outputs
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default()
        .iter()
        .filter_map(|o| Some((o["id"].as_i64().unwrap_or(-1), o["name"].as_str().unwrap_or_default().to_string(), json_rect(&o["geometry"])?)))
        .collect();
    let views = views.as_array().map(Vec::as_slice).unwrap_or_default();
    let mut list: Vec<WindowInfo> = Vec::new();
    for v in views.iter().rev() {
        let toplevel = v["role"].as_str().or(v["type"].as_str()) == Some("toplevel");
        if !toplevel || !v["mapped"].as_bool().unwrap_or(true) || v["minimized"].as_bool().unwrap_or(false) {
            continue;
        }
        let Some(g) = json_rect(&v["geometry"]) else { continue };
        let out = outs
            .iter()
            .find(|(id, name, _)| v["output-id"].as_i64() == Some(*id) || v["output-name"].as_str() == Some(name.as_str()) || v["output"].as_str() == Some(name.as_str()));
        // View geometry is relative to its output; views on other workspaces lie outside it.
        let rect = match out {
            Some((_, _, o)) => {
                let local = Rect::new(0, 0, o.w, o.h);
                if g.intersect(&local).is_none() {
                    continue;
                }
                Rect::new(o.x + g.x, o.y + g.y, g.w, g.h)
            }
            None => g,
        };
        list.push(WindowInfo {
            id: v["id"].to_string(),
            title: v["title"].as_str().unwrap_or_default().to_string(),
            app_id: v["app-id"].as_str().unwrap_or_default().to_string(),
            logical: rect,
            pid: v["pid"].as_i64().and_then(|p| u32::try_from(p).ok()),
            active: v["activated"].as_bool().unwrap_or(false) || v["focused"].as_bool().unwrap_or(false),
            part: false,
        });
    }
    if let Some(i) = list.iter().position(|w| w.active) {
        let w = list.remove(i);
        list.insert(0, w);
    }
    list
}

fn json_rect(v: &Value) -> Option<Rect> {
    Some(Rect::new(as_i32(&v["x"])?, as_i32(&v["y"])?, as_i32(&v["width"])?, as_i32(&v["height"])?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn hyprland_clients() {
        let monitors = json!([
            {"name": "DP-1", "activeWorkspace": {"id": 1}, "specialWorkspace": {"id": 0}},
            {"name": "DP-2", "activeWorkspace": {"id": 2}, "specialWorkspace": {"id": -98}}
        ]);
        let clients = json!([
            {"address": "0x1", "mapped": true, "hidden": false, "at": [0, 0], "size": [960, 1080], "workspace": {"id": 1}, "floating": false, "fullscreen": 0, "class": "kitty", "title": "tiled", "pid": 10, "focusHistoryID": 1},
            {"address": "0x2", "mapped": true, "hidden": false, "at": [100, 100], "size": [400, 300], "workspace": {"id": 1}, "floating": true, "fullscreen": false, "class": "pavucontrol", "title": "float", "pid": 11, "focusHistoryID": 2},
            {"address": "0x3", "mapped": true, "hidden": false, "at": [1920, 0], "size": [1920, 1080], "workspace": {"id": 3}, "floating": false, "class": "firefox", "title": "other ws", "pid": 12, "focusHistoryID": 3},
            {"address": "0x4", "mapped": true, "hidden": false, "at": [2000, 50], "size": [800, 600], "workspace": {"id": -98}, "floating": true, "class": "", "initialClass": "scratch", "title": "special", "pid": 13, "focusHistoryID": 0},
            {"address": "0x5", "mapped": false, "hidden": false, "at": [0, 0], "size": [10, 10], "workspace": {"id": 1}, "class": "x", "title": "unmapped", "focusHistoryID": 4}
        ]);
        let w = parse_hyprland(&monitors, &clients).unwrap();
        let titles: Vec<&str> = w.iter().map(|w| w.title.as_str()).collect();
        assert_eq!(titles, ["special", "float", "tiled"]);
        assert!(w[0].active);
        assert_eq!(w[0].app_id, "scratch");
        assert_eq!(w[1].logical, Rect::new(100, 100, 400, 300));
        assert_eq!(w[2].pid, Some(10));
        assert!(parse_hyprland(&monitors, &json!({"error": 1})).is_err());
    }

    #[test]
    fn sway_tree() {
        let tree = json!({
            "type": "root", "nodes": [
                {"type": "output", "name": "__i3", "nodes": [
                    {"type": "workspace", "name": "__i3_scratch", "nodes": [], "floating_nodes": [
                        {"type": "floating_con", "pid": 9, "visible": true, "id": 99, "name": "scratch", "app_id": "x", "rect": {"x": 0, "y": 0, "width": 10, "height": 10}}
                    ]}
                ]},
                {"type": "output", "name": "eDP-1", "nodes": [
                    {"type": "workspace", "name": "1", "nodes": [
                        {"type": "con", "pid": 1, "visible": true, "focused": true, "id": 4, "name": "foot", "app_id": "foot", "rect": {"x": 0, "y": 0, "width": 960, "height": 1080}},
                        {"type": "con", "pid": 2, "visible": true, "focused": false, "id": 5, "name": "Firefox", "app_id": null, "window_properties": {"class": "firefox"}, "rect": {"x": 960, "y": 0, "width": 960, "height": 1080}},
                        {"type": "con", "pid": 3, "visible": false, "id": 6, "name": "hidden tab", "app_id": "h", "rect": {"x": 0, "y": 0, "width": 1, "height": 1}}
                    ], "floating_nodes": [
                        {"type": "floating_con", "pid": 7, "visible": true, "id": 7, "name": "float", "app_id": "pavucontrol", "rect": {"x": 300, "y": 200, "width": 600, "height": 400}}
                    ]}
                ]}
            ]
        });
        let w = parse_sway_tree(&tree);
        let titles: Vec<&str> = w.iter().map(|w| w.title.as_str()).collect();
        assert_eq!(titles, ["float", "foot", "Firefox"]);
        assert_eq!(w[2].app_id, "firefox");
        assert!(w[1].active);
        assert_eq!(w[0].logical, Rect::new(300, 200, 600, 400));
    }

    #[test]
    fn niri_windows_with_and_without_positions() {
        let reply = json!({"Ok": {"Windows": [
            {"id": 1, "title": "Alacritty", "app_id": "Alacritty", "pid": 100, "workspace_id": 1, "is_focused": false, "is_floating": false,
             "layout": {"pos_in_scrolling_layout": [1, 1], "tile_size": [960.0, 1040.0], "window_size": [956, 1036], "tile_pos_in_workspace_view": [16.0, 20.0], "window_offset_in_tile": [2.0, 2.0]}},
            {"id": 2, "title": "Firefox", "app_id": "firefox", "pid": 101, "workspace_id": 1, "is_focused": true, "is_floating": false,
             "layout": {"window_size": [900, 1036], "tile_pos_in_workspace_view": [992.0, 20.0], "window_offset_in_tile": [2.0, 2.0]}},
            {"id": 3, "title": "off screen", "app_id": "foot", "pid": 102, "workspace_id": 1, "is_focused": false, "is_floating": false,
             "layout": {"window_size": [900, 1036], "tile_pos_in_workspace_view": null}},
            {"id": 4, "title": "other workspace", "app_id": "mpv", "pid": 103, "workspace_id": 2, "is_focused": false, "is_floating": true,
             "layout": {"window_size": [640, 360], "tile_pos_in_workspace_view": [10.0, 10.0]}},
            {"id": 5, "title": "old niri", "app_id": "gimp", "pid": null, "workspace_id": 1, "is_focused": false, "is_floating": false}
        ]}});
        let windows = niri_ok(reply, "Windows").unwrap();
        let workspaces = json!([
            {"id": 1, "idx": 1, "output": "DP-1", "is_active": true, "is_focused": true},
            {"id": 2, "idx": 2, "output": "DP-1", "is_active": false, "is_focused": false}
        ]);
        let outputs = json!({"DP-1": {"name": "DP-1", "logical": {"x": 1920, "y": 0, "width": 1920, "height": 1080, "scale": 1.0}}});
        let w = parse_niri(&windows, &workspaces, &outputs);
        assert_eq!(w[0].title, "Firefox");
        assert!(w[0].active);
        assert_eq!(w[0].logical, Rect::new(1920 + 994, 22, 900, 1036));
        let alacritty = w.iter().find(|w| w.title == "Alacritty").unwrap();
        assert_eq!(alacritty.logical, Rect::new(1920 + 18, 22, 956, 1036));
        for t in ["off screen", "other workspace", "old niri"] {
            assert!(w.iter().find(|w| w.title == t).unwrap().logical.is_empty(), "{t}");
        }
        assert!(niri_ok(json!({"Err": "boom"}), "Windows").is_err());
    }

    #[test]
    fn wayfire_views() {
        let outputs = json!([
            {"id": 1, "name": "DP-1", "geometry": {"x": 0, "y": 0, "width": 1920, "height": 1080}},
            {"id": 2, "name": "DP-2", "geometry": {"x": 1920, "y": 0, "width": 2560, "height": 1440}}
        ]);
        let views = json!([
            {"id": 10, "role": "toplevel", "mapped": true, "title": "bottom", "app-id": "foot", "pid": 1, "output-id": 1, "geometry": {"x": 10, "y": 10, "width": 500, "height": 400}, "activated": false},
            {"id": 11, "role": "toplevel", "mapped": true, "title": "focused", "app-id": "firefox", "pid": 2, "output-id": 2, "geometry": {"x": 100, "y": 50, "width": 800, "height": 600}, "activated": true},
            {"id": 12, "role": "toplevel", "mapped": true, "title": "top", "app-id": "gimp", "pid": 3, "output-id": 1, "geometry": {"x": 200, "y": 200, "width": 300, "height": 300}, "activated": false},
            {"id": 13, "role": "toplevel", "mapped": true, "title": "other workspace", "app-id": "mpv", "pid": 4, "output-id": 1, "geometry": {"x": 1930, "y": 0, "width": 300, "height": 300}},
            {"id": 14, "role": "desktop-environment", "mapped": true, "title": "panel", "app-id": "wf-panel", "output-id": 1, "geometry": {"x": 0, "y": 0, "width": 1920, "height": 30}},
            {"id": 15, "role": "toplevel", "mapped": true, "minimized": true, "title": "min", "app-id": "x", "output-id": 1, "geometry": {"x": 0, "y": 0, "width": 30, "height": 30}}
        ]);
        let w = parse_wayfire(&views, &outputs);
        let titles: Vec<&str> = w.iter().map(|w| w.title.as_str()).collect();
        assert_eq!(titles, ["focused", "top", "bottom"]);
        assert_eq!(w[0].logical, Rect::new(2020, 50, 800, 600));
    }
}
