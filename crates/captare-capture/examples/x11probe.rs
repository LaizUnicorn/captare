//! X11 test helper for the nested-desktop test plan (docs/desktop-testing.md): reports
//! the input focus and the mapped override-redirect windows (Captare's overlays), and
//! injects keys / pointer drags with XTEST.
//!
//! Usage: x11probe focus | overlays | key <keycode> | drag <x0> <y0> <x1> <y1> | click <x> <y>
#[cfg(target_os = "linux")]
fn main() -> anyhow::Result<()> {
    use x11rb::connection::Connection;
    use x11rb::protocol::xproto::{self, ConnectionExt};
    use x11rb::protocol::xtest::ConnectionExt as _;
    let (conn, screen) = x11rb::connect(None)?;
    let root = conn.setup().roots[screen].root;
    let args: Vec<String> = std::env::args().skip(1).collect();
    let n = |i: usize| -> anyhow::Result<i16> { Ok(args.get(i).ok_or_else(|| anyhow::anyhow!("missing argument"))?.parse()?) };
    let fake = |ty: u8, detail: u8, x: i16, y: i16| -> anyhow::Result<()> {
        conn.xtest_fake_input(ty, detail, x11rb::CURRENT_TIME, root, x, y, 0)?;
        conn.flush()?;
        std::thread::sleep(std::time::Duration::from_millis(40));
        Ok(())
    };
    match args.first().map(String::as_str) {
        Some("focus") => {
            let f = conn.get_input_focus()?.reply()?;
            let attrs = conn.get_window_attributes(f.focus).ok().and_then(|c| c.reply().ok());
            let geo = conn.get_geometry(f.focus).ok().and_then(|c| c.reply().ok());
            println!(
                "focus=0x{:x} override_redirect={:?} geometry={:?}",
                f.focus,
                attrs.map(|a| a.override_redirect),
                geo.map(|g| (g.x, g.y, g.width, g.height))
            );
        }
        Some("overlays") => {
            for w in conn.query_tree(root)?.reply()?.children {
                let a = conn.get_window_attributes(w)?.reply()?;
                if a.override_redirect && a.map_state == xproto::MapState::VIEWABLE {
                    let g = conn.get_geometry(w)?.reply()?;
                    println!("0x{w:x} {}x{}+{}+{}", g.width, g.height, g.x, g.y);
                }
            }
        }
        Some("key") => {
            let code = n(1)? as u8;
            fake(xproto::KEY_PRESS_EVENT, code, 0, 0)?;
            fake(xproto::KEY_RELEASE_EVENT, code, 0, 0)?;
        }
        Some("drag") => {
            let (x0, y0, x1, y1) = (n(1)?, n(2)?, n(3)?, n(4)?);
            fake(xproto::MOTION_NOTIFY_EVENT, 0, x0, y0)?;
            fake(xproto::BUTTON_PRESS_EVENT, 1, 0, 0)?;
            for i in 1..=10 {
                fake(xproto::MOTION_NOTIFY_EVENT, 0, x0 + (x1 - x0) * i / 10, y0 + (y1 - y0) * i / 10)?;
            }
            fake(xproto::BUTTON_RELEASE_EVENT, 1, 0, 0)?;
        }
        Some("click") => {
            fake(xproto::MOTION_NOTIFY_EVENT, 0, n(1)?, n(2)?)?;
            fake(xproto::BUTTON_PRESS_EVENT, 1, 0, 0)?;
            fake(xproto::BUTTON_RELEASE_EVENT, 1, 0, 0)?;
        }
        _ => anyhow::bail!("usage: x11probe focus | overlays | key <keycode> | drag <x0> <y0> <x1> <y1> | click <x> <y>"),
    }
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn main() {}
