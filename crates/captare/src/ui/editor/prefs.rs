//! Editor options that persist between sessions (ShareX `AnnotationOptions` plus the
//! image editor's own options), stored as `editor.json` in the config directory.
//!
//! Tool styles are kept per [`Group`], like ShareX keeps separate settings for text,
//! steps, blur, pixelate, magnify and highlight, so e.g. the magnify strength never
//! leaks into the blur radius.

use captare_core::effects::Rgba as CRgba;
use captare_image::annotate::{ArrowHead, ImageFilter, ShapeKind, Style};
use captare_image::ops::CutOutEffect;
use serde::{Deserialize, Serialize};

use super::Tool;

/// Style groups: tools in one group share colors, sizes and fonts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Group {
    Shapes,
    TextOutline,
    TextBackground,
    Balloon,
    Step,
    Highlighter,
    Highlight,
    Blur,
    Pixelate,
    Magnify,
    Spotlight,
}

pub(super) const GROUPS: usize = 11;

impl Group {
    pub(super) fn of_tool(t: Tool) -> Group {
        match t {
            Tool::TextOutline => Group::TextOutline,
            Tool::TextBackground => Group::TextBackground,
            Tool::Balloon => Group::Balloon,
            Tool::Step => Group::Step,
            Tool::Highlighter => Group::Highlighter,
            Tool::Marker => Group::Highlight,
            Tool::Blur => Group::Blur,
            Tool::Pixelate => Group::Pixelate,
            Tool::Magnify => Group::Magnify,
            Tool::Spotlight => Group::Spotlight,
            _ => Group::Shapes,
        }
    }

    pub(super) fn of_shape(k: &ShapeKind) -> Group {
        match k {
            ShapeKind::Text { background: true, .. } => Group::TextBackground,
            ShapeKind::Text { .. } => Group::TextOutline,
            ShapeKind::SpeechBalloon { .. } => Group::Balloon,
            ShapeKind::Step { .. } => Group::Step,
            ShapeKind::Highlighter { .. } => Group::Highlighter,
            ShapeKind::Highlight => Group::Highlight,
            ShapeKind::Blur => Group::Blur,
            ShapeKind::Pixelate => Group::Pixelate,
            ShapeKind::Magnify => Group::Magnify,
            ShapeKind::Spotlight => Group::Spotlight,
            _ => Group::Shapes,
        }
    }

    pub(super) fn index(self) -> usize {
        self as usize
    }

    /// ShareX's defaults for the group (with Captare's red as the primary color).
    pub(super) fn default_style(self) -> Style {
        let red = CRgba([0xef, 0x44, 0x44, 255]);
        let base = Style { stroke: red, width: 4.0, shadow: true, font_size: 24.0, ..Default::default() };
        match self {
            Group::Shapes => base,
            Group::TextOutline => Style { stroke: CRgba::WHITE, outline_color: Some(red), outline_width: Some(5.0), font_size: 25.0, bold: true, ..base },
            Group::TextBackground => Style { stroke: CRgba::WHITE, fill: red, font_size: 18.0, corner_radius: 3.0, ..base },
            Group::Balloon => Style { fill: CRgba::WHITE, font_size: 18.0, ..base },
            Group::Step => Style { font_size: 24.0, ..base },
            Group::Highlighter => Style { stroke: CRgba([0xff, 0xeb, 0x3b, 110]), width: 6.0, shadow: false, ..base },
            Group::Highlight => Style { stroke: CRgba([0xff, 0xff, 0x00, 255]), shadow: false, ..base },
            Group::Blur => Style { effect_strength: 10.0, shadow: false, ..base },
            Group::Pixelate => Style { effect_strength: 15.0, shadow: false, ..base },
            Group::Magnify => Style { effect_strength: 2.0, width: 2.0, ..base },
            Group::Spotlight => Style { effect_strength: 60.0, fill: CRgba::BLACK, shadow: false, ..base },
        }
    }

    pub(super) fn all() -> [Group; GROUPS] {
        use Group::*;
        [Shapes, TextOutline, TextBackground, Balloon, Step, Highlighter, Highlight, Blur, Pixelate, Magnify, Spotlight]
    }
}

/// How the editor window opens (ShareX `ImageEditorStartMode`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
pub(super) enum StartMode {
    #[default]
    AutoSize,
    Normal,
    Maximized,
    PreviousState,
    Fullscreen,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct Prefs {
    /// Keep tool styles and the last tool between sessions.
    pub remember: bool,
    pub styles: Vec<Style>,
    pub tool: Option<String>,
    pub arrow_head: ArrowHead,
    pub step_start: u32,
    pub cut_effect: CutOutEffect,
    pub cut_size: u32,
    pub cut_background: CRgba,
    pub image_filter: ImageFilter,
    /// Fit large images to the window when opening (otherwise open at 100%).
    pub zoom_to_fit: bool,
    pub auto_copy: bool,
    pub auto_close: bool,
    pub select_after_draw: bool,
    pub show_grid: bool,
    pub snap_to_grid: bool,
    pub grid_size: u32,
    pub show_fps: bool,
    pub start_mode: StartMode,
    /// Last window bounds (x, y, w, h) for `StartMode::PreviousState`.
    pub last_bounds: Option<(f32, f32, f32, f32)>,
    pub last_maximized: bool,
    pub recent_colors: Vec<CRgba>,
    /// Drawing, moving or stretching something past the edge makes the canvas larger.
    pub grow_canvas: bool,
    /// The user's own tool shortcuts: the tool's usual key to the one it has now.
    pub keys: std::collections::BTreeMap<String, String>,
    /// Tools hidden from the left toolbar (by default key string).
    pub hidden_tools: Vec<String>,
    /// Custom left-toolbar ordering (by default key string); empty keeps the built-in layout.
    pub tool_order: Vec<String>,
}

impl Default for Prefs {
    fn default() -> Self {
        Prefs {
            remember: true,
            styles: Group::all().iter().map(|g| g.default_style()).collect(),
            tool: None,
            arrow_head: ArrowHead::End,
            step_start: 1,
            cut_effect: CutOutEffect::None,
            cut_size: 10,
            cut_background: CRgba::TRANSPARENT,
            image_filter: ImageFilter::Bicubic,
            zoom_to_fit: true,
            auto_copy: false,
            auto_close: false,
            select_after_draw: false,
            show_grid: false,
            snap_to_grid: false,
            grid_size: 16,
            show_fps: false,
            start_mode: StartMode::AutoSize,
            last_bounds: None,
            last_maximized: false,
            recent_colors: Vec::new(),
            grow_canvas: true,
            keys: Default::default(),
            hidden_tools: Vec::new(),
            tool_order: Vec::new(),
        }
    }
}

fn path() -> std::path::PathBuf {
    captare_core::paths::config_dir().join("editor.json")
}

impl Prefs {
    /// Tools in the user's chosen order (falling back to the built-in order when empty).
    pub(super) fn ordered_tools(&self) -> Vec<Option<(Tool, &'static str, &'static str, &'static str)>> {
        if self.tool_order.is_empty() {
            return Tool::ALL.to_vec();
        }
        let all: Vec<(Tool, &'static str, &'static str, &'static str)> = Tool::ALL.iter().flatten().copied().collect();
        let mut out: Vec<Option<(Tool, &'static str, &'static str, &'static str)>> = Vec::with_capacity(all.len());
        for key in &self.tool_order {
            if let Some(entry) = all.iter().find(|(.., k)| *k == key.as_str()).copied()
                && !out.iter().flatten().any(|(t, ..)| *t == entry.0)
            {
                out.push(Some(entry));
            }
        }
        for entry in all {
            if !out.iter().flatten().any(|(t, ..)| *t == entry.0) {
                out.push(Some(entry));
            }
        }
        out
    }

    pub(super) fn ensure_tool_order(&mut self) {
        if self.tool_order.is_empty() {
            self.tool_order = Tool::ALL.iter().flatten().map(|(.., k)| (*k).to_string()).collect();
        } else {
            for (.., k) in Tool::ALL.iter().flatten() {
                if !self.tool_order.iter().any(|s| s == k) {
                    self.tool_order.push((*k).to_string());
                }
            }
        }
    }

    pub(super) fn load() -> Prefs {
        let mut p: Prefs = match std::fs::read_to_string(path()) {
            Ok(s) => serde_json::from_str(&s).inspect_err(|e| log::warn!("the editor options in {} are not valid, using the defaults: {e}", path().display())).unwrap_or_default(),
            Err(e) => {
                if e.kind() != std::io::ErrorKind::NotFound {
                    log::warn!("cannot read the editor options in {}, using the defaults: {e}", path().display());
                }
                Prefs::default()
            }
        };
        p.normalize();
        if !p.remember {
            // Options persist; tool styles start fresh.
            let keep = Prefs { remember: false, ..p.clone() };
            p = Prefs { styles: Prefs::default().styles, tool: None, ..keep };
        }
        p
    }

    fn normalize(&mut self) {
        let defaults = Group::all();
        self.styles.truncate(GROUPS);
        while self.styles.len() < GROUPS {
            self.styles.push(defaults[self.styles.len()].default_style());
        }
        self.grid_size = self.grid_size.clamp(2, 512);
        self.cut_size = self.cut_size.clamp(1, 256);
        // Steps count from 1: a saved 0 showed its first two steps both as 1.
        self.step_start = self.step_start.clamp(1, 10_000);
        self.recent_colors.truncate(RECENT);
    }

    /// Write in the background; failures are only logged.
    pub(super) fn save(&self) {
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        static WRITE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let Ok(json) = serde_json::to_vec_pretty(self) else {
            return;
        };
        let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
        std::thread::spawn(move || {
            let _lock = WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            if SEQ.load(std::sync::atomic::Ordering::SeqCst) != seq {
                return;
            }
            let p = path();
            if let Some(dir) = p.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            if let Err(e) = captare_core::fsutil::atomic_write(&p, &json, 0o600) {
                log::warn!("cannot save editor options: {e:#}");
            }
        });
    }

    pub(super) fn push_recent(&mut self, c: CRgba) {
        if c.0[3] == 0 {
            return;
        }
        self.recent_colors.retain(|r| r.0[..3] != c.0[..3]);
        self.recent_colors.insert(0, CRgba([c.0[0], c.0[1], c.0[2], 255]));
        self.recent_colors.truncate(RECENT);
    }
}

pub(super) const RECENT: usize = 10;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn groups_round_trip_and_defaults() {
        for (i, g) in Group::all().iter().enumerate() {
            assert_eq!(g.index(), i);
        }
        let p = Prefs::default();
        let json = serde_json::to_string(&p).unwrap();
        let mut back: Prefs = serde_json::from_str(&json).unwrap();
        back.normalize();
        assert_eq!(back.styles.len(), GROUPS);
        assert_eq!(back.styles[Group::Magnify.index()].effect_strength, 2.0);
        // Old/partial files fill in the missing groups.
        let mut partial: Prefs = serde_json::from_str(r#"{"styles":[],"grid_size":0}"#).unwrap();
        partial.normalize();
        assert_eq!(partial.styles.len(), GROUPS);
        assert_eq!(partial.grid_size, 2);
        let mut zero: Prefs = serde_json::from_str(r#"{"step_start":0}"#).unwrap();
        zero.normalize();
        assert_eq!(zero.step_start, 1, "steps count from 1");
        assert_eq!(Group::of_shape(&ShapeKind::Text { text: String::new(), background: true, outline: false }), Group::TextBackground);
        assert_eq!(Group::of_tool(Tool::Rectangle), Group::Shapes);
        let mut r = Prefs::default();
        for i in 0..20u8 {
            r.push_recent(CRgba([i, 0, 0, 200]));
        }
        r.push_recent(CRgba([19, 0, 0, 255]));
        assert_eq!(r.recent_colors.len(), RECENT);
        assert_eq!(r.recent_colors[0], CRgba([19, 0, 0, 255]));
    }
}
