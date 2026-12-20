# Desktop Support

Captare picks its capture mechanisms per desktop at run time. The decisions are made in
`crates/captare-capture/src/desktop.rs` from the session type, the environment
(`XDG_CURRENT_DESKTOP`, `HYPRLAND_INSTANCE_SIGNATURE`, `SWAYSOCK`, `NIRI_SOCKET`,
`WAYFIRE_SOCKET`, `LABWC_PID`, …) and the Wayland globals the compositor advertises
(probed once, with a timeout). On Wayland the compositor's own globals win over
`XDG_CURRENT_DESKTOP`, so a nested or mislabelled session is still recognized.

To see what Captare chose on your desktop, open **About** (session and desktop) and
**Settings → Capture Backend** (backend in use), or run the diagnostic example:

```sh
cargo run -p captare-capture --example smoke -- /tmp/shot.png auto --no-capture
```

## Support Matrix

"Chain" is the order the `auto` screenshot backend tries; the first that works is kept.
Every probe has a timeout, and every failure names what is missing.

### Wayland

| Desktop | Screenshot chain | Overlay | Window list (snapping, Pick Window, Active Window, `%pn`) | Recording | Install |
|---|---|---|---|---|---|
| **KDE Plasma** (KWin) | KWin `ScreenShot2` → portal | layer-shell | KWin script: positions, stacking, cursor | ScreenCast portal + PipeWire | `xdg-desktop-portal-kde` (recording); KWin needs Captare's `.desktop` file (`X-KDE-DBUS-Restricted-Interfaces`) for `ScreenShot2` |
| **GNOME** (Mutter) | GNOME Shell `Screenshot` (allowed only for GNOME's own tools since GNOME 41; a refusal is remembered) → Screenshot portal | **fullscreen toplevel per monitor** (no layer-shell) | none - GNOME exposes no window list. Active Window and Pick Window open GNOME's screenshot UI through the portal (Escape there cancels); no snapping; `%pn` empty | ScreenCast portal | `xdg-desktop-portal-gnome` |
| **COSMIC** (cosmic-comp) | `ext-image-copy-capture` → wlr-screencopy (if offered) → portal | layer-shell | `ext-foreign-toplevel-list` + `zcosmic_toplevel_info_v1` (v2+): names, active window, rectangles per output (made global with xdg-output), windows on hidden workspaces left out (`ext-workspace`); no stacking order (the active window first) → snapping, Pick Window, Active Window (cropped from a screen grab), `%pn` | ScreenCast portal | `xdg-desktop-portal-cosmic` |
| **Hyprland** | wlr-screencopy → ext-image-copy-capture → portal | layer-shell | Hyprland IPC socket (`j/clients`, `j/monitors`, `j/cursorpos`): positions, special workspaces, floating/fullscreen order, cursor | ScreenCast portal | `xdg-desktop-portal-hyprland` |
| **Sway** | wlr-screencopy → ext-image-copy-capture → portal | layer-shell | sway IPC (`GET_TREE`): positions, floating above tiled; no cursor position (Active Monitor uses the focused window's monitor) | ScreenCast portal | `xdg-desktop-portal-wlr` |
| **niri** | wlr-screencopy → ext-image-copy-capture → portal | layer-shell | niri IPC (`Windows`, `Workspaces`, `Outputs`): positions from `layout.tile_pos_in_workspace_view`, which niri (26.04) reports **for floating windows only**; tiled windows are named (`%pn` works) but not snappable, Active Window on a tiled window errors, and Pick Window without any positioned window falls back to a region selection (the gnome portal has no picker on niri) | ScreenCast portal | `xdg-desktop-portal-gnome` (niri implements Mutter's screencast API) |
| **Wayfire** | wlr-screencopy → ext-image-copy-capture → portal | layer-shell | with the `ipc` + `ipc-rules` plugins (`plugins = … ipc ipc-rules`): `window-rules/list-views` (output-local positions, made global); without: `wlr-foreign-toplevel` names + active window, no snapping; Active Window says which plugins to add | ScreenCast portal | `xdg-desktop-portal-wlr` |
| **labwc** (also Budgie 10.10, LXQt-on-labwc) | wlr-screencopy → ext-image-copy-capture → portal | layer-shell | `wlr-foreign-toplevel`: names + active window, no positions → no snapping | ScreenCast portal | `xdg-desktop-portal-wlr` |
| **Qtile** (Wayland) | wlr-screencopy → portal | layer-shell | `wlr-foreign-toplevel` (names + active) | ScreenCast portal | `xdg-desktop-portal-wlr` |
| **LXQt** on KWin / Wayfire | as KDE / Wayfire (detected from the compositor) | | | | as the compositor |
| **Cinnamon** (Wayland, experimental) | portal | fullscreen toplevel | none | portal (if the backend implements ScreenCast) | `xdg-desktop-portal-xapp` |
| other Wayland | wlr-screencopy / ext-image-copy-capture if advertised → portal | layer-shell if advertised, else fullscreen | foreign-toplevel names if advertised | ScreenCast portal | the compositor's portal backend |

### X11

All X11 sessions use the same native mechanisms (EWMH is supported by every window
manager in the list):

| Desktop | Screenshot | Overlay | Window list | Recording |
|---|---|---|---|---|
| Xfce (xfwm4), Cinnamon (Muffin), MATE (Marco), Budgie ≤ 10.9, LXQt, LXDE / Openbox, i3, bspwm, Qtile (X11), GNOME on Xorg | X11 `GetImage` per RandR monitor, or per Xinerama screen when Xinerama knows more screens than RandR (+ XFixes cursor) | override-redirect window per monitor that takes the keyboard focus | EWMH: `_NET_CLIENT_LIST_STACKING`, else `_NET_CLIENT_LIST` ordered by the server stacking, else top-levels with `WM_STATE`; `_NET_ACTIVE_WINDOW`, `_NET_FRAME_EXTENTS` (else the X window border), `_GTK_FRAME_EXTENTS`, `WM_CLASS`, `_NET_WM_PID`, `_NET_WM_DESKTOP` | `captare-media` with GStreamer's `ximagesrc`: a region, the active window, or the bounding box of every monitor (+ PulseAudio/PipeWire-pulse audio through `pulsesrc`) |
| KDE Plasma on X11 | KWin `ScreenShot2` → X11 | same | EWMH (KWin script coordinates are device pixels on X11) | `captare-media` with `ximagesrc` |

Window manager notes:

- **Transparent region capture** needs a compositing manager on X11 (`_NET_WM_CM_S0` owner:
  xfwm4/Muffin/Marco/KWin compositing, picom). Without one (plain i3, Openbox, bspwm) the
  transparent capture uses a frozen screenshot instead of a black overlay.
- **i3 / bspwm**: the active window, list and frames come from EWMH. i3 publishes
  `_NET_FRAME_EXTENTS` for its title bar and border; bspwm draws its border as the X
  window border and publishes nothing, so that border is used as the frame.
- **Muffin (Cinnamon)** standalone in Xephyr composites through GL and every root
  `GetImage` (Captare's screenshots, and `x11grab` / `ximagesrc` recording) returns a blank screen there; not reproducible on
  real hardware, where the frame is read back normally.

**Checked in nested Xephyr sessions** (private D-Bus, `xdotool` input): no window manager,
i3 + i3bar, Openbox + tint2, bspwm + sxhkd + polybar, xfwm4 (compositor on/off, picom) +
stalonetray, Marco + stalonetray, Muffin + stalonetray (+ snixembed), Qtile (X11) with its
Systray, two monitors (RandR monitors and Xinerama), `Xft.dpi` 144 and `GDK_SCALE=2`:
detection (About; bspwm/Openbox/Qtile from `_NET_WM_NAME`), full-screen and per-monitor
capture, overlay per monitor with focus, Escape, drag + Enter, the auto-confirm hook,
window list, Pick Window, Active Window with frames, `%pn` from `WM_CLASS`, transparent
region with and without a compositor, x11grab recording (region, window, full screen).
At 1.5× a selection can be 1 px off (integer logical pixels). Xephyr's own `+xinerama`
mode with two `-screen`s delivers no pointer input to the second screen, so test
multi-monitor input with `xrandr --setmonitor` on one large screen instead.

## Scaling

- **Wayland**: per-output logical geometry from `xdg-output` (logical position and size)
  and the mode size; scale = mode width / logical width, so fractional scales (1.25, 1.5,
  1.75) and mixed-DPI layouts are exact. Rotated outputs: the buffer's transform is undone
  (wlr-screencopy gives the framebuffer in the output transform; ext-image-copy-capture
  reports it per frame). Captured images stay at each monitor's native resolution; a
  region spanning monitors is stitched at the highest scale it touches.
- **X11**: one scale for the whole screen, computed exactly like gpui does for its own
  windows so the overlay and the captured pixels line up: `GPUI_X11_SCALE_FACTOR` (number
  or `randr`), else `Xft.dpi / 96`, else the primary monitor's RandR DPI (quantised to
  twelfths, ≥ 1). `GDK_SCALE` is not read by gpui; desktops that scale with `GDK_SCALE`
  alone (no `Xft.dpi`) should also set `Xft.dpi` (most do: Xfce, Cinnamon and MATE write
  it when the scaling setting changes) or `GPUI_X11_SCALE_FACTOR`.

## Environment Overrides

| Variable | Effect |
|---|---|
| `CAPTARE_OVERLAY=fullscreen` / `layer-shell` | force the overlay surface kind on Wayland (e.g. a compositor whose layer-shell misbehaves) |
| `GPUI_X11_SCALE_FACTOR` | X11 UI and capture scale (shared with gpui) |
| Settings → Capture Backend | force one screenshot backend; only backends relevant to the session are offered |

## Known Limitations

- **GNOME (Wayland)**: no window list for applications at all, so no window snapping, and
  Active Window goes through the portal picker. GNOME may not give keyboard focus to a
  new window when Captare was not active (focus-stealing prevention): the overlay uses
  the xdg-activation token of a GlobalShortcuts activation or of a `captare <action>`
  launched with one (`XDG_ACTIVATION_TOKEN`); otherwise clicking the overlay focuses it.
  The recording bar is a normal undecorated window (placed by Mutter). Mutter offers no
  server-side decorations, so Captare **draws its own title bars** there (see
  "Window decorations" below).
- **Recording bar and outline**: both must stay out of the video. KDE Plasma 6.6 and later
  (Wayland) can leave windows out of a recording (KWin's `excludeFromCapture`, set by a short
  script), so they show as on Windows. On the other Wayland desktops with layer-shell the
  outline goes around a region, one pixel away from it, and full-screen recordings have none;
  the bar goes to a monitor that isn't recorded, or is left out. GNOME (Wayland) and X11 have no
  outline: Captare can't make a window there that lets the mouse through.
- **Opening animations (KDE)**: KWin zooms in every window whose type it doesn't know. Captare's
  layer-shell surfaces therefore use the namespace `utility` on KDE, the type that just
  appears; elsewhere their names start with `captare-`.
- **Window places (Wayland)**: windows open at the size they were left at everywhere, but
  a Wayland program can't choose or read where its windows are. On KDE Plasma a small KWin
  script, loaded while Captare runs, puts them back where they were. On the other Wayland
  desktops the compositor decides. X11 restores both.
- **Window decorations**: every normal window (main window, history, editor, tools,
  dialogs, task windows, Image Effects…) asks for server-side decorations
  (`xdg-decoration`). KDE, wlroots compositors (Sway, labwc, Wayfire, Hyprland), niri,
  COSMIC and X11 window managers grant them and nothing changes. Where the compositor
  leaves them to the client - GNOME/Mutter, Weston, any compositor without
  `xdg-decoration` - gpui reports client-side decorations and Captare draws a compact
  title bar (app icon, title, minimize / maximize-restore / close in the order of
  GNOME's `button-layout`, read from the Settings portal; drag to move, double-click to
  maximize, right-click for the window menu), a 1 px border, rounded top corners and
  6 px resize edges (none on tiled edges). The main window and the editor put the
  buttons into their own top bar. There is no drop shadow (popups and menus are placed
  in window coordinates, which a transparent shadow margin would offset). Overlays,
  pins, the ruler, the recording bar and menus stay undecorated. On X11 without a
  window manager windows have no decorations. `CAPTARE_CSD=client` asks for
  client-side decorations anywhere (to try them on KDE).
- **Portal screenshots** (GNOME, and niri/COSMIC when chosen) ask once "Allow … to take
  screenshots?" (xdg-desktop-portal's permission store); the first capture waits for
  that answer.
- **labwc / Qtile / river**: windows are named but not positioned: Active Window
  capture explains this and suggests Pick Window or a region.
- **COSMIC** reports no stacking order: where windows overlap, snapping prefers the
  active window, then the order COSMIC lists them in.
- **niri**: only floating windows have a position (niri's IPC gives none for tiled
  windows, even on screen); Active Window works for a floating window only.
- **Active Window on wlroots compositors, niri and COSMIC** is cropped out of a screen
  grab, so anything above the window (popups, other floating windows) is included.
- **An output that doesn't deliver a frame** (frozen, powered off, a nested output that
  stalls) no longer fails every capture: each output has its own 5 s deadline;
  full-screen and region grabs fill that output with black and log which one it was,
  and `monitor N` waits for its own output only (wlr-screencopy, ext-image-copy, KWin
  per screen, X11 per monitor).
- **Portal start-up**: when xdg-desktop-portal isn't running yet, the first portal call
  waits up to 25 s for it ("Waiting for the desktop portal…" in the log), always off
  the UI thread; with many backends installed its first start can take longer than the
  usual 3-5 s timeouts. A portal that doesn't answer in time is asked again next time
  instead of being remembered as missing.
- **Recording** on every Wayland desktop goes through the ScreenCast portal and needs
  `gst-plugin-pipewire` (with `gst-plugins-base`); the encoders come with Captare's media
  helper, `captare-media`. When the portal backend is missing, Captare's
  error names the package for the detected desktop.
- `ext-image-copy-capture`, the Hyprland/sway/niri/Wayfire IPC readers, foreign-toplevel
  lists (COSMIC's geometry and workspace filter included) and the GNOME fallback are covered by unit tests against recorded replies and by
  the detection tests. niri 26.04, cosmic-comp 1.0 and GNOME Shell 51 were run nested
  (see [desktop-testing.md](desktop-testing.md), "Verified nested"), and so were sway
  1.12, Wayfire 0.11, labwc 0.20 and Hyprland 0.57 (headless, below).
- **xdg-desktop-portal-hyprland** reports ScreenCast stream sizes in pixels (the spec and
  the other portals use logical sizes); Captare maps a stream whose size is a scaled
  monitor's pixel size back to that monitor, so recordings on a 1.25× monitor are
  1920×1080, not 2400×1350.

**Checked in nested headless wlroots / Hyprland sessions** (private D-Bus and runtime
dir; sway 1.12, Wayfire 0.11 with and without `ipc ipc-rules`, labwc 0.20 under
`WLR_BACKENDS=headless`; Hyprland 0.57 nested in a headless `kwin_wayland --virtual`
with two `hyprctl output create headless` outputs; keys and pointer from
`examples/wlinput.rs`): About shows the right desktop and backend; full screen and per
monitor capture with a 1.25× output and a 90°-rotated one (exact sizes, rotation
undone, `monitor-N` numbered left to right); one layer-shell overlay per output with the
exact geometry (`hyprctl layers`), keyboard focus (Escape cancels, Enter confirms), drag
+ Enter gives drag × scale, the auto-confirm and select-only hooks; Pick Window snapping
from sway / Wayfire / Hyprland IPC; Active Window (sway, Wayfire with ipc, Hyprland;
labwc and Wayfire without ipc explain why not); `%pn` from the app id; SNI in waybar's
tray and its dbusmenu (items run), no-tray fallback (main window + hint after 30 s, icon
when a bar appears later); notifications with mako, dunst and swaync, and the in-app
message window without a daemon; the helper's lines pasted into each compositor's config
(`sway -C` and a start with them, wayfire.ini reloaded on save, labwc
`--reconfigure`, `hyprctl reload` + `hyprctl binds`) and the keys run Captare; FileChooser
through portal-gtk (Escape cancels without an error) and the zenity fallback; Open folder
returns at once; clipboard (CLI and after-capture task) read back with data-control;
2 s recordings through xdg-desktop-portal-wlr and -hyprland (a private PipeWire +
`wireplumber -p policy`).

## Tray, Shortcuts, Notifications, Dialogs, Clipboard, Autostart

The desktop-integration side (tray icon, global shortcuts, notifications, file dialogs,
opening links/files, clipboard, autostart, theme). Desktop identification is the same
`desktop.rs` detection as above; on X11 with no environment hints (bspwm or Openbox from
`startx`) the window manager's `_NET_WM_NAME` fills in
(`crates/captare-capture/src/services.rs`, which also holds the bounded D-Bus / portal /
GSettings / xfconf probes: every D-Bus call times out after 3 s, every helper process
after 2 s, nothing blocks the UI thread).

**Mechanisms, best first, with their fallbacks:**

| Area | Mechanism | Fallback | When nothing works |
|---|---|---|---|
| Tray icon | StatusNotifierItem (`ksni`) | X11 only: XEmbed icon (`_NET_SYSTEM_TRAY_S<n>`), menu in a popup window | No "minimized to tray" start: the main window opens; a one-time window (and Settings) says how to get a tray on this desktop. Keeps probing for ~30 s after start (panels that start late), then every 10 s: a bar started or restarted later still gets the icon, and the "No System Tray" window closes by itself |
| Mono tray color | Plasma: `kdeglobals` `[Colors:Complementary]`; GNOME / Budgie: white (dark top bar) | light/dark from portal `color-scheme`, else GSettings / xfconf / GTK theme name | white |
| Global shortcuts | Wayland: GlobalShortcuts portal; X11: `XGrabKey` | Hotkey Settings → **Set Up Shortcuts in Your Desktop**: ready-to-paste lines for the detected desktop (any of 17 formats can be picked), built from the enabled workflows; Captare never writes these files | Keys taken by another X11 client are listed by name |
| Notifications | `org.freedesktop.Notifications`; buttons only with the `actions` capability, markup only with `body-markup`, image via the `image-path` hint (ignored by servers that don't show images) | - | Logged once; **error** notifications open in a window instead; Settings warns |
| File dialogs | FileChooser portal (probed first, cached) | `zenity` (GTK desktops) / `kdialog` (KDE, LXQt) | Error naming `xdg-desktop-portal-gtk` / `zenity` |
| Open link / file | OpenURI portal (30 s timeout) | `xdg-open` → `gio open` → `kde-open` | Error naming `xdg-utils` |
| Open folder / reveal in file manager | The file manager from Settings → File Manager, else the default for `inode/directory` (`mimeapps.list`). When that one runs (or is the only `.service` that can start it) it gets `org.freedesktop.FileManager1.ShowFolders` / `ShowItems`: instant, and the file is selected. A picked one that isn't running is started from its desktop entry | portal OpenURI / `OpenDirectory` (starts the default) → `xdg-open` / `gio open` | as above |
| Raising a window (tray click, second `captare`) | xdg-activation token from the panel (`ProvideXdgActivationToken`, Plasma) or `XDG_ACTIVATION_TOKEN` | plain activate (the compositor may only flash the taskbar entry) | - |
| Clipboard | Wayland: `ext-data-control-v1` / `wlr-data-control` (wl-clipboard-rs); X11: own selection owner (INCR) | Wayland without data-control (GNOME/Mutter): the X11 selection through Xwayland, which Mutter shares with Wayland apps | Error naming the missing protocol. The CLI hands copies to a detached helper (`captare __clipboard-serve`), so they outlive the command |
| Autostart | `~/.config/autostart/io.github.captare.Captare.desktop` (`--background`) | Window managers: Settings → Start with the Desktop shows the line for their own startup file, with Copy | - |
| Theme | Plasma: `kdeglobals` scheme + accent; else portal `color-scheme` (live) + `accent-color` | portal "no preference" / no portal: GNOME & Cinnamon `color-scheme`, GTK theme name (GSettings, xfconf, `GTK_THEME`, `settings.ini`), `gtk-application-prefer-dark-theme` | light |
| Icon theme ("System") | Plasma `kdeglobals` | GSettings (GNOME, Budgie, Cinnamon, MATE), xfconf (Xfce), GTK `settings.ini` | Breeze if installed, else built-in icons |

**Per desktop** (✓ works natively, ◐ through a fallback or with a package/setting, ✗ not
possible for an app; "lines" = the shortcut helper's format):

| Desktop | Tray | Global shortcuts | Notifications | File dialog | Clipboard | Autostart |
|---|---|---|---|---|---|---|
| KDE Plasma (Wayland/X11) | ✓ SNI | ✓ portal (KGlobalAccel) / ✓ XGrabKey | ✓ | ✓ portal | ✓ data-control / ✓ X11 | ✓ XDG |
| GNOME 48+ (Wayland) | ◐ needs AppIndicator extension (`gnome-shell-extension-appindicator`; picked up live when enabled) | ✓ portal (approval dialog from `gnome-control-center`) | ✓ | ✓ portal | ◐ via Xwayland (no data-control) | ✓ XDG |
| GNOME < 48 / GNOME on X11 | as above | ◐ lines (GSettings custom shortcuts) / ✓ XGrabKey | ✓ | ✓ portal | ◐ Xwayland / ✓ X11 | ✓ XDG |
| COSMIC | ✓ SNI | ◐ lines (RON `custom` shortcuts; no GlobalShortcuts portal yet) | ✓ | ✓ portal | ✓ data-control | ✓ XDG |
| Hyprland | ◐ SNI with a bar tray (waybar `tray`, Noctalia, ironbar) | ◐ lines: `hl.bind("CTRL + Print", hl.dsp.exec_cmd("captare region"))` for `hyprland.lua` (current Hyprland), `bind = …, exec, captare …` for `hyprland.conf` (older); the portal registers but assigns no keys | ◐ needs a daemon (mako, dunst, swaync, Noctalia) | ◐ portal needs `xdg-desktop-portal-gtk` (hyprland's has no FileChooser), else zenity | ✓ data-control | ◐ `hl.on("hyprland.start", …)` (Lua) / `exec-once` line |
| niri | ◐ SNI with a bar tray | ◐ lines (KDL `binds`) | ◐ daemon | ✓ portal (gnome backend) / zenity | ✓ data-control | ◐ `spawn-at-startup` line |
| Sway | ◐ swaybar/waybar tray | ◐ lines (`bindsym`) | ◐ daemon | ◐ `xdg-desktop-portal-gtk` or zenity | ✓ data-control | ◐ `exec` line |
| Wayfire | ◐ bar tray (waybar; wf-panel has none) | ◐ lines (`[command]`) | ◐ daemon | ◐ portal-gtk or zenity | ✓ data-control | ◐ `[autostart]` line |
| labwc (and LXQt / Budgie 10.10 Wayland) | ◐ panel/bar tray (LXQt panel ✓) | ◐ lines (`rc.xml` keybind) | ◐ daemon (LXQt ✓) | ◐ portal-gtk/-lxqt or zenity/kdialog | ✓ data-control | ◐ `autostart` line (LXQt session: ✓ XDG) |
| Qtile (Wayland) | ◐ `widget.StatusNotifier()` | ◐ lines (`Key(...)`) | ◐ daemon | ◐ portal-gtk or zenity | ✓ data-control | ◐ `startup_once` hook |
| Xfce | ✓ SNI (Status Tray plugin) / ◐ XEmbed | ✓ XGrabKey (◐ lines: `xfconf-query`, e.g. when Print is taken) | ✓ xfce4-notifyd | ◐ portal-gtk or zenity | ✓ X11 | ✓ XDG |
| Cinnamon | ✓ SNI with `xapp-sn-watcher` / ◐ XEmbed | ✓ XGrabKey (◐ lines: GSettings) | ✓ | ✓ portal-xapp/gtk | ✓ X11 | ✓ XDG |
| Budgie (X11) | ✓ SNI / ◐ XEmbed | ✓ XGrabKey (◐ lines: GSettings) | ✓ | ✓ portal-gtk | ✓ X11 | ✓ XDG |
| MATE | ◐ SNI with Ayatana indicator applet / ◐ XEmbed notification area | ✓ XGrabKey (◐ lines: GSettings) | ✓ | ◐ portal-gtk or zenity | ✓ X11 | ✓ XDG |
| LXQt (X11) | ✓ SNI | ✓ XGrabKey (◐ lines: `globalkeyshortcuts.conf`) | ✓ lxqt-notificationd | ◐ portal-lxqt/-kde or kdialog/zenity | ✓ X11 | ✓ XDG |
| LXDE / Openbox | ◐ XEmbed (lxpanel System Tray, tint2 ✓) | ✓ XGrabKey (◐ lines: `rc.xml`) | ◐ daemon | ◐ zenity | ✓ X11 | ✓ XDG (LXDE) / ◐ `autostart` line (Openbox) |
| i3 | ◐ XEmbed (i3bar `tray_output` ✓) | ✓ XGrabKey (◐ lines: `bindsym` ✓) | ◐ daemon (dunst ✓) | ◐ zenity | ✓ X11 | ◐ `exec` line |
| bspwm | ◐ XEmbed (polybar ✓, tint2, stalonetray ✓) | ✓ XGrabKey (◐ lines: sxhkd ✓) | ◐ daemon | ◐ zenity | ✓ X11 | ◐ `bspwmrc` line |
| Qtile (X11) | ◐ XEmbed `widget.Systray()` ✓ | ✓ XGrabKey (◐ lines ✓) | ◐ daemon | ◐ zenity | ✓ X11 | ◐ `startup_once` hook |

Notes:

- **Hyprland's GlobalShortcuts portal** registers shortcuts but binds no keys until the
  user adds `global` binds, so the helper's `exec` binds are offered (and expanded) there.
- **Hyprland's config moved to Lua** (`~/.config/hypr/hyprland.lua`, `hl.bind(…)`; 0.57
  creates it on first start and ignores `hyprland.conf`). The helper and Start with the
  Desktop use the Lua form when Hyprland was started with a `.lua` config (`HYPRLAND_CMD`),
  or `hyprland.lua` exists, or no config exists yet; the `hyprland.conf` format stays
  selectable as "Hyprland (hyprland.conf)".
- **Wayfire** binds by evdev key code: the Print Screen key is `KEY_SYSRQ` (`KEY_PRINT`
  is a different, rare key), which is what the helper writes.
- The **GNOME / Cinnamon** helper commands append to the custom-shortcut list without
  dropping existing entries and are idempotent (unit-tested by running the script with a
  fake `gsettings`).
- **systemd user service** for autostart was evaluated and left out: it only starts with
  `graphical-session.target`, i.e. on exactly the sessions that already run XDG autostart
  (Plasma, GNOME, COSMIC, uwsm-managed compositors); window managers started from a
  display manager or `startx` never reach it.
- The XEmbed popup menu is an override-redirect window without keyboard focus: it closes
  when the pointer has been outside it for ~1 s, after an item runs, or on another click on
  the icon. Submenus open in place with a back row.
- **Checked nested (X11)**: XEmbed docking into i3bar, tint2, polybar, stalonetray and
  Qtile's Systray, also when the tray starts after Captare (even after the 30 s probe: the
  icon appears when a tray shows up) and when the tray restarts; SNI through snixembed
  (one icon); left click = region, middle = main window, right = popup menu (flips up at
  the bottom edge, submenus, closes on leaving); monochrome icon. XGrabKey shortcuts fire
  and keys already grabbed are named (i3 `Print`, Marco `Print`/`Alt+Print`, sxhkd);
  pasted helper lines were checked with `i3 -C` + a keypress, Openbox `rc.xml` + a
  keypress, sxhkd + a keypress, Qtile `py_compile` + a keypress, `xfconf-query`
  (accepted; the keys are run by xfsettingsd, not installed here) and the Cinnamon
  GSettings script against a private dconf (idempotent, keeps existing entries). The MATE
  lines were not run (`mate-control-center` schemas not installed). dunst notifications,
  the no-daemon error window, the zenity file dialog without a portal, xfconf theme →
  dark/light, and the clipboard (read back with `xclip` after the CLI exited).
