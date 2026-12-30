# Vendored crates

All three copies leave out the `Cargo.lock` and `Cargo.toml.orig` of their crates.io packages,
which nothing reads. `gpui_ce_wgpu` also leaves out its benchmark, example and integration
test, and the `Cargo.toml` entries and dev-dependencies only they used.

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
6. `src/linux/wayland/window.rs` (`regenerate_icons`): the window icon sent with
   `xdg-toplevel-icon-v1` is premultiplied (wl_shm ARGB8888 is; straight colors drew a bright
   rim around the icon's rounded corners in the task manager and Alt+Tab), clamped after
   the CatmullRom resize, and sent at a default set of sizes when the compositor states no
   preferred size (upstream then sent a name-only icon, so windows whose app id has no
   desktop entry had no icon).
7. `src/linux/wayland/client.rs`: the buttons held are tracked as a set. Upstream kept one
   slot, so pressing and releasing a second button during a drag reported "no button
   held" while the first was still down, and a drag on another monitor ended early.
8. `src/linux/x11/client.rs`: XInput2 positions (16.16 fixed point) are divided by 65536,
   not `u16::MAX` (positions were off by up to about 0.06 px, more on large screens).
9. `src/linux/x11/client.rs` + `src/linux/x11/window.rs`: the per-window refresh timer runs
   only while GPUI wants frames. Upstream it ticked at the monitor's refresh rate for as long
   as a window was visible, idle or not. Now a tick in which GPUI asked for no further frame
   (and no GPU recovery is pending) parks it (`RefreshState::Parked`), and
   `PlatformWindow::schedule_frame`, which GPUI calls whenever a window is dirty, animating
   or has next-frame callbacks, restarts it from an idle callback (`FrameDemand`), the way
   the Wayland frame loop already works. Expose events still draw at once.
10. `src/linux/platform.rs` (`keystroke_from_xkb`, `number_row_digit`): the number-row keys
    (xkb keycodes 10-19) are named by their digit on every layout, and Shift stays a
    modifier with them. Upstream named them by the character they typed and dropped Shift
    (Ctrl+Shift+1 came as `ctrl-!`, the unshifted key on AZERTY as `&`), so shortcuts such
    as Ctrl+Shift+1..8 and a hotkey like Ctrl+Shift+4 could never be recognised. What the
    key types is still in `key_char`.
11. `src/linux/x11/client.rs`: key presses that X11 auto-repeats are reported with
    `is_held: true` (upstream always sent `false`). The keys held down are kept as a set
    (`keys_down`); the repeat's synthetic releases are already dropped where events are
    read, so a press of a key still in the set is a repeat. On `FocusIn` keys released while
    another program had the focus are dropped from the set (`QueryKeymap`). Captare's
    dialogs ignore a held Enter or Escape, so a key held from the capture overlay no longer
    answers the window that opens next.
12. `src/linux/x11/window.rs`: `WindowKind::Floating` windows ask to be kept above the others
    (`_NET_WM_STATE_ABOVE`).

Drop this copy (and the `[patch.crates-io]` entry in the workspace `Cargo.toml`) once
upstream ships these fixes.

## gpui_ce_windows 0.3.0

The Windows platform backend of gpui-ce (Apache-2.0, see `gpui_ce_windows/LICENSE-APACHE`),
copied from crates.io with these changes:

1. `src/directx_devices.rs` (+ the re-export in `src/gpui_windows.rs`): new
   `set_cpu_rendering(bool)` / `cpu_rendering()`. When CPU rendering is asked for, the
   Direct3D 11 device is created on the WARP adapter (`IDXGIFactory4::EnumWarpAdapter`,
   Direct3D's software rasterizer) instead of the first hardware adapter, and the log says
   which adapter is used. If WARP can't be used, the usual adapter enumeration follows
   (with a warning), so windows always open. The same device serves every window, the
   glyph rasterizer and device-lost recovery, so they all follow the setting. Everything
   else (shaders, pipelines, DirectComposition swap chains) is unchanged.
2. `src/platform.rs`, `src/vsync.rs`, `src/window.rs`, `src/events.rs`,
   `src/direct_manipulation.rs`: the `VSyncProvider` thread sleeps while no window wants a
   frame. Upstream it woke on every vblank, even with no window open, and invalidated every
   window each time. Now each window has a `FrameRequest`, set through GPUI's frame waker and
   `schedule_frame` (called whenever a window is dirty, animating or has next-frame
   callbacks) and when a window opens; the thread parks on an event (`FrameWake`) until one
   is set and redraws only the windows that asked. It also wakes when Direct3D signals device
   removal (`ID3D11Device4::RegisterDeviceRemovedEvent`), so a lost device is still recovered
   at once; without that interface it never parks, as upstream. Paths that relied on the
   every-vblank invalidation ask for a frame instead: a draw deferred by `DrawCoordinator`, a
   forced render (one more frame, in case GPUI deferred it), a failed resize that needs new
   devices, and touchpad gestures (Direct Manipulation advances only in frames, so frames
   run while a gesture or its inertia lasts, and for 500 ms after a touchpad contact).
3. `src/keyboard.rs` (`get_keystroke_key`, `physical_key_name`): the number-row and letter
   keys (`VK_0`..`VK_9`, `VK_A`..`VK_Z`) are named by the key on every layout, and Shift
   stays a modifier with them. Upstream named a digit by the character Shift made of it and
   dropped Shift (Ctrl+Shift+1 came as `ctrl-!`), named the unshifted AZERTY digit `&`, and
   named letters by the layout's character (Ctrl+C on a Cyrillic layout was not `ctrl-c`).
   What the key types is still in `key_char`. Bindings loaded through
   `WindowsKeyboardMapper` (`KeyBinding::load`) still expect upstream's naming for digits
   with Shift; Captare binds none.
4. `src/window.rs`, `src/events.rs`: `start_window_resize`, which upstream only has on Linux
   (the Classic Ruler's grip did nothing). It and `start_window_move` post the press on the
   frame with its real position (upstream sent a pointer), and that message no longer
   reaches GPUI a second time: double-clicks on a view that moves its window work.
5. `src/events.rs` (`handle_get_min_max_info_msg`): windows the user can't resize may be made
   larger than the desktop by the program.

## gpui_ce_wgpu 0.3.0

The wgpu renderer of gpui-ce, used by the Linux backend (Apache-2.0, see
`gpui_ce_wgpu/LICENSE-APACHE`), copied from crates.io with these changes:

1. `src/wgpu_context.rs`: new `set_cpu_rendering(bool)` / `cpu_rendering()` and a
   `SoftwareAdapterPolicy::Require` (software adapters only). With CPU rendering asked for,
   a window's context is first created with `Require` across every backend (Vulkan:
   lavapipe; GL: llvmpipe, loaded with Mesa's `LIBGL_ALWAYS_SOFTWARE=1` set only while the
   GL instance is created, unless the user set it), then, when no software adapter can
   draw the window, with the usual policy and a warning, so windows always open
   (`adapter_policies`, `NativeBackend::instance_for_policy`).
2. `src/wgpu_renderer/platform.rs`: `new_for_target` and device-lost recovery
   (`recover_target`) use those policies. Recovery used `SoftwareAdapterPolicy::Reject`
   upstream, so a machine whose graphics card was lost for good could not fall back to a
   software adapter; it now allows one as a last resort (the adapter sort still tries every
   hardware adapter first).

Drop these two copies (and their `[patch.crates-io]` entries) once upstream offers a
software-rendering switch and software fallback on recovery.

# x264 (git submodule, built with one change)

`codecs/x264` is upstream's source (commit 0480cb0), unchanged. The build
(`crates/captare-codecs/build/x264.rs`) compiles a copy of `common/x86/mc-c.c` without the
line that sets `mbtree_propagate_list` to its AVX-512 version, so the AVX2 version is used;
everything else keeps AVX-512. The AVX-512 one handles 8 macroblocks at a time and doesn't
stop at the end of a row: at widths that aren't a multiple of 8 macroblocks (128 pixels) it
takes in whatever memory follows, and the encoded stream depended on that.

When updating x264, see whether upstream fixed it. The build stops if that line is no longer
there exactly once.

# libde265 (git submodule, built with changes)

`codecs/libde265` is upstream's source (release 1.1.3), unchanged. The build
(`crates/captare-codecs/build/de265.rs`) copies it, applies `codecs/libde265.patch` to the
copies and compiles them with `crates/captare-codecs/shim/de265-*`. What is changed:

1. `sao.cc`: the slice of a block is looked up by luma position, where upstream gave the
   position in the plane. With 4:2:0 or 4:2:2 chroma and several slices a picture, some
   chroma came out wrong.
2. Several pictures are decoded at the same time, one thread each (`shim/de265-frames.cc`),
   each waiting only for the lines it needs of the pictures it is predicted from. Upstream
   decodes one after the other and uses more threads only for pictures made of tiles or
   wavefronts, which most encoders don't make. Deblocking and SAO follow the decoding row by
   row, and the memory of the pictures is used again instead of being cleared each time.
   (`decctx`, `image`, `slice.h`, `motion.cc`, `slice.cc`)
3. The arithmetic decoder takes in four bytes at once, and the coefficients are read in one
   function around it (`cabac`, `slice.cc`).
4. Prediction without fractions is a copy, and the deblocking looks at fewer tables
   (`motion.cc`, `deblock.cc`, `image.cc`).
5. AVX2 functions (`shim/de265-avx2.cc`): pictures of 9 to 12 bits, which upstream decodes in
   plain C++, and SAO.

All of it gives the same samples as before: `de265_acceleration_changes_nothing` compares the
functions, `every_codec_gives_ffmpegs_pictures` whole files. (A stream whose picture size
changes is better than before: upstream spoiled the last pictures before the change.)

When updating libde265, see whether upstream fixed the first, and make the patch anew: the
build stops if a line it names is not exactly where it says. The patch is
`git diff --no-index` between the `libde265/libde265` folder as released and as changed, with
the paths cut down to the file names (`--- a/slice.cc`).

# dav1d (git submodule, unchanged)

`codecs/dav1d` is upstream's source (release 1.5.5), built by
`crates/captare-codecs/build/dav1d.rs`. `shim/dav1d.c` asks it for pictures only right after
giving it data, or at the end of the stream, as FFmpeg does: asked without, after a broken
frame, 1.5.5 can wait forever.

# OpenJPEG (ported, not vendored)

`crates/captare-media/src/jpeg2000` is a Rust port of the decoding part of
[OpenJPEG](https://github.com/uclouvain/openjpeg) 2.5.3 (tag `v2.5.3`, commit 210a8a5),
BSD-2-Clause: codestream and JP2 boxes, tier-2 packets, tier-1 (EBCOT/MQ), dequantisation,
the inverse 5/3 and 9/7 wavelets and the colour transforms. No OpenJPEG C code is built or
shipped; its licence text is kept beside the port (`LICENSE`) and installed with every
package. HTJ2K (Part 15) and Part 2 extensions are refused with an error.
