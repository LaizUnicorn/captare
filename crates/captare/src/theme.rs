//! Native-looking palette.
//!
//! On KDE Plasma the active color scheme and accent are read from `kdeglobals`, so
//! Captare matches Breeze (or whatever scheme the user picked) exactly. Elsewhere the
//! palette follows the system light/dark appearance: the portal's `color-scheme` (live,
//! through gpui), and when the portal has no preference or there is no portal, the
//! desktop's own settings (GNOME/Cinnamon `color-scheme`, the GTK theme name from
//! GSettings, xfconf or settings.ini; see [`captare_capture::services::probe_look`]).
//! The accent comes from the portal's `accent-color` where the desktop sets one.

use gpui::{App, AppContext as _, Global, Rgba, WindowAppearance};

use captare_core::config::Theme as ThemePref;

#[derive(Clone, Debug)]
pub struct Theme {
    pub dark: bool,
    /// Window background.
    pub bg: Rgba,
    /// Sidebar / secondary background.
    pub bg_alt: Rgba,
    /// Raised surfaces (cards, inputs).
    pub surface: Rgba,
    pub surface_hover: Rgba,
    pub border: Rgba,
    pub text: Rgba,
    pub text_muted: Rgba,
    pub accent: Rgba,
    pub accent_hover: Rgba,
    pub accent_text: Rgba,
    pub danger: Rgba,
    pub success: Rgba,
    pub warning: Rgba,
    pub font_family: String,
    /// Fonts for the UI language's script (regional Han glyph forms for zh/ja/ko).
    pub font_fallbacks: Option<gpui::FontFallbacks>,
    pub font_size: f32,
    pub radius: f32,
}

impl Global for Theme {}

fn hex(v: u32) -> Rgba {
    gpui::rgb(v)
}

fn mix(a: Rgba, b: Rgba, t: f32) -> Rgba {
    Rgba::new(a.red + (b.red - a.red) * t, a.green + (b.green - a.green) * t, a.blue + (b.blue - a.blue) * t, a.alpha + (b.alpha - a.alpha) * t)
}

pub fn with_alpha(c: Rgba, a: f32) -> Rgba {
    Rgba::new(c.red, c.green, c.blue, a)
}

pub fn from_core(c: captare_core::effects::Rgba) -> Rgba {
    let [r, g, b, a] = c.0;
    Rgba::new(r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0, a as f32 / 255.0)
}

/// Compact Mode is on.
static COMPACT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// `normal`, or `tight` in Compact Mode.
pub fn room(normal: f32, tight: f32) -> f32 {
    if COMPACT.load(std::sync::atomic::Ordering::Relaxed) { tight } else { normal }
}

/// The accent color set in `g`; `None`: the desktop's.
pub fn own_accent(g: &captare_core::config::General) -> Option<captare_core::effects::Rgba> {
    Some(g.accent).filter(|a| *a != captare_core::config::General::default().accent)
}

/// `c` as the setting stores it: the default color there stands for "the desktop's", so
/// that very color is kept as the one next to it.
pub fn stored_accent(c: captare_core::effects::Rgba) -> captare_core::effects::Rgba {
    let [r, g, b, _] = c.0;
    let c = captare_core::effects::Rgba([r, g, b, 255]);
    if c == captare_core::config::General::default().accent { captare_core::effects::Rgba([r, g, b + 1, 255]) } else { c }
}

/// Use the theme, accent and spacing of the settings, now.
pub fn apply(cx: &mut App) {
    let t = Theme::of(&cx.global::<crate::state::AppState>().config.general, cx.window_appearance());
    cx.set_global(t);
    cx.refresh_windows();
}

impl Theme {
    /// What `g` chooses.
    pub fn of(g: &captare_core::config::General, appearance: WindowAppearance) -> Theme {
        COMPACT.store(g.compact, std::sync::atomic::Ordering::Relaxed);
        Theme::detect(g.theme, appearance, own_accent(g).map(from_core))
    }

    /// The danger colour for text: moved a little toward the text colour, so red words
    /// read as well as the rest on light and dark backgrounds (about 5.5:1 with the
    /// default themes, where plain danger is 3.7:1).
    pub fn danger_text(&self) -> Rgba {
        mix(self.danger, self.text, 0.3)
    }

    /// Breeze Dark-like defaults.
    pub fn dark_default() -> Theme {
        let accent = hex(0x3daee9);
        Theme {
            dark: true,
            bg: hex(0x202326),
            bg_alt: hex(0x292c30),
            surface: hex(0x141618),
            surface_hover: hex(0x31363b),
            border: hex(0x3f4449),
            text: hex(0xfcfcfc),
            text_muted: hex(0xa1a9b1),
            accent,
            accent_hover: mix(accent, hex(0xffffff), 0.15),
            accent_text: hex(0xffffff),
            danger: hex(0xda4453),
            success: hex(0x27ae60),
            warning: hex(0xf67400),
            font_family: default_font(),
            font_fallbacks: crate::i18n::font_fallbacks(crate::i18n::current()),
            font_size: 14.0,
            radius: 6.0,
        }
    }

    /// Breeze Light-like defaults.
    pub fn light_default() -> Theme {
        let accent = hex(0x3daee9);
        Theme {
            dark: false,
            bg: hex(0xeff0f1),
            bg_alt: hex(0xe3e5e7),
            surface: hex(0xffffff),
            surface_hover: hex(0xdde1e4),
            border: hex(0xbcc0c3),
            text: hex(0x232629),
            text_muted: hex(0x6e7175),
            accent,
            accent_hover: mix(accent, hex(0x000000), 0.1),
            accent_text: hex(0xffffff),
            danger: hex(0xda4453),
            success: hex(0x27ae60),
            warning: hex(0xf67400),
            font_family: default_font(),
            font_fallbacks: crate::i18n::font_fallbacks(crate::i18n::current()),
            font_size: 14.0,
            radius: 6.0,
        }
    }

    /// Build the theme for the current system appearance and user preference.
    pub fn detect(pref: ThemePref, appearance: WindowAppearance, accent_override: Option<Rgba>) -> Theme {
        let look = look();
        let system_dark = system_dark(matches!(appearance, WindowAppearance::Dark | WindowAppearance::VibrantDark), look.as_ref());
        #[cfg(target_os = "linux")]
        let kde = kde::read();
        #[cfg(not(target_os = "linux"))]
        let kde: Option<Theme> = None;

        let from_kde = kde.is_some() && pref == ThemePref::System;
        let mut t = match pref {
            ThemePref::Dark => Theme::dark_default(),
            ThemePref::Light => Theme::light_default(),
            ThemePref::System => match kde {
                Some(k) => k,
                None if system_dark => Theme::dark_default(),
                None => Theme::light_default(),
            },
        };
        match accent_override {
            Some(a) => t.set_accent(a),
            // The desktop's accent (GNOME 47+, COSMIC, KDE through the portal); Plasma's
            // own scheme already carries it.
            None if !from_kde => {
                if let Some([r, g, b]) = look.as_ref().and_then(|l| l.accent) {
                    t.set_accent(Rgba::new(r, g, b, 1.0));
                }
            }
            None => {}
        }
        t
    }

    pub fn set_accent(&mut self, a: Rgba) {
        self.accent = a;
        self.accent_hover = if self.dark { mix(a, hex(0xffffff), 0.15) } else { mix(a, hex(0x000000), 0.1) };
        let lum = 0.2126 * a.red + 0.7152 * a.green + 0.0722 * a.blue;
        self.accent_text = if lum > 0.6 { hex(0x111111) } else { hex(0xffffff) };
    }

    pub fn selection_bg(&self) -> Rgba {
        with_alpha(self.accent, if self.dark { 0.28 } else { 0.22 })
    }

    pub fn get(cx: &App) -> &Theme {
        cx.global::<Theme>()
    }

    /// Re-detect (e.g. when the system switches dark/light) and store globally.
    pub fn follow_system(appearance: WindowAppearance, cx: &mut App) {
        let t = Theme::of(&cx.global::<crate::state::AppState>().config.general, appearance);
        cx.set_global(t);
    }
}

/// The desktop's look, once probed (see [`probe`]).
static LOOK: std::sync::RwLock<Option<captare_capture::services::Look>> = std::sync::RwLock::new(None);

pub fn look() -> Option<captare_capture::services::Look> {
    LOOK.read().ok().and_then(|l| l.clone())
}

/// Dark mode: gpui's appearance follows the portal's `color-scheme` live, so it decides
/// whenever the portal has a preference; with "no preference" (or no portal: gpui then
/// says light) the desktop's own settings decide.
pub fn system_dark(gpui_dark: bool, look: Option<&captare_capture::services::Look>) -> bool {
    if gpui_dark {
        return true;
    }
    match look {
        Some(l) if !matches!(l.portal_scheme, Some(1 | 2)) => l.settings_dark.unwrap_or(false),
        _ => false,
    }
}

/// Probe the desktop's look in the background, then re-apply the theme, the tray
/// icon's color and the "System" icon theme if anything differs from the defaults.
pub fn probe(cx: &mut App) {
    let task = cx.background_spawn(async { captare_capture::services::probe_look() });
    cx.spawn(async move |cx| {
        let l = task.await;
        log::debug!("the desktop's look: {l:?}");
        let changed = look().as_ref() != Some(&l);
        if let Ok(mut g) = LOOK.write() {
            *g = Some(l);
        }
        if changed {
            cx.update(|cx| {
                let st = cx.global::<crate::state::AppState>();
                let g = st.config.general.clone();
                cx.set_global(Theme::of(&g, cx.window_appearance()));
                crate::icon_theme::set(&g.icon_theme);
                crate::app::refresh_tray_color(cx);
                cx.refresh_windows();
            });
        }
    })
    .detach();
}

fn default_font() -> String {
    #[cfg(target_os = "windows")]
    return "Segoe UI".into();
    #[cfg(target_os = "macos")]
    return ".SystemUIFont".into();
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    return "Noto Sans".into();
}

/// Platform monospace font. On Windows, generic `"monospace"` can resolve to a CJK face
/// (such as MS Gothic) whose `U+005C` glyph renders as `¥` instead of `\`.
pub fn mono_font() -> &'static str {
    #[cfg(target_os = "windows")]
    return "Consolas";
    #[cfg(target_os = "macos")]
    return "Menlo";
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    return "monospace";
}

#[cfg(target_os = "linux")]
mod kde {
    //! Minimal `kdeglobals` reader (INI). Only active on Plasma sessions.

    use super::*;

    fn parse_rgb(v: &str) -> Option<Rgba> {
        let p: Vec<f32> = v.split(',').filter_map(|s| s.trim().parse::<f32>().ok()).collect();
        if p.len() < 3 {
            return None;
        }
        Some(Rgba::new(p[0] / 255.0, p[1] / 255.0, p[2] / 255.0, 1.0))
    }

    pub fn read() -> Option<Theme> {
        let desktop = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
        if !desktop.to_ascii_uppercase().contains("KDE") {
            return None;
        }
        let path = captare_core::paths::config_home().join("kdeglobals");
        let meta = std::fs::metadata(&path).ok()?;
        if meta.len() > 1 << 20 {
            return None;
        }
        let text = std::fs::read_to_string(path).ok()?;
        let mut section = String::new();
        let mut get = std::collections::HashMap::<(String, String), String>::new();
        for line in text.lines() {
            let line = line.trim();
            if let Some(s) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
                section = s.to_string();
            } else if let Some((k, v)) = line.split_once('=') {
                get.insert((section.clone(), k.trim().to_string()), v.trim().to_string());
            }
        }
        let c = |sec: &str, key: &str| get.get(&(sec.to_string(), key.to_string())).and_then(|v| parse_rgb(v));
        let bg = c("Colors:Window", "BackgroundNormal")?;
        let text_c = c("Colors:Window", "ForegroundNormal")?;
        let dark = (0.2126 * bg.red + 0.7152 * bg.green + 0.0722 * bg.blue) < 0.5;
        let mut t = if dark { Theme::dark_default() } else { Theme::light_default() };
        t.bg = bg;
        t.text = text_c;
        t.bg_alt = c("Colors:Window", "BackgroundAlternate").unwrap_or(mix(bg, text_c, 0.04));
        t.surface = c("Colors:View", "BackgroundNormal").unwrap_or(t.surface);
        t.surface_hover = mix(t.surface, text_c, 0.08);
        t.text_muted = c("Colors:Window", "ForegroundInactive").unwrap_or(t.text_muted);
        t.border = mix(bg, text_c, 0.2);
        if let Some(n) = c("Colors:View", "ForegroundNegative") {
            t.danger = n;
        }
        if let Some(p) = c("Colors:View", "ForegroundPositive") {
            t.success = p;
        }
        if let Some(n) = c("Colors:View", "ForegroundNeutral") {
            t.warning = n;
        }
        let accent = c("General", "AccentColor").or_else(|| c("Colors:Selection", "BackgroundNormal"));
        if let Some(a) = accent {
            t.set_accent(a);
        }
        if let Some(font) = get.get(&("General".into(), "font".into())) {
            let mut parts = font.split(',');
            if let Some(fam) = parts.next().filter(|f| !f.is_empty()) {
                t.font_family = fam.to_string();
            }
            if let Some(pt) = parts.next().and_then(|p| p.parse::<f32>().ok()) {
                // Points → px at 96 dpi; gpui scales by the output scale itself.
                t.font_size = (pt * 96.0 / 72.0).round().clamp(10.0, 24.0);
            }
        }
        Some(t)
    }
}

#[cfg(test)]
mod tests {
    use captare_capture::services::Look;

    #[test]
    fn dark_mode_sources() {
        let theme_dark = Look { portal_scheme: Some(0), settings_dark: Some(true), ..Default::default() };
        assert!(super::system_dark(false, Some(&theme_dark)), "no portal preference: the GTK theme decides");
        let no_portal = Look { portal_scheme: None, settings_dark: Some(true), ..Default::default() };
        assert!(super::system_dark(false, Some(&no_portal)));
        let explicit = Look { portal_scheme: Some(1), settings_dark: Some(true), ..Default::default() };
        assert!(!super::system_dark(false, Some(&explicit)), "the portal switched to light since the probe: gpui is live");
        assert!(super::system_dark(true, None));
        assert!(!super::system_dark(false, None));
    }
}
