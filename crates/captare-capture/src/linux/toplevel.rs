//! Window lists from Wayland protocols, for compositors without a window-list IPC:
//!
//! - COSMIC: `ext_foreign_toplevel_list_v1` (titles, app ids) extended by
//!   `zcosmic_toplevel_info_v1` v2+ (activated / minimized state, the rectangle on each
//!   output, the workspaces), with `ext_workspace_manager_v1` to leave out windows on
//!   hidden workspaces. Positions → window snapping, Active Window, `%pn`.
//! - labwc, river, Qtile, Wayfire without its ipc plugin: `zwlr_foreign_toplevel_manager_v1`
//!   (titles, app ids and which window is active) or `ext_foreign_toplevel_list_v1`
//!   (titles and app ids only). Neither says where windows are, so the results have empty
//!   rectangles: they name the active window for `%pn`, but give no window snapping.

use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use captare_core::Rect;
use wayland_client::backend::ObjectId;
use wayland_client::protocol::{wl_callback, wl_output, wl_registry};
use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle, event_created_child};
use wayland_protocols::ext::foreign_toplevel_list::v1::client::{ext_foreign_toplevel_handle_v1, ext_foreign_toplevel_list_v1};
use wayland_protocols::ext::workspace::v1::client::{ext_workspace_group_handle_v1, ext_workspace_handle_v1, ext_workspace_manager_v1};
use wayland_protocols::xdg::xdg_output::zv1::client::{zxdg_output_manager_v1, zxdg_output_v1};
use wayland_protocols_wlr::foreign_toplevel::v1::client::{zwlr_foreign_toplevel_handle_v1, zwlr_foreign_toplevel_manager_v1};

use self::cosmic::{zcosmic_toplevel_handle_v1, zcosmic_toplevel_info_v1};
use crate::WindowInfo;

/// COSMIC's `cosmic-toplevel-info-unstable-v1` (client side), generated from the XML in
/// `protocols/` (see the notes there).
#[allow(dead_code, non_camel_case_types, unused_unsafe, unused_variables, non_upper_case_globals, non_snake_case, unused_imports, missing_docs, clippy::all)]
pub(crate) mod cosmic {
    use wayland_client;
    use wayland_client::protocol::*;
    use wayland_protocols::ext::foreign_toplevel_list::v1::client::*;
    use wayland_protocols::ext::workspace::v1::client::*;
    pub mod __interfaces {
        use wayland_client::backend as wayland_backend;
        use wayland_client::protocol::__interfaces::*;
        use wayland_protocols::ext::foreign_toplevel_list::v1::client::__interfaces::*;
        use wayland_protocols::ext::workspace::v1::client::__interfaces::*;
        wayland_scanner::generate_interfaces!("protocols/cosmic-toplevel-info-unstable-v1.xml");
    }
    use self::__interfaces::*;
    wayland_scanner::generate_client_code!("protocols/cosmic-toplevel-info-unstable-v1.xml");
}

const TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Default, Clone)]
struct Toplevel {
    title: String,
    app_id: String,
    identifier: String,
    active: bool,
    minimized: bool,
    closed: bool,
    /// COSMIC: the rectangle relative to each output it is on (output index, rect).
    geometry: Vec<(usize, Rect)>,
    /// COSMIC: the ext-workspace handles it is on, and whether it shows on all of them.
    workspaces: Vec<ObjectId>,
    sticky: bool,
    /// COSMIC: the handle has sent its state, and the batch it was in is complete.
    cosmic_state: bool,
    cosmic_done: bool,
}

#[derive(Default, Clone)]
struct Output {
    proxy: Option<wl_output::WlOutput>,
    /// xdg-output logical position, else the wl_output position.
    logical: Option<(i32, i32)>,
    geometry: (i32, i32),
}

#[derive(Default)]
struct State {
    globals: Vec<(u32, String, u32)>,
    /// Handles in the order the compositor announced them.
    toplevels: Vec<(ObjectId, Toplevel)>,
    synced: bool,
    outputs: Vec<Output>,
    /// ext-workspace handles and whether each is active.
    workspaces: Vec<(ObjectId, bool)>,
    cosmic_info: Option<zcosmic_toplevel_info_v1::ZcosmicToplevelInfoV1>,
    cosmic_handles: Vec<zcosmic_toplevel_handle_v1::ZcosmicToplevelHandleV1>,
}

impl State {
    fn get(&mut self, id: &ObjectId) -> Option<&mut Toplevel> {
        self.toplevels.iter_mut().find(|(i, _)| i == id).map(|(_, t)| t)
    }
}

pub(crate) fn list() -> Result<Vec<WindowInfo>> {
    let conn = Connection::connect_to_env().context("connecting to the Wayland display")?;
    let mut queue: EventQueue<State> = conn.new_event_queue();
    let qh = queue.handle();
    let registry = conn.display().get_registry(&qh, ());
    let mut state = State::default();
    let deadline = Instant::now() + TIMEOUT;
    roundtrip(&conn, &mut queue, &mut state, deadline)?;
    let find = |iface: &str| state.globals.iter().find(|(_, i, _)| i == iface).map(|(n, _, v)| (*n, *v));
    let cosmic = find("zcosmic_toplevel_info_v1").filter(|(_, v)| *v >= 2);
    let ext_list = find("ext_foreign_toplevel_list_v1");
    if let (Some((info_name, info_version)), Some((list_name, _))) = (cosmic, ext_list) {
        log::debug!("window list from zcosmic-toplevel-info v{info_version}");
        return cosmic_list(&conn, &mut queue, &registry, state, (info_name, info_version), list_name, deadline);
    }
    if let Some((name, version)) = find("zwlr_foreign_toplevel_manager_v1") {
        log::debug!("window list from wlr-foreign-toplevel v{version} (names only)");
        let mgr: zwlr_foreign_toplevel_manager_v1::ZwlrForeignToplevelManagerV1 = registry.bind(name, version.min(3), &qh, ());
        // Toplevels arrive after the bind; their properties after a second round trip.
        roundtrip(&conn, &mut queue, &mut state, deadline)?;
        roundtrip(&conn, &mut queue, &mut state, deadline)?;
        mgr.stop();
    } else if let Some((name, _)) = ext_list {
        log::debug!("window list from ext-foreign-toplevel-list (names only)");
        let list: ext_foreign_toplevel_list_v1::ExtForeignToplevelListV1 = registry.bind(name, 1, &qh, ());
        roundtrip(&conn, &mut queue, &mut state, deadline)?;
        roundtrip(&conn, &mut queue, &mut state, deadline)?;
        list.stop();
    } else {
        bail!("the compositor offers no foreign-toplevel list");
    }
    let _ = queue.flush();
    let toplevels: Vec<Toplevel> = state.toplevels.into_iter().map(|(_, t)| t).collect();
    Ok(to_windows(&toplevels, &[]))
}

/// COSMIC: names from ext-foreign-toplevel-list, state and rectangles from
/// zcosmic-toplevel-info (v2+: one `get_cosmic_toplevel` per ext handle).
fn cosmic_list(
    conn: &Connection,
    queue: &mut EventQueue<State>,
    registry: &wl_registry::WlRegistry,
    mut state: State,
    (info_name, info_version): (u32, u32),
    list_name: u32,
    deadline: Instant,
) -> Result<Vec<WindowInfo>> {
    let qh = queue.handle();
    let find = |iface: &str| state.globals.iter().find(|(_, i, _)| i == iface).map(|(n, _, v)| (*n, *v));
    // Outputs first: geometry events name the wl_output (only ones bound here) and are
    // relative to its logical position.
    let xdg_mgr = find("zxdg_output_manager_v1").map(|(n, v)| registry.bind::<zxdg_output_manager_v1::ZxdgOutputManagerV1, _, _>(n, v.min(3), &qh, ()));
    let output_globals: Vec<(u32, u32)> = state.globals.iter().filter(|(_, i, _)| i == "wl_output").map(|(n, _, v)| (*n, *v)).collect();
    for (idx, (name, version)) in output_globals.into_iter().enumerate() {
        let out: wl_output::WlOutput = registry.bind(name, version.min(4), &qh, idx);
        if let Some(mgr) = &xdg_mgr {
            let _x: zxdg_output_v1::ZxdgOutputV1 = mgr.get_xdg_output(&out, &qh, idx);
        }
        state.outputs.push(Output { proxy: Some(out), ..Default::default() });
    }
    // Workspaces before the toplevels, so their workspace events can name the handles.
    let ws_mgr = find("ext_workspace_manager_v1").map(|(n, _)| registry.bind::<ext_workspace_manager_v1::ExtWorkspaceManagerV1, _, _>(n, 1, &qh, ()));
    roundtrip(conn, queue, &mut state, deadline)?;
    let info: zcosmic_toplevel_info_v1::ZcosmicToplevelInfoV1 = registry.bind(info_name, info_version.min(3), &qh, ());
    state.cosmic_info = Some(info.clone());
    let list: ext_foreign_toplevel_list_v1::ExtForeignToplevelListV1 = registry.bind(list_name, 1, &qh, ());
    // The toplevels (and their names) arrive now; each one asks for its COSMIC handle.
    roundtrip(conn, queue, &mut state, deadline)?;
    // Then the COSMIC state of every handle, which cosmic-comp sends on its next refresh
    // (not in answer to the request), each batch closed by the ext handle's `done`.
    roundtrip(conn, queue, &mut state, deadline)?;
    let settle = (Instant::now() + Duration::from_millis(500)).min(deadline);
    let all_done = |s: &State| s.toplevels.iter().all(|(_, t)| t.cosmic_done || t.closed);
    if !all_done(&state)
        && let Err(e) = super::wayland::dispatch_until(queue, &mut state, settle, "COSMIC toplevel info", all_done)
    {
        log::debug!("COSMIC toplevel info incomplete: {e:#}");
    }
    for h in std::mem::take(&mut state.cosmic_handles) {
        h.destroy();
    }
    info.stop();
    list.stop();
    if let Some(m) = ws_mgr {
        m.stop();
    }
    let _ = queue.flush();
    let origins: Vec<(i32, i32)> = state.outputs.iter().map(|o| o.logical.unwrap_or(o.geometry)).collect();
    let active_ws: Vec<ObjectId> = state.workspaces.iter().filter(|(_, a)| *a).map(|(id, _)| id.clone()).collect();
    let known_ws: Vec<ObjectId> = state.workspaces.iter().map(|(id, _)| id.clone()).collect();
    let toplevels: Vec<Toplevel> = state.toplevels.into_iter().map(|(_, t)| t).filter(|t| on_active_workspace(t.sticky, &t.workspaces, &known_ws, &active_ws)).collect();
    Ok(to_windows(&toplevels, &origins))
}

/// Whether a COSMIC toplevel on the workspaces `mine` is shown (unknown → yes): sticky,
/// or on an active workspace. (COSMIC reports geometry for windows on hidden workspaces
/// too, which would otherwise snap through the visible ones.)
fn on_active_workspace<T: PartialEq>(sticky: bool, mine: &[T], known: &[T], active: &[T]) -> bool {
    let mine: Vec<&T> = mine.iter().filter(|w| known.contains(w)).collect();
    sticky || mine.is_empty() || active.is_empty() || mine.iter().any(|w| active.contains(w))
}

/// Global logical rectangle from per-output rectangles (`origins`: each output's logical
/// position): the union over the outputs the window is on.
fn global_rect(geometry: &[(usize, Rect)], origins: &[(i32, i32)]) -> Rect {
    geometry.iter().filter_map(|(o, r)| origins.get(*o).map(|(ox, oy)| Rect::new(r.x + ox, r.y + oy, r.w, r.h))).filter(|r| !r.is_empty()).fold(Rect::default(), |acc, r| acc.union(&r))
}

fn to_windows(toplevels: &[Toplevel], origins: &[(i32, i32)]) -> Vec<WindowInfo> {
    let mut out: Vec<WindowInfo> = toplevels
        .iter()
        .enumerate()
        .filter(|(_, t)| !t.closed && !t.minimized)
        .map(|(i, t)| WindowInfo {
            id: if t.identifier.is_empty() { i.to_string() } else { t.identifier.clone() },
            title: t.title.clone(),
            app_id: t.app_id.clone(),
            logical: global_rect(&t.geometry, origins),
            pid: None,
            active: t.active,
            part: false,
        })
        .collect();
    // The active window first, like every other window list.
    out.sort_by_key(|w| !w.active);
    out
}

fn roundtrip(conn: &Connection, queue: &mut EventQueue<State>, state: &mut State, deadline: Instant) -> Result<()> {
    state.synced = false;
    let _cb = conn.display().sync(&queue.handle(), ());
    super::wayland::dispatch_until(queue, state, deadline, "foreign-toplevel list", |s| s.synced)
}

impl Dispatch<wl_registry::WlRegistry, ()> for State {
    fn event(state: &mut Self, _: &wl_registry::WlRegistry, event: wl_registry::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let wl_registry::Event::Global { name, interface, version } = event {
            state.globals.push((name, interface, version));
        }
    }
}

impl Dispatch<wl_callback::WlCallback, ()> for State {
    fn event(state: &mut Self, _: &wl_callback::WlCallback, event: wl_callback::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let wl_callback::Event::Done { .. } = event {
            state.synced = true;
        }
    }
}

impl Dispatch<zwlr_foreign_toplevel_manager_v1::ZwlrForeignToplevelManagerV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &zwlr_foreign_toplevel_manager_v1::ZwlrForeignToplevelManagerV1,
        event: zwlr_foreign_toplevel_manager_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zwlr_foreign_toplevel_manager_v1::Event::Toplevel { toplevel } = event {
            state.toplevels.push((toplevel.id(), Toplevel::default()));
        }
    }

    event_created_child!(State, zwlr_foreign_toplevel_manager_v1::ZwlrForeignToplevelManagerV1, [
        zwlr_foreign_toplevel_manager_v1::EVT_TOPLEVEL_OPCODE => (zwlr_foreign_toplevel_handle_v1::ZwlrForeignToplevelHandleV1, ()),
    ]);
}

impl Dispatch<zwlr_foreign_toplevel_handle_v1::ZwlrForeignToplevelHandleV1, ()> for State {
    fn event(
        state: &mut Self,
        handle: &zwlr_foreign_toplevel_handle_v1::ZwlrForeignToplevelHandleV1,
        event: zwlr_foreign_toplevel_handle_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use zwlr_foreign_toplevel_handle_v1::Event as E;
        let Some(t) = state.get(&handle.id()) else { return };
        match event {
            E::Title { title } => t.title = title,
            E::AppId { app_id } => t.app_id = app_id,
            E::State { state } => {
                let states: Vec<u32> = state.as_chunks::<4>().0.iter().map(|c| u32::from_ne_bytes(*c)).collect();
                t.active = states.contains(&2);
                t.minimized = states.contains(&1);
            }
            E::Closed => t.closed = true,
            _ => {}
        }
    }
}

impl Dispatch<ext_foreign_toplevel_list_v1::ExtForeignToplevelListV1, ()> for State {
    fn event(state: &mut Self, _: &ext_foreign_toplevel_list_v1::ExtForeignToplevelListV1, event: ext_foreign_toplevel_list_v1::Event, _: &(), _: &Connection, qh: &QueueHandle<Self>) {
        if let ext_foreign_toplevel_list_v1::Event::Toplevel { toplevel } = event {
            if let Some(info) = &state.cosmic_info {
                let handle = info.get_cosmic_toplevel(&toplevel, qh, toplevel.id());
                state.cosmic_handles.push(handle);
            }
            state.toplevels.push((toplevel.id(), Toplevel::default()));
        }
    }

    event_created_child!(State, ext_foreign_toplevel_list_v1::ExtForeignToplevelListV1, [
        ext_foreign_toplevel_list_v1::EVT_TOPLEVEL_OPCODE => (ext_foreign_toplevel_handle_v1::ExtForeignToplevelHandleV1, ()),
    ]);
}

impl Dispatch<ext_foreign_toplevel_handle_v1::ExtForeignToplevelHandleV1, ()> for State {
    fn event(
        state: &mut Self,
        handle: &ext_foreign_toplevel_handle_v1::ExtForeignToplevelHandleV1,
        event: ext_foreign_toplevel_handle_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use ext_foreign_toplevel_handle_v1::Event as E;
        let Some(t) = state.get(&handle.id()) else { return };
        match event {
            E::Title { title } => t.title = title,
            E::AppId { app_id } => t.app_id = app_id,
            E::Identifier { identifier } => t.identifier = identifier,
            E::Closed => t.closed = true,
            // COSMIC (v2+) sends a handle's state, outputs and geometry, then this `done`.
            E::Done if t.cosmic_state => t.cosmic_done = true,
            _ => {}
        }
    }
}

impl Dispatch<zcosmic_toplevel_info_v1::ZcosmicToplevelInfoV1, ()> for State {
    fn event(state: &mut Self, _: &zcosmic_toplevel_info_v1::ZcosmicToplevelInfoV1, event: zcosmic_toplevel_info_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let zcosmic_toplevel_info_v1::Event::Done = event {
            for (_, t) in &mut state.toplevels {
                t.cosmic_done = true;
            }
        }
    }

    // Version 1 only (never bound here): handles announced by the compositor itself.
    event_created_child!(State, zcosmic_toplevel_info_v1::ZcosmicToplevelInfoV1, [
        zcosmic_toplevel_info_v1::EVT_TOPLEVEL_OPCODE => (zcosmic_toplevel_handle_v1::ZcosmicToplevelHandleV1, ObjectId::null()),
    ]);
}

/// User data: the ext-foreign-toplevel handle this COSMIC handle describes.
impl Dispatch<zcosmic_toplevel_handle_v1::ZcosmicToplevelHandleV1, ObjectId> for State {
    fn event(state: &mut Self, _: &zcosmic_toplevel_handle_v1::ZcosmicToplevelHandleV1, event: zcosmic_toplevel_handle_v1::Event, ext: &ObjectId, _: &Connection, _: &QueueHandle<Self>) {
        use zcosmic_toplevel_handle_v1::Event as E;
        let output_idx = |outputs: &[Output], o: &wl_output::WlOutput| outputs.iter().position(|x| x.proxy.as_ref().is_some_and(|p| p.id() == o.id()));
        let idx = match &event {
            E::Geometry { output, .. } | E::OutputLeave { output } => output_idx(&state.outputs, output),
            _ => None,
        };
        let Some(t) = state.get(ext) else { return };
        match event {
            E::State { state } => {
                let states: Vec<u32> = state.as_chunks::<4>().0.iter().map(|c| u32::from_ne_bytes(*c)).collect();
                t.minimized = states.contains(&(zcosmic_toplevel_handle_v1::State::Minimized as u32));
                t.active = states.contains(&(zcosmic_toplevel_handle_v1::State::Activated as u32));
                t.sticky = states.contains(&(zcosmic_toplevel_handle_v1::State::Sticky as u32));
                t.cosmic_state = true;
            }
            E::Geometry { x, y, width, height, .. } => {
                if let Some(i) = idx {
                    t.geometry.retain(|(o, _)| *o != i);
                    t.geometry.push((i, Rect::new(x, y, width, height)));
                }
            }
            E::OutputLeave { .. } => {
                if let Some(i) = idx {
                    t.geometry.retain(|(o, _)| *o != i);
                }
            }
            E::ExtWorkspaceEnter { workspace } => {
                if !t.workspaces.contains(&workspace.id()) {
                    t.workspaces.push(workspace.id());
                }
            }
            E::ExtWorkspaceLeave { workspace } => t.workspaces.retain(|w| *w != workspace.id()),
            // Version 1; from version 2 on the batch ends with the ext handle's `done`.
            E::Done => t.cosmic_done = true,
            _ => {}
        }
    }
}

impl Dispatch<wl_output::WlOutput, usize> for State {
    fn event(state: &mut Self, _: &wl_output::WlOutput, event: wl_output::Event, idx: &usize, _: &Connection, _: &QueueHandle<Self>) {
        if let (wl_output::Event::Geometry { x, y, .. }, Some(o)) = (event, state.outputs.get_mut(*idx)) {
            o.geometry = (x, y);
        }
    }
}

impl Dispatch<zxdg_output_v1::ZxdgOutputV1, usize> for State {
    fn event(state: &mut Self, _: &zxdg_output_v1::ZxdgOutputV1, event: zxdg_output_v1::Event, idx: &usize, _: &Connection, _: &QueueHandle<Self>) {
        if let (zxdg_output_v1::Event::LogicalPosition { x, y }, Some(o)) = (event, state.outputs.get_mut(*idx)) {
            o.logical = Some((x, y));
        }
    }
}

impl Dispatch<zxdg_output_manager_v1::ZxdgOutputManagerV1, ()> for State {
    fn event(_: &mut Self, _: &zxdg_output_manager_v1::ZxdgOutputManagerV1, _: zxdg_output_manager_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<ext_workspace_manager_v1::ExtWorkspaceManagerV1, ()> for State {
    fn event(state: &mut Self, _: &ext_workspace_manager_v1::ExtWorkspaceManagerV1, event: ext_workspace_manager_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let ext_workspace_manager_v1::Event::Workspace { workspace } = event {
            state.workspaces.push((workspace.id(), false));
        }
    }

    event_created_child!(State, ext_workspace_manager_v1::ExtWorkspaceManagerV1, [
        ext_workspace_manager_v1::EVT_WORKSPACE_GROUP_OPCODE => (ext_workspace_group_handle_v1::ExtWorkspaceGroupHandleV1, ()),
        ext_workspace_manager_v1::EVT_WORKSPACE_OPCODE => (ext_workspace_handle_v1::ExtWorkspaceHandleV1, ()),
    ]);
}

impl Dispatch<ext_workspace_group_handle_v1::ExtWorkspaceGroupHandleV1, ()> for State {
    fn event(_: &mut Self, _: &ext_workspace_group_handle_v1::ExtWorkspaceGroupHandleV1, _: ext_workspace_group_handle_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<ext_workspace_handle_v1::ExtWorkspaceHandleV1, ()> for State {
    fn event(state: &mut Self, handle: &ext_workspace_handle_v1::ExtWorkspaceHandleV1, event: ext_workspace_handle_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        let Some(ws) = state.workspaces.iter_mut().find(|(id, _)| *id == handle.id()) else { return };
        match event {
            ext_workspace_handle_v1::Event::State { state: wayland_client::WEnum::Value(s) } => ws.1 = s.contains(ext_workspace_handle_v1::State::Active),
            ext_workspace_handle_v1::Event::Removed => ws.1 = false,
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn active_first_and_closed_dropped() {
        let t = |title: &str, active, closed| Toplevel { title: title.into(), active, closed, ..Default::default() };
        let w = to_windows(&[t("a", false, false), t("gone", false, true), t("b", true, false)], &[]);
        assert_eq!(w.iter().map(|w| w.title.as_str()).collect::<Vec<_>>(), ["b", "a"]);
        assert!(w.iter().all(|w| w.logical.is_empty()));
    }

    #[test]
    fn cosmic_geometry_is_made_global() {
        // Two outputs side by side; the window spans both (one rect per output, each
        // relative to its output), recorded from cosmic-comp's geometry events.
        let origins = [(0, 0), (1600, 0)];
        let t = Toplevel { title: "w".into(), geometry: vec![(0, Rect::new(1500, 100, 300, 200)), (1, Rect::new(-100, 100, 300, 200))], active: true, ..Default::default() };
        let w = to_windows(&[t], &origins);
        assert_eq!(w[0].logical, Rect::new(1500, 100, 300, 200));
        // An output we have no origin for is ignored; no geometry → empty rect.
        assert_eq!(global_rect(&[(5, Rect::new(1, 1, 1, 1))], &origins), Rect::default());
    }

    #[test]
    fn cosmic_hidden_workspaces_are_left_out() {
        let (known, active) = ([1, 2], [1]);
        assert!(on_active_workspace(false, &[1], &known, &active));
        assert!(!on_active_workspace(false, &[2], &known, &active));
        assert!(on_active_workspace(true, &[2], &known, &active), "sticky");
        // No workspace information (or a workspace we don't know): shown.
        assert!(on_active_workspace::<u32>(false, &[], &known, &active));
        assert!(on_active_workspace(false, &[7], &known, &active));
        assert!(on_active_workspace(false, &[2], &known, &[]));
    }
}
