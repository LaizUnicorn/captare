# Vendored crates

## gpui_ce_linux 0.3.0

The Linux platform backend of gpui-ce (Apache-2.0, see `gpui_ce_linux/LICENSE-APACHE`),
copied from crates.io with these changes:

1. `src/linux/wayland/window.rs`: the wgpu surface of a `WindowKind::Normal` window is
   created opaque. Upstream creates every surface transparent and gpui then switches it
   to opaque, which rebuilds all render pipelines (~25 ms per window open). Overlays,
   popups and layer surfaces are unchanged.
2. `src/linux/wayland/window.rs`: fullscreen requests go to the output named by
   `WindowOptions::display_id` (`xdg_toplevel.set_fullscreen(output)`, field
   `fullscreen_output`) instead of letting the compositor choose. Captare's capture overlay
   falls back to one fullscreen toplevel per monitor on compositors without layer-shell
   (GNOME), and each must land on its own monitor.
3. `src/linux/x11/window.rs` + `src/linux/x11/client.rs`: `WindowKind::PopUp` windows
   (override-redirect) are created exactly at their bounds (no `+2` x offset, which shifted
   capture overlays by two pixels), and a popup opened with `focus: true` takes the keyboard
   focus (`SetInputFocus`) on `MapNotify` - no window manager focuses override-redirect
   windows, so Escape and tool keys never reached the overlay. Field `focus_on_map`.
4. `src/linux/wayland/client.rs`: `wl_keyboard` `modifiers` / `key` events that arrive
   before any `keymap` are ignored instead of panicking (`unwrap` on the xkb state).
   Wayfire (and other compositors) with no keyboard attached yet send `enter` +
   `modifiers` without a keymap; the first virtual or hot-plugged keyboard brings it.
5. `src/linux/platform.rs`: the system's own font (`.SystemUIFont`) ends the list of fallback
   families. With none of the listed ones installed, the first window panicked.

Drop this copy (and the `[patch.crates-io]` entry in the workspace `Cargo.toml`) once
upstream ships these fixes.
