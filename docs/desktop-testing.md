# Testing Captare on Other Desktops (Nested Sessions)

Every desktop in [desktops.md](desktops.md) can be checked from inside a normal KDE (or
any Wayland) session by running its compositor **nested**, in a window, and pointing an
isolated Captare at it. Nothing here touches the Captare you use day to day.

## Packages (Arch-Based Distributions)

Install only what you want to test.

| Purpose | Packages |
|---|---|
| wlroots & friends | `sway`, `wayfire`, `labwc`, `qtile` (+ `python-pywlroots` for its Wayland mode), `foot` (a terminal to have windows) |
| Hyprland | `hyprland`, `xdg-desktop-portal-hyprland` |
| niri | `niri`, `xdg-desktop-portal-gnome` |
| COSMIC | `cosmic-comp` (+ `cosmic-session` for a full session), `xdg-desktop-portal-cosmic` |
| GNOME | `gnome-shell`, `mutter`, `xdg-desktop-portal-gnome` (GNOME ≥ 49 nests with `--devkit`, which needs `mutter`'s `mutter-devkit` viewer) |
| portals for wlroots | `xdg-desktop-portal-wlr` |
| X11 | `xorg-server-xephyr` (nested X server, or use the rootful `Xwayland` you already have), `xorg-xrdb`, `xterm`, and the window managers: `i3-wm`, `openbox`, `bspwm` (+ `sxhkd`), `xfwm4` (+ `xfconf`), `marco`, `muffin` (Cinnamon), `picom` (to test compositing on/off) |
| recording | `gst-plugin-pipewire`, `gst-plugins-base`, `gst-plugins-good` (`ximagesrc`, `pulsesrc`), `gst-libav` (previews of H.264/HEVC files); `ffmpeg` only as the tests' reference (`CAPTARE_REF_FFMPEG`) |

Already used by the KDE-only checks below and present on a Plasma install: `kwin_wayland`,
`Xwayland`, `xrdb`, `dbus-run-session`.

## Isolation

```sh
cd ~/Projects/captare
cargo build -p captare && cargo build -p captare-capture --examples
SP=/tmp/captare-nested; mkdir -p $SP/shots $SP/config/captare
mkdir -p /run/user/$UID/ctN && chmod 700 /run/user/$UID/ctN      # private runtime dir
cat > $SP/config/captare/config.toml <<EOF
[general]
show_tray_icon = false
show_notifications = false
play_sounds = false
hotkey_backend = "none"
hotkeys_enabled = false
[capture]
play_shutter_sound = false
[output]
screenshots_dir = "$SP/shots"
[task]
after_capture = ["save_image_to_file"]
after_upload = []
EOF
export XDG_CONFIG_HOME=$SP/config XDG_DATA_HOME=$SP/data XDG_CACHE_HOME=$SP/cache
./target/debug/captare config check
```

Run each nested compositor with a **private D-Bus** (`dbus-run-session`) and the private
runtime dir, so it never registers names on your real session bus and Captare's IPC
socket cannot reach your real Captare. Nested wlroots compositors find the parent display
through `WAYLAND_DISPLAY`; give it as an absolute path because `XDG_RUNTIME_DIR` changes:

```sh
PARENT=/run/user/$UID/$WAYLAND_DISPLAY
nest() { env XDG_RUNTIME_DIR=/run/user/$UID/ctN WAYLAND_DISPLAY=$PARENT dbus-run-session -- "$@"; }
```

Inside the nested session (its terminal, or `--exit-with-session`/`exec` scripts), run:

```sh
# 1. What Captare detects (session, desktop, globals, backend chain, window source, overlay)
./target/debug/examples/smoke $SP/shot.png auto --no-capture
# 2. A screenshot through the auto chain (then each backend: wlr, ext, portal)
./target/debug/examples/smoke $SP/shot.png auto
# 3. The app with the overlay
./target/debug/captare --background &
./target/debug/captare capture region        # Esc must cancel; drag + Enter must save
./target/debug/captare capture active-window # file named after the focused app with %pn
./target/debug/captare capture window        # Pick Window: snapping where a list exists
./target/debug/captare record start          # portal dialog, then `record stop`
```

For unattended runs, `CAPTARE_TEST_OVERLAY_AUTOCONFIRM_MS=4000` (debug builds) confirms a
400×300 selection after 4 s.

## Per-Desktop Checklist

For every desktop: the detection line shows the expected desktop/chain/overlay (see the
matrix), the screenshot has the right size per monitor, the overlay covers each monitor
exactly (check the toolbar sits on the monitor under the pointer and selections line up
with the frozen image), Escape cancels, a drag + Enter saves an image of exactly the
dragged size × scale, and errors name the missing package.

| Desktop | Start nested | Extra checks |
|---|---|---|
| Sway | headless: `WLR_BACKENDS=headless WLR_RENDERER=pixman WLR_HEADLESS_OUTPUTS=2 sway -c test.conf` (`output HEADLESS-1 scale 1.25`, `output HEADLESS-2 transform 90`, `xwayland disable`, `exec` foot) | `--no-capture` lists foot with its rect; floating window first; fractional + rotated output |
| Hyprland | Hyprland 0.57 has no headless backend and needs `xdg_wm_base` v6 (sway 1.12 has 5): run it inside a headless `kwin_wayland --virtual --socket wl-host --exit-with-session=<script running Hyprland with WAYLAND_DISPLAY=wl-host>`, then `hyprctl output create headless` (twice) and `hyprctl eval 'hl.monitor({ output = "WAYLAND-1", disabled = true })'` (the nested window output stalls screencopy). Config is Lua (`hyprland.lua`) | windows on a special workspace are listed; `j/cursorpos` gives the cursor; `hl.monitor({ …, scale = 1.25 })`, `transform = 1` |
| niri | `nest niri` (config: `debug { dbus-interfaces-in-non-session-instances }` so the gnome portal works nested) | only floating windows have rects; Active Window works for a floating window; recording with `xdg-desktop-portal-gnome` (not nested: winit has no GBM device) |
| Wayfire | headless as sway, `wayfire -c test.ini` (`[output:HEADLESS-1] mode = 1920x1080` + `scale`, `transform = 90`; `[autostart]`) | without `ipc` plugin: names only; then add `plugins = ipc ipc-rules` (Wayfire ≥ 0.9: `ipc-rules`) and `WAYFIRE_SOCKET` set: rects (move views with `window-rules/configure-view`, geometry is output-local) |
| labwc | headless as sway, `labwc -C dir` (`rc.xml`, `autostart`, `environment`); no output config without `wlr-randr`/kanshi (two 1280×720 outputs at 1×) | foreign-toplevel names + active app for `%pn`; Active Window explains there are no positions |
| Qtile (Wayland) | `nest qtile start -b wayland` | as labwc |
| COSMIC | `nest cosmic-comp` (scale: edit `$XDG_STATE_HOME/cosmic-comp/outputs.ron` before starting) | chain starts with `ExtImageCopy`; screenshot correct (the winit output is `Flipped180`); rotated output (`cosmic-randr`) |
| GNOME | headless (no window): `gnome-shell --headless --wayland-display=wayland-gn --virtual-monitor 1600x900 --virtual-monitor 1280x1024` (scale: `gdctl set --logical-monitor --primary --monitor Meta-0 --scale 1.25 --logical-monitor --monitor Meta-1 --right-of Meta-0`); windowed: GNOME ≥ 49 `gnome-shell --devkit --wayland`, older `--nested --wayland` | overlay is a fullscreen window per monitor (`Overlay: Fullscreen`); Shell screenshot refused once, then portal; Pick Window / Active Window open the GNOME picker; recording through the portal |
| KDE (nested) | `env -u DISPLAY XDG_RUNTIME_DIR=/run/user/$UID/ctN dbus-run-session -- kwin_wayland --virtual --socket wl-nest --width 1600 --height 900 --output-count 2 --exit-with-session=./script.sh` | headless; `CAPTARE_OVERLAY=fullscreen` exercises the GNOME overlay path on KWin |

### X11 Window Managers

Start an X server nested in the Wayland session - `Xephyr :2 -screen 1600x900 -resizeable`
or a rootful Xwayland `Xwayland :2 -geometry 1600x900` - then the window manager on it,
and run Captare as an X11 client:

```sh
Xephyr :2 -screen 1600x900 &          # or: Xwayland :2 -geometry 1600x900 &
x11() { env -u WAYLAND_DISPLAY DISPLAY=:2 XDG_SESSION_TYPE=x11 XDG_RUNTIME_DIR=/run/user/$UID/ctN "$@"; }
x11 dbus-run-session -- bash -c 'i3 & sleep 1; xterm & exec bash'   # or openbox, bspwm, xfwm4, marco --replace, muffin --replace
```

Inside (with `XDG_CURRENT_DESKTOP` set to the desktop being imitated, e.g. `XFCE`, `MATE`,
`X-Cinnamon`, `i3`, `bspwm`, `LXDE`):

```sh
./target/debug/examples/smoke $SP/x.png auto                 # chain X11, list via EWMH
cargo test -p captare-capture -- --ignored live_ewmh         # only WITHOUT a window manager:
                                                             # the test publishes EWMH itself
./target/debug/captare --background &
./target/debug/captare capture region &
./target/debug/examples/x11probe overlays    # one override-redirect window per monitor, exact geometry
./target/debug/examples/x11probe focus       # input focus = the overlay window
./target/debug/examples/x11probe key 9       # Escape → capture cancelled
./target/debug/examples/x11probe drag 100 100 500 400; ./target/debug/examples/x11probe key 36   # Enter → 400×300 saved
```

Repeat with `echo 'Xft.dpi: 144' | xrdb -merge` (scale 1.5: overlay still covers the
screen, selections map to the right pixels) and, for compositing WMs, with and without
`picom` (`capture region-transparent` must fall back to a frozen screenshot without it).
`Xephyr -screen 1600x900 -screen 1280x1024 +xinerama` gives two Xinerama screens (RandR
still reports one output; Captare then uses the Xinerama screens) but Xephyr sends no
pointer input to the second one. For overlay tests on two monitors use one large screen
split with RandR monitors: `Xephyr :2 -screen 2304x800`, then
`xrandr --setmonitor A 1280/339x800/212+0+0 default` and
`xrandr --setmonitor B 1024/271x768/203+1280+0 none`. Qtile needs a short IPC socket path
(`qtile start -b x11 -s /run/user/$UID/ctN/qtile.sock`) when `XDG_CACHE_HOME` is long.

## What Was Verified on the Development Machine (KDE Plasma 6 Wayland)

- Detection, backend chains, window sources and overlay choice for every desktop in the
  matrix: unit tests (`desktop.rs`), plus IPC parsers (Hyprland, sway, niri, Wayfire),
  EWMH helpers, frame extents, X11/gpui DPI rule, output transforms, mixed-DPI crops.
- Real KDE session: KWin chain, KWin script window list, cursor.
- Nested headless `kwin_wayland --virtual`, two outputs: layer-shell overlay and the
  `CAPTARE_OVERLAY=fullscreen` fallback (one focused fullscreen window per output, capture
  saved).
- Rootful Xwayland inside that nested KWin, no window manager: X11 screenshot, the live
  EWMH test, `Xft.dpi` 96 and 144, overlay geometry and focus, Escape cancels, XTEST drag
  + Enter saves 400×300 (399×300 at 1.5×, integer logical rounding).
- Xephyr with real window managers (i3, Openbox, bspwm, xfwm4, Marco, Muffin, Qtile, none):
  see "Checked in nested Xephyr sessions" in [desktops.md](desktops.md#x11).
- Not run anywhere yet: real wlroots/Hyprland/niri/COSMIC/GNOME compositors, Wayland
  recording through a portal (it would open a dialog on the real desktop).

## Desktop Integration (Tray, Shortcuts, Notifications, Dialogs, Clipboard, Autostart)

### Extra Packages

| Purpose | Packages |
|---|---|
| Trays | `waybar` (SNI `tray` module, for Sway/Hyprland/niri/Wayfire/labwc), `stalonetray` or `trayer` (XEmbed-only, for i3/bspwm/Openbox), `polybar`, `tint2`, `snixembed` (to check SNI→XEmbed bridging does not double the icon), `gnome-shell-extension-appindicator` (GNOME) |
| Notification daemons | `mako` (wlroots), `dunst` (X11), `swaync` |
| Dialog fallbacks | `zenity`, `kdialog` (present on Plasma), `xdg-desktop-portal-gtk` (FileChooser for wlroots / Hyprland) |
| Openers | `xdg-utils` (present), `glib2` (`gio`, present) |
| Shortcut daemons | `sxhkd` (bspwm), `xfconf` (Xfce helper commands) |
| X11 test helpers | `xorg-xprop`, `xdotool` (send keys to check `XGrabKey`), `xclip` (read the clipboard of the nested X server) |

### Without Touching the Real Session

The integration paths can be exercised from this KDE session on a **private, empty
session bus** (no StatusNotifierWatcher, no notification daemon, no portal, nothing
activatable) and a **private rootful Xwayland**:

```sh
SP=/tmp/captare-int; mkdir -p $SP/svc /run/user/$UID/ctCI; chmod 700 /run/user/$UID/ctCI
cat > $SP/bus.conf <<EOF2
<busconfig><type>session</type><listen>unix:path=/run/user/$UID/ctCI/bus</listen>
<servicedir>$SP/svc</servicedir><policy context="default"><allow send_destination="*"/><allow own="*"/></policy></busconfig>
EOF2
dbus-daemon --config-file=$SP/bus.conf --nofork & DBUS=$!
# isolated config as in "Isolation" above (show_tray_icon = true for these checks)
env XDG_CONFIG_HOME=$SP/config XDG_DATA_HOME=$SP/data XDG_RUNTIME_DIR=/run/user/$UID/ctCI \
    WAYLAND_DISPLAY=/run/user/$UID/$WAYLAND_DISPLAY DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/$UID/ctCI/bus \
    RUST_LOG=captare=debug,captare_capture=debug ./target/debug/captare -b
kill $DBUS
```

Expect, without hanging: "StatusNotifierItem tray unavailable", "no notification
server … (logged once)", portal interfaces "not available"; after ~30 s the main window
and the one-time **No System Tray** window open (`$SP/data/captare/no-tray-hint-shown`
appears). `captare fullscreen` sent to that instance fails (no capture backend on the
empty bus) and its error opens in a window (`command: ShowMessage`). With
`general.hotkey_backend = "auto"` the log says the desktop has no GlobalShortcuts portal
immediately (no 120 s portal wait) and Hotkey Settings expands the shortcut helper.

XEmbed docking (plays a tray manager on its own X server):

```sh
Xwayland :97 -geometry 320x200 & X=$!
DISPLAY=:97 cargo test -p captare xembed -- --ignored
kill $X
```

### Per Desktop

| Desktop (nested as above) | Check |
|---|---|
| Sway + waybar (`tray` module) + mako | SNI icon appears, menu works; kill waybar → icon returns when it restarts. Hotkey Settings shows "Sway doesn't let apps register global shortcuts"; paste the `bindsym` lines into the nested config, `swaymsg reload`, press the key → capture. Without `xdg-desktop-portal-gtk`: Open file uses zenity. Copy a capture, close the window, paste in `foot` (`wl-paste`) |
| Sway with swaybar only, no mako | swaybar shows the SNI icon; error notifications open in a window |
| Hyprland + waybar | `bind = …, exec, captare …` lines work; the helper explains the portal assigns no keys |
| niri + waybar | `binds { … spawn … }` lines (paste into `config.kdl`, niri reloads); `spawn-at-startup` line in Settings → Start with the Desktop |
| Wayfire | `[command]` lines with `KEY_SYSRQ` for Print; `[autostart]` line |
| labwc / LXQt (Wayland) | `rc.xml` keybind lines, `labwc --reconfigure` |
| COSMIC | SNI icon in the panel's notification tray; RON shortcut lines; accent color follows Settings → Appearance |
| GNOME 48+ | no tray: one-time hint names the AppIndicator extension; with the extension: icon appears within 30 s of enabling (or at next start). Shortcuts through the portal dialog. Copy a capture and paste into a GNOME app (clipboard through Xwayland). Dark style + accent follow Settings |
| GNOME < 48 | helper shows GSettings commands; run them, check Settings → Keyboard → Custom Shortcuts lists "Captare: …" and existing custom shortcuts survive |
| Xfce (X11) | SNI with the Status Tray plugin; remove it and add the old Notification Area: XEmbed icon, right-click opens the popup menu, left click captures. Print taken by xfce4-screenshooter → helper lists "Print" as taken and shows `xfconf-query` lines. Dark theme (Greybird-dark) detected via xfconf |
| Cinnamon, MATE, Budgie (X11) | tray (SNI or XEmbed), GSettings helper lines, GTK theme name → dark/light, icon theme from GSettings |
| i3 + i3bar | XEmbed icon in i3bar; `tray_output none` → hint names `tray_output`; `bindsym` lines |
| bspwm + polybar (tray) or stalonetray | XEmbed icon, menu popup flips up near the bottom edge; sxhkd lines; WM detected from `_NET_WM_NAME` without `XDG_CURRENT_DESKTOP` |
| Openbox / LXDE (lxpanel) | XEmbed icon in lxpanel's System Tray; `rc.xml` keybind lines; Openbox `autostart` line |
| Qtile (X11 and Wayland) | `widget.Systray()` (XEmbed) / `widget.StatusNotifier()`; `Key(...)` lines; `startup_once` hook |

### Verified Here (KDE Plasma 6 Wayland)

- Unit tests: desktop/WM-name detection, dark-mode source precedence, INI/GVariant
  parsing, helper process timeouts, every shortcut format (exact output per format; the
  GSettings list-append script run with a fake `gsettings`), zenity/kdialog arguments,
  window-manager startup lines, workflow → command mapping, Plasma panel color.
- Private empty bus (above): no tray → fallback path, window opens after 30 s, one-time
  hint; no notification daemon → error shown in a window; no portal → GlobalShortcuts
  fails at once; no hang anywhere.
- Real session (read-only probes, isolated instance with the tray off): Settings portal
  version 2, `color-scheme` 1, accent read, Plasma notification server capabilities
  (`actions`, `body-markup`).
- XEmbed docking and right-click → menu command against a private rootful Xwayland.
- Not verifiable here (no other desktop installed): the GNOME Xwayland clipboard
  bridge, zenity/kdialog dialogs in practice, the XEmbed popup menu on a real X11 panel,
  pasting each helper snippet into its compositor.

## Verified Nested: niri, COSMIC, GNOME

Run on the development machine (Arch, KDE session) with niri 26.04 (winit window),
cosmic-comp 1.0 (winit window) and GNOME Shell 51.1 (`--headless`, two virtual
monitors), each in `dbus-run-session` with its own `XDG_RUNTIME_DIR`, `XDG_CONFIG_HOME`
(private dconf), `XDG_DATA_HOME` and permission store.

Setup notes:

- Set the private bus's **activation environment** before anything is activated
  (`dbus-update-activation-environment WAYLAND_DISPLAY=<nested> XDG_CURRENT_DESKTOP=…`
  as the first command inside `dbus-run-session`): otherwise portals and their backends
  are started with the parent's `WAYLAND_DISPLAY` (dialogs on the real desktop) and no
  desktop name (wrong backend). gnome-shell activates the portal at start-up.
- Input: `examples/wlinput` (virtual-keyboard + wlr-virtual-pointer) reaches clients on
  niri and COSMIC (no virtual pointer on COSMIC) but bypasses the compositors' own key
  bindings, so pasted shortcut lines are only validated (`niri validate`; cosmic-comp
  logs no `shortcuts custom config error`). GNOME has neither protocol: inject through
  `org.gnome.Mutter.RemoteDesktop` on the private bus (a client that keeps its session
  open; Mutter drops the first event after `Start`). Those keys go through Mutter, so
  GNOME's own shortcuts and launch tokens work. Without a ScreenCast stream only
  relative pointer motion is possible: move to the top-left corner with a large negative
  motion, then by the target position (turn off `org.gnome.desktop.interface
  enable-hot-corners` in the private dconf first, or the corner opens the overview).
- Screenshots of the nested output with `captare capture fullscreen -o …`: the portal's
  "Allow … to take screenshots?" dialog fails headless (no focused app), so pre-seed the
  private permission store (`PermissionStore.SetPermission screenshot true screenshot
  <app id> ['yes']`; the app id the portal sees comes from the caller's systemd scope,
  e.g. `app-<id>-<pid>.scope`).
- `examples/wlinput workspace [N]` lists or activates workspaces (ext-workspace-v1), e.g.
  to open a window on another COSMIC workspace and switch back.
- `examples/clipprobe` prints the clipboard through Captare's own code (data-control,
  or the X11 selection with `DISPLAY`/`XAUTHORITY` of the nested Xwayland on GNOME).
- No PipeWire is reachable from a private runtime dir, so recordings stop after the
  portal dialog; this checks the error path only.

Results:

| Check | niri | COSMIC | GNOME |
|---|---|---|---|
| Detection (`captare status`, About) | niri, `WlrScreencopy → Portal` (niri 26.04 has no ext-image-copy) | COSMIC, `ExtImageCopy → Portal` | GNOME, `Gnome` (Shell refuses, then portal), overlay Fullscreen |
| Screenshot | 1.5×: 1600×988 ✓; portal ✓ after one "Allow … to take screenshots?" | 1× and 1.5× ✓ | 2 monitors, 1× and 1.25 + 1× mixed ✓ (portal permission once) |
| Overlay | layer-shell, covers output, Escape ✓, region exact at 1.5× | as niri, 1.5× exact | one fullscreen window per monitor over the top bar, Escape/Enter ✓, region exact at 1.25×; action bar only on the selection's monitor |
| Windows / `%pn` | floating windows only; `%pn` ✓; Pick Window falls back to a region without positioned windows | `zcosmic_toplevel_info_v1` rectangles: Active Window 696×532 exact (app and CLI `-o`), `%pn` ✓, Pick Window snaps (highlight seen; no virtual pointer to click); a window on a hidden workspace (`wlinput workspace N`) is left out | GNOME screenshot UI for Active / Pick Window; Escape = cancelled |
| Tray | waybar ✓ (menu over D-Bus, re-registers after waybar restart) | waybar ✓ (cosmic-panel not installed); hint names the Notification Tray applet | hint names AppIndicator; extension enabled later → icon appears live |
| Notifications | mako ✓ (actions; Show in Folder opens Nautilus) | mako ✓ | Shell ✓ |
| Shortcuts | portal-gnome refuses → helper with KDL lines (valid merged into `binds {}`) | RON `custom` file parsed by cosmic-comp | portal needs `gnome-control-center` (not installed); GSettings lines applied to the private dconf twice: idempotent, existing entry kept |
| Clipboard | ✓ (CLI copy outlives the command) | ✓ | ✓ through Xwayland |
| File dialog / open | portal (Nautilus) ✓, Escape ✓; open folder ✓ | portal (COSMIC) ✓ | portal ✓; open folder ✓ |
| Recording | dialog ✓; niri cannot cast nested → error, no hang | dialog ✓ (keyboard) → error naming the package | dialog ✓ → no answer without PipeWire: gives up after 180 s |

## Verified Nested: Sway, Wayfire, labwc, Hyprland

Run headless (nothing on the real screen) with sway 1.12, Wayfire 0.11.0, labwc 0.20.3
(`WLR_BACKENDS=headless WLR_RENDERER=pixman`) and Hyprland 0.57.2 (inside a headless
`kwin_wayland --virtual`, see the table above), each in `dbus-run-session` with its own
`XDG_RUNTIME_DIR` and `XDG_CONFIG_HOME`/`DATA`/`CACHE` (so `captare` in a pasted binding
runs the test build with the test config), `PATH` starting with the test build.

Setup notes:

- `env -0 > file` from the compositor's own autostart (`exec`, `[autostart]`,
  `autostart`, `hl.on("hyprland.start", …)`) captures exactly the environment its
  children get; every check then runs with `env -i` + that file.
- `dbus-update-activation-environment WAYLAND_DISPLAY XDG_CURRENT_DESKTOP …` (never
  `--systemd`) from the autostart, before anything is activated.
- The private bus can activate every installed portal backend; with many installed,
  xdg-desktop-portal's start-up waits for them (`-cosmic` hangs without cosmic-comp).
  Captare's first portal call waits up to 25 s for it ("Waiting for the desktop
  portal…"); a `$XDG_CONFIG_HOME/xdg-desktop-portal/<desktop>-portals.conf`
  (`default=wlr;gtk`) still makes the start fast. GTK 4 dialogs (zenity, portal-gtk)
  crash on the pixman renderer with Vulkan; `GSK_RENDERER=cairo` in the session fixes that.
- Recording: a private `pipewire` + `wireplumber -p policy` (no hardware monitors) in the
  nested runtime dir; portal-wlr with `chooser_type=none` + `output_name=` in
  `$XDG_CONFIG_HOME/xdg-desktop-portal-wlr/config`, xdph with
  `screencopy { custom_picker_binary = <script printing [SELECTION]/screen:NAME> }` in
  `$XDG_CONFIG_HOME/hypr/xdph.conf`. Set `recording.output_dir` in the test config.
- Input: `examples/wlinput key|move|click|drag` (keys go through the compositors' own
  bindings on all four), `wlinput paste [MIME]` reads the nested clipboard. On Hyprland,
  pointer clicks injected right after creating the virtual pointer reached no client in
  this setup (use the auto-confirm hooks there).

| Check | Sway | Wayfire | labwc | Hyprland |
|---|---|---|---|---|
| Detection | Sway, `WlrScreencopy → ExtImageCopy → Portal`, window list Sway (was "KDE Plasma" before the vendor-global fix) | Wayfire; list WlrForeignToplevel, Wayfire with `ipc ipc-rules` | labwc, WlrForeignToplevel | Hyprland, list Hyprland, cursor ✓ |
| Screenshot (1.25× + 90° outputs) | ✓ 1920×1080 + 720×1280, stitched 2820×1600 | ✓ | ✓ (1× only) | ✓ |
| Overlay | layer-shell per output, Escape, drag + Enter = 500×375 for 400×300 at 1.25× | ✓ (crashed on Escape before the gpui keymap fix) | ✓ (select-only hook + Enter) | ✓ (`hyprctl layers`: one per output), Escape, hooks |
| Pick Window / Active Window | snapping ✓ / ✓ | with ipc ✓ / ✓; without: whole screen / error naming the plugins | no snapping / error | ✓ / ✓ (Active Monitor from the cursor) |
| `%pn` | app id ✓ | ✓ | ✓ | ✓ |
| Tray (waybar) | ✓, menu items run, waybar restart ✓, late waybar ✓; no tray: main window + hint | ✓ | ✓ | ✓ |
| Notifications | mako ✓; none: message window ✓ | dunst ✓ | swaync ✓ (found when it starts later); none ✓ | mako ✓ |
| Shortcut lines | `bindsym` (`sway -C`), keys run ✓ | `[command]`, reloaded on save, keys ✓ | `rc.xml`, `labwc --reconfigure`, keys ✓ | Lua `hl.bind` (`hyprctl reload`, `hyprctl binds`), keys ✓ |
| File dialog | portal-gtk ✓ (Escape no longer reports an error) | zenity fallback chosen (zenity itself crashes on pixman without `GSK_RENDERER=cairo`) | zenity ✓, Escape = cancelled | portal-gtk ✓ |
| Clipboard | CLI + task ✓ | ✓ | ✓ | ✓ |
| Recording 2 s | portal-wlr ✓ 1920×1080 | ✓ | ✓ | xdph ✓ (1920×1080 after the pixel-size fix; was 2400×1350) |


## Verified: Client-Side Decorations

GNOME Shell 51 headless (one 1600×900 virtual monitor, private bus/dconf, input through
`org.gnome.Mutter.RemoteDesktop`): main window, editor, History window, Image Effects,
After Capture, confirmation dialog and the tool windows (Image Resizer, Photo / Pixel
Editor, GIF Trimmer, Video Player, Background Remover, Analyze Image, Remote Storage
Browser, Inspect Window, Mouse Highlighter, QR Code, Hash Checker, Upload Text) show
Captare's title bar; drag-move, right-edge resize, maximize / restore (button and
double-click), minimize, close (dialogs answer "dismissed", Escape unchanged), the
window menu on right-click, Super+Left tiling (square tiled corners), light and dark
themes, and `button-layout` `close,minimize,maximize:appmenu` (buttons on the left).
Context menus still open at the pointer. KWin (nested, `--virtual`), Sway and labwc
(`WAYLAND_DEBUG`: `zxdg_toplevel_decoration_v1.configure(2)`, server-side) and X11 with
Openbox draw their own decorations and Captare none; Sway with `default_border none`
shows no decorations and no double drawing; X11 without a window manager has none.
