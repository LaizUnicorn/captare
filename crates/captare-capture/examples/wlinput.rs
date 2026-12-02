//! Wayland test helper for the nested-desktop test plan (docs/desktop-testing.md): injects
//! keys (virtual-keyboard-unstable-v1) and pointer input (wlr-virtual-pointer) into a
//! nested wlroots / Hyprland compositor, like `x11probe` does with XTEST on X11.
//!
//! Usage (W H: the layout's logical bounding box, the pointer's coordinate space):
//!   wlinput key SPEC…                  SPEC = [ctrl+][shift+][alt+][super+]<evdev code>
//!                                     (1 Escape, 28 Enter, 99 Print/SysRq)
//!   wlinput move X Y W H | click X Y W H | drag X0 Y0 X1 Y1 W H
//!   wlinput paste [MIME]               print the offered types, or write MIME's data to
//!                                     stdout (like `wl-paste`, through data-control)
//!   wlinput workspace [N]              list the workspaces (ext-workspace-v1), or
//!                                     activate the N-th (from 0; COSMIC, niri, …)
//!
//! The keymap is `xkbcli compile-keymap` (US layout).
#[cfg(target_os = "linux")]
#[allow(dead_code, non_camel_case_types, unused_unsafe, unused_variables, non_upper_case_globals, non_snake_case, unused_imports, missing_docs, clippy::all)]
mod vk {
    use wayland_client;
    use wayland_client::protocol::*;
    pub mod __interfaces {
        use wayland_client::protocol::__interfaces::*;
        wayland_scanner::generate_interfaces!("examples/protocols/virtual-keyboard-unstable-v1.xml");
    }
    use self::__interfaces::*;
    wayland_scanner::generate_client_code!("examples/protocols/virtual-keyboard-unstable-v1.xml");
}

#[cfg(target_os = "linux")]
fn main() -> anyhow::Result<()> {
    use anyhow::{Context, anyhow, bail};
    use std::io::Write;
    use std::os::fd::AsFd;
    use std::time::{Duration, Instant};
    use vk::zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1;
    use vk::zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1;
    use wayland_client::globals::{GlobalListContents, registry_queue_init};
    use wayland_client::protocol::{wl_pointer, wl_registry, wl_seat::WlSeat};
    use wayland_client::{Connection, Dispatch, QueueHandle, delegate_noop};
    use wayland_protocols_wlr::virtual_pointer::v1::client::zwlr_virtual_pointer_manager_v1::ZwlrVirtualPointerManagerV1;
    use wayland_protocols_wlr::virtual_pointer::v1::client::zwlr_virtual_pointer_v1::ZwlrVirtualPointerV1;

    struct State;
    impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for State {
        fn event(_: &mut Self, _: &wl_registry::WlRegistry, _: wl_registry::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Self>) {}
    }
    delegate_noop!(State: ignore WlSeat);
    delegate_noop!(State: ZwpVirtualKeyboardManagerV1);
    delegate_noop!(State: ZwpVirtualKeyboardV1);
    delegate_noop!(State: ZwlrVirtualPointerManagerV1);
    delegate_noop!(State: ZwlrVirtualPointerV1);

    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("paste") {
        use std::io::Read;
        use wl_clipboard_rs::paste::{ClipboardType, MimeType, Seat, get_contents, get_mime_types};
        match args.get(1) {
            None => {
                for m in get_mime_types(ClipboardType::Regular, Seat::Unspecified)? {
                    println!("{m}");
                }
            }
            Some(m) => {
                let (mut pipe, _) = get_contents(ClipboardType::Regular, Seat::Unspecified, MimeType::Specific(m))?;
                let mut data = Vec::new();
                pipe.read_to_end(&mut data)?;
                std::io::stdout().write_all(&data)?;
            }
        }
        return Ok(());
    }
    if args.first().map(String::as_str) == Some("workspace") {
        return workspace(args.get(1).map(|n| n.parse::<usize>()).transpose()?);
    }
    let conn = Connection::connect_to_env().context("connecting to WAYLAND_DISPLAY")?;
    let (globals, mut queue) = registry_queue_init::<State>(&conn)?;
    let qh = queue.handle();
    let seat: WlSeat = globals.bind(&qh, 1..=7, ())?;
    let start = Instant::now();
    let now = || start.elapsed().as_millis() as u32;
    let mut state = State;
    let mut sync = |q: &mut wayland_client::EventQueue<State>| -> anyhow::Result<()> {
        q.roundtrip(&mut state)?;
        std::thread::sleep(Duration::from_millis(60));
        Ok(())
    };
    let n = |i: usize| -> anyhow::Result<u32> { Ok(args.get(i).ok_or_else(|| anyhow!("missing argument"))?.parse::<f64>()?.round().max(0.0) as u32) };
    match args.first().map(String::as_str) {
        Some("key") => {
            let mgr: ZwpVirtualKeyboardManagerV1 = globals.bind(&qh, 1..=1, ()).context("no zwp_virtual_keyboard_manager_v1")?;
            let kb = mgr.create_virtual_keyboard(&seat, &qh, ());
            let out = std::process::Command::new("xkbcli").args(["compile-keymap", "--layout", "us"]).output().context("running xkbcli")?;
            if !out.status.success() {
                bail!("xkbcli compile-keymap failed");
            }
            let mut keymap = out.stdout;
            keymap.push(0);
            let path = std::env::temp_dir().join(format!("wlinput-keymap-{}", std::process::id()));
            let mut f = std::fs::OpenOptions::new().read(true).write(true).create_new(true).open(&path)?;
            let _ = std::fs::remove_file(&path);
            f.write_all(&keymap)?;
            kb.keymap(1, f.as_fd(), keymap.len() as u32);
            sync(&mut queue)?;
            for spec in &args[1..] {
                let mut mods = 0u32;
                let mut code = None;
                for part in spec.split('+') {
                    match part.to_ascii_lowercase().as_str() {
                        "shift" => mods |= 1,
                        "ctrl" => mods |= 4,
                        "alt" => mods |= 8,
                        "super" => mods |= 64,
                        c => code = Some(c.parse::<u32>().with_context(|| format!("bad key {c}"))?),
                    }
                }
                let code = code.ok_or_else(|| anyhow!("no key code in {spec}"))?;
                kb.modifiers(mods, 0, 0, 0);
                kb.key(now(), code, 1);
                sync(&mut queue)?;
                kb.key(now(), code, 0);
                kb.modifiers(0, 0, 0, 0);
                sync(&mut queue)?;
            }
            kb.destroy();
        }
        Some(cmd @ ("move" | "click" | "drag")) => {
            let mgr: ZwlrVirtualPointerManagerV1 = globals.bind(&qh, 1..=2, ()).context("no zwlr_virtual_pointer_manager_v1")?;
            let p = mgr.create_virtual_pointer(Some(&seat), &qh, ());
            // A new pointer device can add the seat's pointer capability (Hyprland): give
            // clients time to bind their wl_pointer before the first event.
            sync(&mut queue)?;
            std::thread::sleep(Duration::from_millis(250));
            let (pts, w, h) = if cmd == "drag" { (vec![(n(1)?, n(2)?), (n(3)?, n(4)?)], n(5)?, n(6)?) } else { (vec![(n(1)?, n(2)?)], n(3)?, n(4)?) };
            let go = |x: u32, y: u32| {
                p.motion_absolute(now(), x, y, w, h);
                p.frame();
            };
            go(pts[0].0, pts[0].1);
            sync(&mut queue)?;
            if cmd != "move" {
                p.button(now(), 272, wl_pointer::ButtonState::Pressed);
                p.frame();
                sync(&mut queue)?;
                if let Some(&(x1, y1)) = pts.get(1) {
                    let (x0, y0) = (pts[0].0 as f64, pts[0].1 as f64);
                    for i in 1..=10 {
                        let t = i as f64 / 10.0;
                        go((x0 + (x1 as f64 - x0) * t).round() as u32, (y0 + (y1 as f64 - y0) * t).round() as u32);
                        sync(&mut queue)?;
                    }
                }
                p.button(now(), 272, wl_pointer::ButtonState::Released);
                p.frame();
                sync(&mut queue)?;
            }
            p.destroy();
        }
        Some("glide") => {
            // glide X0 Y0 X1 Y1 MS HZ W H: move (no button) from one point to the other
            // over MS milliseconds, HZ events per second (a hand moving a mouse).
            let mgr: ZwlrVirtualPointerManagerV1 = globals.bind(&qh, 1..=2, ()).context("no zwlr_virtual_pointer_manager_v1")?;
            let p = mgr.create_virtual_pointer(Some(&seat), &qh, ());
            sync(&mut queue)?;
            std::thread::sleep(Duration::from_millis(250));
            let (x0, y0, x1, y1, ms, hz, w, h) = (n(1)?, n(2)?, n(3)?, n(4)?, n(5)?, n(6)?.max(1), n(7)?, n(8)?);
            let steps = (ms * hz / 1000).max(1);
            let start = Instant::now();
            for i in 0..=steps {
                let t = i as f64 / steps as f64;
                let x = (x0 as f64 + (x1 as f64 - x0 as f64) * t).round() as u32;
                let y = (y0 as f64 + (y1 as f64 - y0 as f64) * t).round() as u32;
                p.motion_absolute(now(), x, y, w, h);
                p.frame();
                queue.flush()?;
                let due = start + Duration::from_micros(i as u64 * 1_000_000 / hz as u64);
                if let Some(d) = due.checked_duration_since(Instant::now()) {
                    std::thread::sleep(d);
                }
            }
            sync(&mut queue)?;
            p.destroy();
        }
        _ => bail!("usage: wlinput key SPEC… | move X Y W H | click X Y W H | drag X0 Y0 X1 Y1 W H | glide X0 Y0 X1 Y1 MS HZ W H | paste [MIME]"),
    }
    queue.roundtrip(&mut state)?;
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn main() {}

/// `wlinput workspace [N]`: list or activate workspaces through ext-workspace-v1.
#[cfg(target_os = "linux")]
fn workspace(activate: Option<usize>) -> anyhow::Result<()> {
    use anyhow::{Context, anyhow};
    use wayland_client::globals::{GlobalListContents, registry_queue_init};
    use wayland_client::protocol::wl_registry;
    use wayland_client::{Connection, Dispatch, Proxy, QueueHandle, WEnum, event_created_child};
    use wayland_protocols::ext::workspace::v1::client::{ext_workspace_group_handle_v1 as group, ext_workspace_handle_v1 as ws, ext_workspace_manager_v1 as mgr};

    #[derive(Default)]
    struct St(Vec<(ws::ExtWorkspaceHandleV1, String, bool)>);
    impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for St {
        fn event(_: &mut Self, _: &wl_registry::WlRegistry, _: wl_registry::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Self>) {}
    }
    impl Dispatch<mgr::ExtWorkspaceManagerV1, ()> for St {
        fn event(st: &mut Self, _: &mgr::ExtWorkspaceManagerV1, e: mgr::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
            if let mgr::Event::Workspace { workspace } = e {
                st.0.push((workspace, String::new(), false));
            }
        }
        event_created_child!(St, mgr::ExtWorkspaceManagerV1, [
            mgr::EVT_WORKSPACE_GROUP_OPCODE => (group::ExtWorkspaceGroupHandleV1, ()),
            mgr::EVT_WORKSPACE_OPCODE => (ws::ExtWorkspaceHandleV1, ()),
        ]);
    }
    impl Dispatch<group::ExtWorkspaceGroupHandleV1, ()> for St {
        fn event(_: &mut Self, _: &group::ExtWorkspaceGroupHandleV1, _: group::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
    }
    impl Dispatch<ws::ExtWorkspaceHandleV1, ()> for St {
        fn event(st: &mut Self, h: &ws::ExtWorkspaceHandleV1, e: ws::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
            let Some(w) = st.0.iter_mut().find(|(p, _, _)| p.id() == h.id()) else { return };
            match e {
                ws::Event::Name { name } => w.1 = name,
                ws::Event::State { state: WEnum::Value(s) } => w.2 = s.contains(ws::State::Active),
                _ => {}
            }
        }
    }

    let conn = Connection::connect_to_env().context("connecting to WAYLAND_DISPLAY")?;
    let (globals, mut queue) = registry_queue_init::<St>(&conn)?;
    let qh = queue.handle();
    let m: mgr::ExtWorkspaceManagerV1 = globals.bind(&qh, 1..=1, ()).context("no ext_workspace_manager_v1")?;
    let mut st = St::default();
    queue.roundtrip(&mut st)?;
    queue.roundtrip(&mut st)?;
    match activate {
        None => {
            for (i, (_, name, active)) in st.0.iter().enumerate() {
                println!("{i} {name:?}{}", if *active { " active" } else { "" });
            }
        }
        Some(n) => {
            let (h, _, _) = st.0.get(n).ok_or_else(|| anyhow!("no workspace {n} ({} listed)", st.0.len()))?;
            h.activate();
            m.commit();
            queue.roundtrip(&mut st)?;
        }
    }
    Ok(())
}
