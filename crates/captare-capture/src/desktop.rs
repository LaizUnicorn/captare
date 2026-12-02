//! Which desktop / compositor Captare runs on, and which mechanism it uses there for
//! screenshots, the capture overlay, the window list and recording.
//!
//! Everything here is pure (environment variables and the advertised Wayland globals go
//! in, decisions come out), so the choices are unit-tested for every supported desktop.
//! The live probes that feed it live in `linux/` and are cached.

use captare_core::config::CaptureBackend;

/// The graphical session type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionKind {
    Wayland,
    X11,
    Windows,
    MacOs,
}

/// The compositor / window manager family that decides which capture mechanisms exist.
///
/// On Wayland this is the compositor (Budgie 10.10 and LXQt on labwc report `Labwc`);
/// on X11 it is the desktop or window manager.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Desktop {
    /// KDE Plasma (KWin), Wayland or X11.
    Kde,
    /// GNOME (Mutter), Wayland or X11. Also Mutter forks on Wayland (Cinnamon/Muffin).
    Gnome,
    /// COSMIC (cosmic-comp, Smithay).
    Cosmic,
    Hyprland,
    Sway,
    /// niri (Smithay).
    Niri,
    /// Wayfire (wlroots).
    Wayfire,
    /// labwc (wlroots); also the Wayland session of Budgie 10.10 and LXQt.
    Labwc,
    /// Qtile (Wayland mode uses wlroots; X11 mode is a plain EWMH window manager).
    Qtile,
    River,
    /// Another wlroots-based compositor.
    Wlroots,
    /// Cinnamon (Muffin). X11 by default.
    Cinnamon,
    /// Budgie (X11 up to 10.9).
    Budgie,
    Xfce,
    Mate,
    Lxqt,
    Lxde,
    Openbox,
    I3,
    Bspwm,
    Other,
}

impl Desktop {
    /// Human readable name for diagnostics and the About page.
    pub fn name(self) -> &'static str {
        match self {
            Desktop::Kde => "KDE Plasma",
            Desktop::Gnome => "GNOME",
            Desktop::Cosmic => "COSMIC",
            Desktop::Hyprland => "Hyprland",
            Desktop::Sway => "Sway",
            Desktop::Niri => "niri",
            Desktop::Wayfire => "Wayfire",
            Desktop::Labwc => "labwc",
            Desktop::Qtile => "Qtile",
            Desktop::River => "river",
            Desktop::Wlroots => "wlroots compositor",
            Desktop::Cinnamon => "Cinnamon",
            Desktop::Budgie => "Budgie",
            Desktop::Xfce => "Xfce",
            Desktop::Mate => "MATE",
            Desktop::Lxqt => "LXQt",
            Desktop::Lxde => "LXDE",
            Desktop::Openbox => "Openbox",
            Desktop::I3 => "i3",
            Desktop::Bspwm => "bspwm",
            Desktop::Other => "unknown desktop",
        }
    }

    /// wlroots-family compositors: wlr-screencopy, layer-shell and foreign-toplevel.
    pub fn is_wlroots_like(self) -> bool {
        matches!(self, Desktop::Hyprland | Desktop::Sway | Desktop::Wayfire | Desktop::Labwc | Desktop::Qtile | Desktop::River | Desktop::Wlroots)
    }
}

/// Wayland globals that matter for capture, from the compositor's registry.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WaylandGlobals {
    pub layer_shell: bool,
    pub wlr_screencopy: bool,
    /// `ext_image_copy_capture_manager_v1` + `ext_output_image_capture_source_manager_v1`.
    pub ext_image_copy: bool,
    pub xdg_output: bool,
    pub wlr_foreign_toplevel: bool,
    pub ext_foreign_toplevel_list: bool,
    /// `zcosmic_toplevel_info_v1` (COSMIC's state and geometry for ext-foreign-toplevel handles).
    pub cosmic_toplevel_info: bool,
    /// The compositor identified from its private globals, if any.
    pub vendor: Option<Desktop>,
}

impl WaylandGlobals {
    /// Build from the interface names in the registry.
    pub fn from_interfaces<'a>(names: impl IntoIterator<Item = &'a str>) -> WaylandGlobals {
        let mut g = WaylandGlobals::default();
        let (mut ext_copy, mut ext_source) = (false, false);
        for n in names {
            match n {
                "zwlr_layer_shell_v1" => g.layer_shell = true,
                "zwlr_screencopy_manager_v1" => g.wlr_screencopy = true,
                "ext_image_copy_capture_manager_v1" => ext_copy = true,
                "ext_output_image_capture_source_manager_v1" => ext_source = true,
                "zxdg_output_manager_v1" => g.xdg_output = true,
                "zwlr_foreign_toplevel_manager_v1" => g.wlr_foreign_toplevel = true,
                "ext_foreign_toplevel_list_v1" => g.ext_foreign_toplevel_list = true,
                "zcosmic_toplevel_info_v1" => g.cosmic_toplevel_info = true,
                _ => {}
            }
            // Not `org_kde_kwin_*`: niri, sway, Hyprland, Wayfire, labwc and cosmic-comp
            // advertise `org_kde_kwin_server_decoration_manager` / `_blur_manager` too.
            let vendor = if n.starts_with("org_kde_plasma_") || n.starts_with("kde_output_device") {
                Some(Desktop::Kde)
            } else if n == "gtk_shell1" {
                Some(Desktop::Gnome)
            } else if n.starts_with("zcosmic_") || n.starts_with("cosmic_") {
                Some(Desktop::Cosmic)
            } else if n.starts_with("hyprland_") {
                Some(Desktop::Hyprland)
            } else {
                None
            };
            if g.vendor.is_none() {
                g.vendor = vendor;
            }
        }
        g.ext_image_copy = ext_copy && ext_source;
        g
    }
}

/// Session type from the environment: Wayland when a Wayland display is set (or the
/// session says so), X11 otherwise.
pub fn detect_session(var: &dyn Fn(&str) -> Option<String>) -> SessionKind {
    let set = |k: &str| var(k).is_some_and(|v| !v.is_empty());
    if set("WAYLAND_DISPLAY") || (var("XDG_SESSION_TYPE").as_deref() == Some("wayland") && !set("DISPLAY")) {
        SessionKind::Wayland
    } else {
        SessionKind::X11
    }
}

/// Map one `XDG_CURRENT_DESKTOP` / `DESKTOP_SESSION` token to a desktop.
fn desktop_token(t: &str) -> Option<Desktop> {
    let t = t.trim().to_ascii_lowercase();
    Some(match t.as_str() {
        "kde" | "plasma" | "plasmawayland" | "plasmax11" => Desktop::Kde,
        "gnome" | "gnome-classic" | "gnome-flashback" | "unity" | "ubuntu" | "pop" => Desktop::Gnome,
        "cosmic" => Desktop::Cosmic,
        "hyprland" => Desktop::Hyprland,
        "sway" => Desktop::Sway,
        "niri" => Desktop::Niri,
        "wayfire" => Desktop::Wayfire,
        "labwc" => Desktop::Labwc,
        "qtile" => Desktop::Qtile,
        "river" => Desktop::River,
        "wlroots" => Desktop::Wlroots,
        "x-cinnamon" | "cinnamon" | "cinnamon-wayland" => Desktop::Cinnamon,
        "budgie" | "budgie-desktop" => Desktop::Budgie,
        "xfce" | "xfce4" => Desktop::Xfce,
        "mate" => Desktop::Mate,
        "lxqt" => Desktop::Lxqt,
        "lxde" => Desktop::Lxde,
        "openbox" => Desktop::Openbox,
        "i3" | "i3wm" => Desktop::I3,
        "bspwm" => Desktop::Bspwm,
        _ => return None,
    })
}

/// Identify the desktop from the environment and (on Wayland) the registry.
///
/// Wayland: the compositor's private globals are the most reliable signal (an inherited
/// `XDG_CURRENT_DESKTOP=KDE` in a nested sway is wrong, its registry is not), then the
/// compositor's own IPC variables, then `XDG_CURRENT_DESKTOP`.
pub fn detect_desktop(session: SessionKind, var: &dyn Fn(&str) -> Option<String>, globals: Option<&WaylandGlobals>) -> Desktop {
    let set = |k: &str| var(k).is_some_and(|v| !v.is_empty());
    let tokens: Vec<Desktop> = ["XDG_CURRENT_DESKTOP", "XDG_SESSION_DESKTOP", "DESKTOP_SESSION"]
        .iter()
        .filter_map(|k| var(k))
        .flat_map(|v| v.split(':').filter_map(desktop_token).collect::<Vec<_>>())
        .collect();
    let first_token = tokens.first().copied();
    match session {
        SessionKind::Wayland => {
            if let Some(v) = globals.and_then(|g| g.vendor) {
                // A Mutter fork (Cinnamon's Muffin) advertises gtk_shell1 too.
                return if v == Desktop::Gnome && first_token == Some(Desktop::Cinnamon) { Desktop::Cinnamon } else { v };
            }
            if set("HYPRLAND_INSTANCE_SIGNATURE") {
                return Desktop::Hyprland;
            }
            if set("NIRI_SOCKET") {
                return Desktop::Niri;
            }
            if set("SWAYSOCK") {
                return Desktop::Sway;
            }
            if set("WAYFIRE_SOCKET") {
                return Desktop::Wayfire;
            }
            if set("LABWC_PID") {
                return Desktop::Labwc;
            }
            match first_token {
                // A desktop shell on top of some compositor: decide by the compositor.
                Some(Desktop::Budgie | Desktop::Lxqt | Desktop::Xfce | Desktop::Mate | Desktop::Lxde) | None => {
                    if globals.is_some_and(|g| g.wlr_screencopy || g.layer_shell) {
                        Desktop::Wlroots
                    } else {
                        first_token.unwrap_or(Desktop::Other)
                    }
                }
                Some(d) => d,
            }
        }
        _ => {
            if let Some(d) = first_token {
                return d;
            }
            if set("KDE_FULL_SESSION") {
                Desktop::Kde
            } else if set("GNOME_DESKTOP_SESSION_ID") {
                Desktop::Gnome
            } else if set("I3SOCK") {
                Desktop::I3
            } else {
                Desktop::Other
            }
        }
    }
}

/// Screenshot backends to try for `CaptureBackend::Auto`, best first. Every chain ends
/// in a mechanism that needs nothing beyond the session (X11) or the portal.
pub fn screenshot_chain(session: SessionKind, desktop: Desktop, g: &WaylandGlobals) -> Vec<CaptureBackend> {
    let mut chain = Vec::new();
    match session {
        SessionKind::Wayland => {
            match desktop {
                Desktop::Kde => chain.push(CaptureBackend::Kwin),
                Desktop::Gnome => chain.push(CaptureBackend::Gnome),
                _ => {}
            }
            // COSMIC only offers ext-image-copy-capture; elsewhere wlr-screencopy is the
            // older, more widely tested protocol.
            if desktop == Desktop::Cosmic {
                if g.ext_image_copy {
                    chain.push(CaptureBackend::ExtImageCopy);
                }
                if g.wlr_screencopy {
                    chain.push(CaptureBackend::WlrScreencopy);
                }
            } else {
                if g.wlr_screencopy {
                    chain.push(CaptureBackend::WlrScreencopy);
                }
                if g.ext_image_copy {
                    chain.push(CaptureBackend::ExtImageCopy);
                }
            }
            if desktop != Desktop::Gnome {
                chain.push(CaptureBackend::Portal);
            }
        }
        SessionKind::X11 => {
            if desktop == Desktop::Kde {
                chain.push(CaptureBackend::Kwin);
            }
            chain.push(CaptureBackend::X11);
        }
        SessionKind::Windows | SessionKind::MacOs => {}
    }
    chain
}

/// Backends worth offering in Settings for this session (the current choice is always
/// kept by the caller even when it is not listed).
pub fn relevant_backends(session: SessionKind, desktop: Desktop, g: &WaylandGlobals) -> Vec<CaptureBackend> {
    let mut v = vec![CaptureBackend::Auto];
    match session {
        SessionKind::Wayland => {
            if desktop == Desktop::Kde {
                v.push(CaptureBackend::Kwin);
            }
            if matches!(desktop, Desktop::Gnome | Desktop::Cinnamon) {
                v.push(CaptureBackend::Gnome);
            }
            if g.wlr_screencopy {
                v.push(CaptureBackend::WlrScreencopy);
            }
            if g.ext_image_copy {
                v.push(CaptureBackend::ExtImageCopy);
            }
            v.push(CaptureBackend::Portal);
        }
        SessionKind::X11 => {
            if desktop == Desktop::Kde {
                v.push(CaptureBackend::Kwin);
            }
            v.push(CaptureBackend::X11);
        }
        SessionKind::Windows | SessionKind::MacOs => {}
    }
    v
}

/// Where the window list (window snapping, Pick Window, Active Window, `%pn`) comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowSource {
    /// A short-lived KWin script (positions, stacking, cursor).
    KwinScript,
    /// Hyprland's IPC socket (`j/clients`).
    Hyprland,
    /// sway's i3-compatible IPC socket (`GET_TREE`).
    Sway,
    /// niri's IPC socket (`Windows`); positions only for windows niri lays out on screen.
    Niri,
    /// Wayfire's `ipc` plugin (`window-rules/list-views`).
    Wayfire,
    /// `zwlr_foreign_toplevel_manager_v1`: names and the active window, no positions.
    WlrForeignToplevel,
    /// `ext_foreign_toplevel_list_v1`: names only.
    ExtToplevelList,
    /// COSMIC: `ext_foreign_toplevel_list_v1` + `zcosmic_toplevel_info_v1` (v2+): names,
    /// the active window and rectangles (no stacking order; the active window first).
    CosmicToplevel,
    /// EWMH on X11 (`_NET_CLIENT_LIST_STACKING`, `_NET_ACTIVE_WINDOW`).
    Ewmh,
    /// Nothing (GNOME on Wayland).
    None,
}

impl WindowSource {
    /// Whether the source reports window rectangles (needed for snapping and for
    /// cropping the active window out of a screen grab).
    pub fn has_geometry(self) -> bool {
        matches!(self, WindowSource::KwinScript | WindowSource::Hyprland | WindowSource::Sway | WindowSource::Niri | WindowSource::Wayfire | WindowSource::CosmicToplevel | WindowSource::Ewmh)
    }
}

pub fn window_source(session: SessionKind, desktop: Desktop, var: &dyn Fn(&str) -> Option<String>, g: &WaylandGlobals) -> WindowSource {
    let set = |k: &str| var(k).is_some_and(|v| !v.is_empty());
    match session {
        SessionKind::X11 => WindowSource::Ewmh,
        SessionKind::Wayland => {
            let ipc = match desktop {
                Desktop::Kde => Some(WindowSource::KwinScript),
                Desktop::Gnome | Desktop::Cinnamon => return WindowSource::None,
                Desktop::Hyprland if set("HYPRLAND_INSTANCE_SIGNATURE") => Some(WindowSource::Hyprland),
                Desktop::Sway if set("SWAYSOCK") => Some(WindowSource::Sway),
                Desktop::Niri if set("NIRI_SOCKET") => Some(WindowSource::Niri),
                Desktop::Wayfire if set("WAYFIRE_SOCKET") => Some(WindowSource::Wayfire),
                _ => None,
            };
            ipc.unwrap_or(if g.cosmic_toplevel_info && g.ext_foreign_toplevel_list {
                WindowSource::CosmicToplevel
            } else if g.wlr_foreign_toplevel {
                WindowSource::WlrForeignToplevel
            } else if g.ext_foreign_toplevel_list {
                WindowSource::ExtToplevelList
            } else {
                WindowSource::None
            })
        }
        SessionKind::Windows | SessionKind::MacOs => WindowSource::None,
    }
}

/// How the full-screen capture overlay is put on screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverlaySurface {
    /// A `zwlr_layer_shell_v1` surface on the overlay layer, one per output.
    LayerShell,
    /// A fullscreen `xdg_toplevel` per output (compositors without layer-shell: GNOME).
    Fullscreen,
    /// An override-redirect X11 window per monitor, focused on map.
    X11OverrideRedirect,
    /// Native popup windows (Windows, macOS).
    Native,
}

/// `CAPTARE_OVERLAY=layer-shell|fullscreen` overrides the automatic choice on Wayland
/// (e.g. for a compositor whose layer-shell is broken).
pub fn overlay_surface(session: SessionKind, g: &WaylandGlobals, override_: Option<&str>) -> OverlaySurface {
    match session {
        SessionKind::Wayland => match override_ {
            Some("fullscreen") => OverlaySurface::Fullscreen,
            Some("layer-shell") => OverlaySurface::LayerShell,
            _ if g.layer_shell => OverlaySurface::LayerShell,
            _ => OverlaySurface::Fullscreen,
        },
        SessionKind::X11 => OverlaySurface::X11OverrideRedirect,
        SessionKind::Windows | SessionKind::MacOs => OverlaySurface::Native,
    }
}

/// The xdg-desktop-portal backend package (Arch / CachyOS names) that provides the
/// Screenshot and ScreenCast portals on `desktop`.
pub fn portal_package(desktop: Desktop) -> &'static str {
    match desktop {
        Desktop::Kde => "xdg-desktop-portal-kde",
        // niri implements Mutter's screencast D-Bus API for the GNOME portal backend.
        Desktop::Gnome | Desktop::Niri => "xdg-desktop-portal-gnome",
        Desktop::Cosmic => "xdg-desktop-portal-cosmic",
        Desktop::Hyprland => "xdg-desktop-portal-hyprland",
        Desktop::Cinnamon => "xdg-desktop-portal-xapp",
        Desktop::Sway | Desktop::Wayfire | Desktop::Labwc | Desktop::Qtile | Desktop::River | Desktop::Wlroots | Desktop::Budgie | Desktop::Lxqt => {
            "xdg-desktop-portal-wlr"
        }
        _ => "the xdg-desktop-portal backend for your desktop",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let m: HashMap<String, String> = pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        move |k: &str| m.get(k).cloned()
    }

    fn globals(names: &[&str]) -> WaylandGlobals {
        WaylandGlobals::from_interfaces(names.iter().copied())
    }

    const WLR: &[&str] = &["wl_compositor", "zwlr_layer_shell_v1", "zwlr_screencopy_manager_v1", "zxdg_output_manager_v1", "zwlr_foreign_toplevel_manager_v1"];

    struct Case {
        name: &'static str,
        env: &'static [(&'static str, &'static str)],
        globals: &'static [&'static str],
        desktop: Desktop,
        chain: &'static [CaptureBackend],
        windows: WindowSource,
        overlay: OverlaySurface,
    }

    use CaptureBackend as B;

    const CASES: &[Case] = &[
        Case {
            name: "KDE Wayland",
            env: &[("WAYLAND_DISPLAY", "wayland-0"), ("XDG_CURRENT_DESKTOP", "KDE"), ("KDE_FULL_SESSION", "true")],
            globals: &["org_kde_kwin_blur_manager", "org_kde_plasma_shell", "zwlr_layer_shell_v1", "zxdg_output_manager_v1"],
            desktop: Desktop::Kde,
            chain: &[B::Kwin, B::Portal],
            windows: WindowSource::KwinScript,
            overlay: OverlaySurface::LayerShell,
        },
        Case {
            name: "GNOME Wayland",
            env: &[("WAYLAND_DISPLAY", "wayland-0"), ("XDG_CURRENT_DESKTOP", "GNOME")],
            globals: &["gtk_shell1", "zxdg_output_manager_v1"],
            desktop: Desktop::Gnome,
            chain: &[B::Gnome],
            windows: WindowSource::None,
            overlay: OverlaySurface::Fullscreen,
        },
        Case {
            name: "COSMIC",
            env: &[("WAYLAND_DISPLAY", "wayland-1"), ("XDG_CURRENT_DESKTOP", "COSMIC")],
            globals: &[
                "zcosmic_toplevel_info_v1",
                "zwlr_layer_shell_v1",
                "ext_image_copy_capture_manager_v1",
                "ext_output_image_capture_source_manager_v1",
                "ext_foreign_toplevel_list_v1",
            ],
            desktop: Desktop::Cosmic,
            chain: &[B::ExtImageCopy, B::Portal],
            windows: WindowSource::CosmicToplevel,
            overlay: OverlaySurface::LayerShell,
        },
        Case {
            name: "Hyprland",
            env: &[("WAYLAND_DISPLAY", "wayland-1"), ("XDG_CURRENT_DESKTOP", "Hyprland"), ("HYPRLAND_INSTANCE_SIGNATURE", "abc")],
            globals: &["hyprland_toplevel_export_manager_v1", "zwlr_layer_shell_v1", "zwlr_screencopy_manager_v1", "zwlr_foreign_toplevel_manager_v1"],
            desktop: Desktop::Hyprland,
            chain: &[B::WlrScreencopy, B::Portal],
            windows: WindowSource::Hyprland,
            overlay: OverlaySurface::LayerShell,
        },
        Case {
            name: "sway nested in KDE (inherited XDG_CURRENT_DESKTOP)",
            env: &[("WAYLAND_DISPLAY", "wayland-2"), ("XDG_CURRENT_DESKTOP", "KDE"), ("SWAYSOCK", "/run/user/1000/sway-ipc.sock")],
            globals: WLR,
            desktop: Desktop::Sway,
            chain: &[B::WlrScreencopy, B::Portal],
            windows: WindowSource::Sway,
            overlay: OverlaySurface::LayerShell,
        },
        Case {
            name: "niri",
            env: &[("WAYLAND_DISPLAY", "wayland-1"), ("XDG_CURRENT_DESKTOP", "niri"), ("NIRI_SOCKET", "/run/user/1000/niri.sock")],
            globals: &[
                // Real niri 26.04 globals that must not be mistaken for KWin / Mutter.
                "org_kde_kwin_server_decoration_manager",
                "mutter_x11_interop",
                "zwlr_layer_shell_v1",
                "zwlr_screencopy_manager_v1",
                "ext_image_copy_capture_manager_v1",
                "ext_output_image_capture_source_manager_v1",
                "zwlr_foreign_toplevel_manager_v1",
            ],
            desktop: Desktop::Niri,
            chain: &[B::WlrScreencopy, B::ExtImageCopy, B::Portal],
            windows: WindowSource::Niri,
            overlay: OverlaySurface::LayerShell,
        },
        Case {
            name: "Wayfire without the ipc plugin",
            env: &[("WAYLAND_DISPLAY", "wayland-1"), ("XDG_CURRENT_DESKTOP", "wayfire")],
            globals: WLR,
            desktop: Desktop::Wayfire,
            chain: &[B::WlrScreencopy, B::Portal],
            windows: WindowSource::WlrForeignToplevel,
            overlay: OverlaySurface::LayerShell,
        },
        Case {
            name: "Wayfire with ipc",
            env: &[("WAYLAND_DISPLAY", "wayland-1"), ("WAYFIRE_SOCKET", "/tmp/wayfire-wayland-1.socket")],
            globals: WLR,
            desktop: Desktop::Wayfire,
            chain: &[B::WlrScreencopy, B::Portal],
            windows: WindowSource::Wayfire,
            overlay: OverlaySurface::LayerShell,
        },
        Case {
            name: "Budgie 10.10 on labwc",
            env: &[("WAYLAND_DISPLAY", "wayland-0"), ("XDG_CURRENT_DESKTOP", "Budgie:GNOME"), ("LABWC_PID", "1234")],
            globals: WLR,
            desktop: Desktop::Labwc,
            chain: &[B::WlrScreencopy, B::Portal],
            windows: WindowSource::WlrForeignToplevel,
            overlay: OverlaySurface::LayerShell,
        },
        Case {
            name: "LXQt on an unnamed wlroots compositor",
            env: &[("WAYLAND_DISPLAY", "wayland-0"), ("XDG_CURRENT_DESKTOP", "LXQt")],
            globals: WLR,
            desktop: Desktop::Wlroots,
            chain: &[B::WlrScreencopy, B::Portal],
            windows: WindowSource::WlrForeignToplevel,
            overlay: OverlaySurface::LayerShell,
        },
        Case {
            name: "Qtile Wayland",
            env: &[("WAYLAND_DISPLAY", "wayland-0"), ("XDG_CURRENT_DESKTOP", "qtile:wlroots")],
            globals: WLR,
            desktop: Desktop::Qtile,
            chain: &[B::WlrScreencopy, B::Portal],
            windows: WindowSource::WlrForeignToplevel,
            overlay: OverlaySurface::LayerShell,
        },
        Case {
            name: "Cinnamon Wayland (Muffin)",
            env: &[("WAYLAND_DISPLAY", "wayland-0"), ("XDG_CURRENT_DESKTOP", "X-Cinnamon")],
            globals: &["gtk_shell1"],
            desktop: Desktop::Cinnamon,
            chain: &[B::Portal],
            windows: WindowSource::None,
            overlay: OverlaySurface::Fullscreen,
        },
        Case {
            name: "unknown Wayland compositor without extras",
            env: &[("WAYLAND_DISPLAY", "wayland-0")],
            globals: &["wl_compositor"],
            desktop: Desktop::Other,
            chain: &[B::Portal],
            windows: WindowSource::None,
            overlay: OverlaySurface::Fullscreen,
        },
        Case {
            name: "KDE X11",
            env: &[("DISPLAY", ":0"), ("XDG_SESSION_TYPE", "x11"), ("XDG_CURRENT_DESKTOP", "KDE")],
            globals: &[],
            desktop: Desktop::Kde,
            chain: &[B::Kwin, B::X11],
            windows: WindowSource::Ewmh,
            overlay: OverlaySurface::X11OverrideRedirect,
        },
        Case {
            name: "GNOME X11",
            env: &[("DISPLAY", ":0"), ("XDG_SESSION_TYPE", "x11"), ("XDG_CURRENT_DESKTOP", "GNOME")],
            globals: &[],
            desktop: Desktop::Gnome,
            chain: &[B::X11],
            windows: WindowSource::Ewmh,
            overlay: OverlaySurface::X11OverrideRedirect,
        },
        Case {
            name: "XFCE",
            env: &[("DISPLAY", ":0"), ("XDG_CURRENT_DESKTOP", "XFCE")],
            globals: &[],
            desktop: Desktop::Xfce,
            chain: &[B::X11],
            windows: WindowSource::Ewmh,
            overlay: OverlaySurface::X11OverrideRedirect,
        },
        Case {
            name: "Cinnamon X11",
            env: &[("DISPLAY", ":0"), ("XDG_CURRENT_DESKTOP", "X-Cinnamon")],
            globals: &[],
            desktop: Desktop::Cinnamon,
            chain: &[B::X11],
            windows: WindowSource::Ewmh,
            overlay: OverlaySurface::X11OverrideRedirect,
        },
        Case {
            name: "Budgie X11",
            env: &[("DISPLAY", ":0"), ("XDG_CURRENT_DESKTOP", "Budgie:GNOME")],
            globals: &[],
            desktop: Desktop::Budgie,
            chain: &[B::X11],
            windows: WindowSource::Ewmh,
            overlay: OverlaySurface::X11OverrideRedirect,
        },
        Case {
            name: "MATE",
            env: &[("DISPLAY", ":0"), ("XDG_CURRENT_DESKTOP", "MATE")],
            globals: &[],
            desktop: Desktop::Mate,
            chain: &[B::X11],
            windows: WindowSource::Ewmh,
            overlay: OverlaySurface::X11OverrideRedirect,
        },
        Case {
            name: "LXQt X11",
            env: &[("DISPLAY", ":0"), ("XDG_CURRENT_DESKTOP", "LXQt")],
            globals: &[],
            desktop: Desktop::Lxqt,
            chain: &[B::X11],
            windows: WindowSource::Ewmh,
            overlay: OverlaySurface::X11OverrideRedirect,
        },
        Case {
            name: "LXDE",
            env: &[("DISPLAY", ":0"), ("XDG_CURRENT_DESKTOP", "LXDE")],
            globals: &[],
            desktop: Desktop::Lxde,
            chain: &[B::X11],
            windows: WindowSource::Ewmh,
            overlay: OverlaySurface::X11OverrideRedirect,
        },
        Case {
            name: "Openbox (DESKTOP_SESSION only)",
            env: &[("DISPLAY", ":0"), ("DESKTOP_SESSION", "openbox")],
            globals: &[],
            desktop: Desktop::Openbox,
            chain: &[B::X11],
            windows: WindowSource::Ewmh,
            overlay: OverlaySurface::X11OverrideRedirect,
        },
        Case {
            name: "i3 (no XDG variables)",
            env: &[("DISPLAY", ":0"), ("I3SOCK", "/run/user/1000/i3/ipc-socket.1")],
            globals: &[],
            desktop: Desktop::I3,
            chain: &[B::X11],
            windows: WindowSource::Ewmh,
            overlay: OverlaySurface::X11OverrideRedirect,
        },
        Case {
            name: "bspwm",
            env: &[("DISPLAY", ":0"), ("XDG_CURRENT_DESKTOP", "bspwm")],
            globals: &[],
            desktop: Desktop::Bspwm,
            chain: &[B::X11],
            windows: WindowSource::Ewmh,
            overlay: OverlaySurface::X11OverrideRedirect,
        },
        Case {
            name: "Qtile X11",
            env: &[("DISPLAY", ":0"), ("XDG_CURRENT_DESKTOP", "qtile")],
            globals: &[],
            desktop: Desktop::Qtile,
            chain: &[B::X11],
            windows: WindowSource::Ewmh,
            overlay: OverlaySurface::X11OverrideRedirect,
        },
    ];

    #[test]
    fn every_target_desktop() {
        for c in CASES {
            let var = env(c.env);
            let session = detect_session(&var);
            let g = globals(c.globals);
            let gref = (session == SessionKind::Wayland).then_some(&g);
            let d = detect_desktop(session, &var, gref);
            assert_eq!(d, c.desktop, "{}: desktop", c.name);
            assert_eq!(screenshot_chain(session, d, &g), c.chain, "{}: chain", c.name);
            assert_eq!(window_source(session, d, &var, &g), c.windows, "{}: windows", c.name);
            assert_eq!(overlay_surface(session, &g, None), c.overlay, "{}: overlay", c.name);
            // Every chain has a last resort that needs no compositor extension.
            assert!(matches!(c.chain.last(), Some(B::Portal | B::X11 | B::Gnome)), "{}", c.name);
        }
    }

    #[test]
    fn session_detection() {
        assert_eq!(detect_session(&env(&[("WAYLAND_DISPLAY", "wayland-0"), ("DISPLAY", ":0")])), SessionKind::Wayland);
        assert_eq!(detect_session(&env(&[("DISPLAY", ":1")])), SessionKind::X11);
        // An empty WAYLAND_DISPLAY (unset by a nested X server's launcher) is X11.
        assert_eq!(detect_session(&env(&[("WAYLAND_DISPLAY", ""), ("DISPLAY", ":2"), ("XDG_SESSION_TYPE", "wayland")])), SessionKind::X11);
    }

    #[test]
    fn overlay_override() {
        let g = globals(WLR);
        assert_eq!(overlay_surface(SessionKind::Wayland, &g, Some("fullscreen")), OverlaySurface::Fullscreen);
        assert_eq!(overlay_surface(SessionKind::Wayland, &globals(&[]), Some("layer-shell")), OverlaySurface::LayerShell);
        assert_eq!(overlay_surface(SessionKind::Wayland, &g, Some("bogus")), OverlaySurface::LayerShell);
    }

    #[test]
    fn ext_copy_needs_both_globals() {
        assert!(!globals(&["ext_image_copy_capture_manager_v1"]).ext_image_copy);
        assert!(globals(&["ext_image_copy_capture_manager_v1", "ext_output_image_capture_source_manager_v1"]).ext_image_copy);
    }

    #[test]
    fn settings_choices() {
        let wl = |d, names: &[&str]| relevant_backends(SessionKind::Wayland, d, &globals(names));
        assert_eq!(wl(Desktop::Kde, &[]), vec![B::Auto, B::Kwin, B::Portal]);
        assert_eq!(wl(Desktop::Gnome, &[]), vec![B::Auto, B::Gnome, B::Portal]);
        assert_eq!(wl(Desktop::Sway, WLR), vec![B::Auto, B::WlrScreencopy, B::Portal]);
        assert_eq!(relevant_backends(SessionKind::X11, Desktop::Xfce, &WaylandGlobals::default()), vec![B::Auto, B::X11]);
    }

    #[test]
    fn portal_packages() {
        assert_eq!(portal_package(Desktop::Sway), "xdg-desktop-portal-wlr");
        assert_eq!(portal_package(Desktop::Hyprland), "xdg-desktop-portal-hyprland");
        assert_eq!(portal_package(Desktop::Niri), "xdg-desktop-portal-gnome");
        assert_eq!(portal_package(Desktop::Cosmic), "xdg-desktop-portal-cosmic");
    }
}
