//! Image effect definitions (data only - applied by `captare-image`).

use serde::{Deserialize, Serialize};

mod catalog;
mod more;
mod params;

pub use more::{MoreEffect, MoreValue};
pub use params::{ParamInfo, ParamKind, ANCHORS};

/// RGBA color, serialized as `"#rrggbbaa"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Rgba(pub [u8; 4]);

impl Rgba {
    pub const BLACK: Rgba = Rgba([0, 0, 0, 255]);
    pub const WHITE: Rgba = Rgba([255, 255, 255, 255]);
    pub const TRANSPARENT: Rgba = Rgba([0, 0, 0, 0]);
    pub const RED: Rgba = Rgba([0xef, 0x44, 0x44, 255]);

    pub fn hex(&self) -> String {
        let [r, g, b, a] = self.0;
        if a == 255 { format!("#{r:02x}{g:02x}{b:02x}") } else { format!("#{r:02x}{g:02x}{b:02x}{a:02x}") }
    }

    pub fn parse(s: &str) -> Option<Rgba> {
        let s = s.trim().trim_start_matches('#');
        let p = |i: usize| u8::from_str_radix(s.get(i..i + 2)?, 16).ok();
        match s.len() {
            6 => Some(Rgba([p(0)?, p(2)?, p(4)?, 255])),
            8 => Some(Rgba([p(0)?, p(2)?, p(4)?, p(6)?])),
            3 => {
                let c = |i: usize| u8::from_str_radix(s.get(i..i + 1)?, 16).ok().map(|v| v * 17);
                Some(Rgba([c(0)?, c(1)?, c(2)?, 255]))
            }
            _ => None,
        }
    }
}

impl Serialize for Rgba {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.hex())
    }
}

impl<'de> Deserialize<'de> for Rgba {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        Rgba::parse(&s).ok_or_else(|| serde::de::Error::custom(format!("invalid color {s:?}")))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Anchor {
    TopLeft,
    Top,
    TopRight,
    Left,
    Center,
    Right,
    BottomLeft,
    Bottom,
    #[default]
    BottomRight,
}

/// A gradient fill: color stops at positions 0-1 along `angle` degrees
/// (0 = left→right, 90 = top→bottom).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Gradient {
    pub stops: Vec<(f32, Rgba)>,
    pub angle: f32,
}

impl Default for Gradient {
    fn default() -> Self {
        Gradient { stops: vec![(0.0, Rgba([0x63, 0x66, 0xf1, 255])), (1.0, Rgba([0xec, 0x48, 0x99, 255]))], angle: 90.0 }
    }
}

/// ShareX `BorderType`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum BorderType {
    #[default]
    Outside,
    Inside,
}

/// Line dash style (ShareX `ImageDashStyle`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum DashStyle {
    #[default]
    Solid,
    Dash,
    Dot,
    DashDot,
}

/// ShareX `ResizeMode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ResizeMode {
    #[default]
    ResizeAll,
    ResizeIfBigger,
    ResizeIfSmaller,
}

/// ShareX `CanvasMarginMode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum CanvasMarginMode {
    #[default]
    AbsoluteSize,
    PercentageOfCanvas,
}

/// ShareX `ForceProportionsMethod`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ProportionsMethod {
    #[default]
    Grow,
    Crop,
}

/// ShareX `DrawImageSizeMode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ImageSizeMode {
    #[default]
    DontResize,
    AbsoluteSize,
    PercentageOfWatermark,
    PercentageOfCanvas,
}

/// Color channel, for channel swapping.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Channel {
    #[default]
    Red,
    Green,
    Blue,
    Alpha,
}

fn yes() -> bool {
    true
}
fn black() -> Rgba {
    Rgba::BLACK
}
fn skew25() -> i32 {
    25
}

/// A single image effect. Presets are ordered lists of these.
///
/// Covers every effect in ShareX's ImageEffectsLib (Adjustments, Drawings, Filters,
/// Manipulations) plus a few presentation helpers. Fields added after the first release
/// carry `serde(default)` so existing presets keep loading.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "type")]
pub enum ImageEffect {
    // ---- Manipulations
    Resize {
        width: u32,
        height: u32,
        keep_aspect: bool,
        #[serde(default)]
        mode: ResizeMode,
    },
    Scale {
        percent: f32,
    },
    Rotate {
        degrees: f32,
        /// Grow the canvas so nothing is clipped.
        #[serde(default = "yes")]
        upsize: bool,
        /// Without upsize: clip to the original size (true) or shrink to fit (false).
        #[serde(default)]
        clip: bool,
    },
    FlipHorizontal,
    FlipVertical,
    Crop {
        left: u32,
        top: u32,
        right: u32,
        bottom: u32,
    },
    AutoCrop {
        tolerance: u8,
    },
    RoundedCorners {
        radius: u32,
    },
    Canvas {
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
        #[serde(default)]
        margin_mode: CanvasMarginMode,
        color: Rgba,
    },
    ForceProportions {
        proportional_width: u32,
        proportional_height: u32,
        #[serde(default)]
        method: ProportionsMethod,
        grow_fill_color: Rgba,
    },
    Skew {
        horizontally: i32,
        vertically: i32,
    },
    // ---- Drawings
    Border {
        width: u32,
        color: Rgba,
    },
    Padding {
        size: u32,
        color: Rgba,
    },
    DrawBorder {
        border_type: BorderType,
        size: u32,
        dash_style: DashStyle,
        color: Rgba,
        use_gradient: bool,
        gradient: Gradient,
    },
    Background {
        color: Rgba,
        padding: u32,
        radius: u32,
    },
    BackgroundGradient {
        from: Rgba,
        to: Rgba,
        angle: f32,
        padding: u32,
        radius: u32,
    },
    DrawBackgroundImage {
        path: String,
        center: bool,
        tile: bool,
    },
    DrawCheckerboard {
        size: u32,
        color: Rgba,
        color2: Rgba,
    },
    Watermark {
        text: String,
        color: Rgba,
        size: f32,
        anchor: Anchor,
        margin: u32,
    },
    WatermarkImage {
        path: String,
        anchor: Anchor,
        margin: u32,
        opacity: f32,
    },
    DrawImage {
        path: String,
        placement: Anchor,
        offset_x: i32,
        offset_y: i32,
        size_mode: ImageSizeMode,
        width: i32,
        height: i32,
        /// 0-100.
        opacity: u32,
        tile: bool,
        auto_hide: bool,
    },
    DrawText {
        text: String,
        placement: Anchor,
        offset_x: i32,
        offset_y: i32,
        auto_hide: bool,
        font_family: String,
        font_size: f32,
        bold: bool,
        text_color: Rgba,
        draw_text_shadow: bool,
        text_shadow_color: Rgba,
        text_shadow_offset_x: i32,
        text_shadow_offset_y: i32,
        corner_radius: u32,
        padding: u32,
        draw_border: bool,
        border_color: Rgba,
        border_size: u32,
        draw_background: bool,
        background_color: Rgba,
        use_gradient: bool,
        gradient: Gradient,
    },
    DrawTextEx {
        text: String,
        placement: Anchor,
        offset_x: i32,
        offset_y: i32,
        angle: f32,
        auto_hide: bool,
        font_family: String,
        font_size: f32,
        bold: bool,
        color: Rgba,
        use_gradient: bool,
        gradient: Gradient,
        outline: bool,
        outline_size: u32,
        outline_color: Rgba,
        shadow: bool,
        shadow_offset_x: i32,
        shadow_offset_y: i32,
        shadow_color: Rgba,
    },
    DrawParticles {
        /// Folder of particle images; empty = built-in soft dots in `color`.
        folder: String,
        color: Rgba,
        count: u32,
        background: bool,
        random_size: bool,
        size_min: u32,
        size_max: u32,
        random_angle: bool,
        angle_min: i32,
        angle_max: i32,
        random_opacity: bool,
        opacity_min: u32,
        opacity_max: u32,
        no_overlap: bool,
        no_overlap_offset: i32,
        edge_overlap: bool,
        seed: u32,
    },
    // ---- Adjustments
    Alpha {
        value: f32,
        #[serde(default)]
        addition: f32,
    },
    BlackWhite,
    Brightness {
        value: f32,
    },
    Colorize {
        color: Rgba,
        strength: f32,
    },
    Contrast {
        value: f32,
    },
    Gamma {
        value: f32,
    },
    Grayscale,
    Hue {
        degrees: f32,
    },
    Invert,
    MatrixColor {
        rr: f32, rg: f32, rb: f32, ra: f32, ro: f32,
        gr: f32, gg: f32, gb: f32, ga: f32, go: f32,
        br: f32, bg: f32, bb: f32, ba: f32, bo: f32,
        ar: f32, ag: f32, ab: f32, aa: f32, ao: f32,
    },
    Polaroid,
    ReplaceColor {
        source_color: Rgba,
        auto_source_color: bool,
        target_color: Rgba,
        threshold: u32,
    },
    Saturation {
        value: f32,
    },
    SelectiveColor {
        light_color: Rgba,
        dark_color: Rgba,
        palette_size: u32,
    },
    Sepia,
    // ---- Filters
    Blur {
        radius: f32,
    },
    ColorDepth {
        bits_per_channel: u32,
    },
    EdgeDetect,
    Emboss,
    GaussianBlur {
        radius: u32,
    },
    Glow {
        size: u32,
        strength: f32,
        color: Rgba,
        use_gradient: bool,
        gradient: Gradient,
        offset_x: i32,
        offset_y: i32,
    },
    MatrixConvolution {
        x0y0: i32, x1y0: i32, x2y0: i32,
        x0y1: i32, x1y1: i32, x2y1: i32,
        x0y2: i32, x1y2: i32, x2y2: i32,
        factor: f32,
        offset: u8,
    },
    MeanRemoval,
    Outline {
        size: u32,
        padding: u32,
        color: Rgba,
        outline_only: bool,
    },
    Pixelate {
        size: u32,
        #[serde(default)]
        border_size: u32,
        #[serde(default = "black")]
        border_color: Rgba,
    },
    Reflection {
        percent: f32,
        /// Opacity where the reflection starts (ShareX MaxAlpha).
        alpha: u8,
        #[serde(default)]
        min_alpha: u8,
        #[serde(default)]
        offset: i32,
        #[serde(default)]
        skew: bool,
        #[serde(default = "skew25")]
        skew_size: i32,
    },
    RgbSplit {
        red_x: i32,
        red_y: i32,
        green_x: i32,
        green_y: i32,
        blue_x: i32,
        blue_y: i32,
    },
    Shadow {
        radius: f32,
        offset_x: i32,
        offset_y: i32,
        color: Rgba,
    },
    Sharpen,
    Slice {
        min_slice_height: u32,
        max_slice_height: u32,
        min_slice_shift: i32,
        max_slice_shift: i32,
    },
    Smooth,
    TornEdge {
        depth: u32,
        /// Distance between tears (ShareX "Range").
        step: u32,
        #[serde(default = "yes")]
        top: bool,
        #[serde(default = "yes")]
        bottom: bool,
        #[serde(default = "yes")]
        left: bool,
        #[serde(default = "yes")]
        right: bool,
        #[serde(default = "yes")]
        curved_edges: bool,
    },
    WaveEdge {
        depth: u32,
        range: u32,
        top: bool,
        bottom: bool,
        left: bool,
        right: bool,
    },
    // ---- From ShareX's newer image editor
    AutoContrast,
    Exposure {
        /// Photographic stops (−5…5).
        stops: f32,
    },
    Levels {
        input_black: u8,
        input_white: u8,
        gamma: f32,
        output_black: u8,
        output_white: u8,
    },
    Posterize {
        levels: u32,
    },
    Solarize {
        threshold: u8,
    },
    Threshold {
        level: u8,
    },
    Vibrance {
        value: f32,
    },
    TemperatureTint {
        /// −100 (cool) … 100 (warm).
        temperature: f32,
        /// −100 (green) … 100 (magenta).
        tint: f32,
    },
    ChannelSwap {
        red: Channel,
        green: Channel,
        blue: Channel,
    },
    Vignette {
        /// 0-1.
        strength: f32,
        /// Radius of the clear area as a fraction of the half-diagonal (0-1).
        size: f32,
        color: Rgba,
    },
    AddNoise {
        /// 0-1.
        amount: f32,
        monochrome: bool,
        seed: u32,
    },
    MotionBlur {
        distance: u32,
        angle: f32,
    },
    MedianFilter {
        radius: u32,
    },
    UnsharpMask {
        radius: f32,
        /// 0-5.
        amount: f32,
        threshold: u8,
    },
    /// The image as a window under a title bar (screenshot framing).
    WindowFrame {
        style: FrameStyle,
        dark: bool,
        /// Optional centered window title (empty = none).
        #[serde(default)]
        title: String,
        /// Corner radius in pixels (0 = automatic from image width).
        #[serde(default)]
        corner_radius: u32,
        /// Outer drop shadow blur radius in pixels (0 = none).
        #[serde(default)]
        shadow_size: u32,
        /// Transparent padding added around the framed window (0 = none).
        #[serde(default)]
        padding: u32,
    },
    /// Draw a straight line at fixed coordinates (non-destructive preset effect).
    DrawLine {
        x1: i32,
        y1: i32,
        x2: i32,
        y2: i32,
        width: u32,
        color: Rgba,
        #[serde(default)]
        dash_style: DashStyle,
    },
    /// Draw a rectangle or ellipse at fixed coordinates (non-destructive preset effect).
    DrawShape {
        shape: DrawShapeKind,
        x: i32,
        y: i32,
        width: u32,
        height: u32,
        stroke_width: u32,
        stroke_color: Rgba,
        fill_color: Rgba,
        #[serde(default)]
        corner_radius: u32,
    },
    /// A shadow falling inward from the edges.
    InnerShadow {
        size: u32,
        color: Rgba,
    },
    /// Edges fading to transparent.
    EdgeFeather {
        size: u32,
    },
    /// A linear gradient over the image; the colours' alpha sets its strength.
    GradientOverlay {
        from: Rgba,
        to: Rgba,
        angle: f32,
    },
    /// One of ShareX's newer effects, by its name in [`MoreEffect`].
    More {
        effect: String,
        #[serde(flatten)]
        values: std::collections::BTreeMap<String, MoreValue>,
    },
}

/// Title bar look of [`ImageEffect::WindowFrame`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum FrameStyle {
    #[default]
    Mac,
    Windows,
}

/// Geometry primitive for [`ImageEffect::DrawShape`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum DrawShapeKind {
    #[default]
    Rectangle,
    Ellipse,
}

/// An effect of a preset, and whether it is used.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EffectStep {
    /// Off: it keeps its place and settings, but does nothing.
    #[serde(default = "yes", skip_serializing_if = "is_on")]
    pub enabled: bool,
    #[serde(flatten)]
    pub effect: ImageEffect,
}

fn is_on(on: &bool) -> bool {
    *on
}

impl From<ImageEffect> for EffectStep {
    fn from(effect: ImageEffect) -> EffectStep {
        EffectStep { enabled: true, effect }
    }
}

/// A named, ordered list of effects.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EffectPreset {
    pub name: String,
    #[serde(default)]
    pub effects: Vec<EffectStep>,
}

impl EffectPreset {
    pub fn new(name: impl Into<String>, effects: impl IntoIterator<Item = ImageEffect>) -> EffectPreset {
        EffectPreset { name: name.into(), effects: effects.into_iter().map(Into::into).collect() }
    }

    /// The effects that are on, in order.
    pub fn active(&self) -> Vec<ImageEffect> {
        self.effects.iter().filter(|e| e.enabled).map(|e| e.effect.clone()).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn color_parse() {
        assert_eq!(Rgba::parse("#ff0000"), Some(Rgba([255, 0, 0, 255])));
        assert_eq!(Rgba::parse("00ff0080"), Some(Rgba([0, 255, 0, 128])));
        assert_eq!(Rgba::parse("#fff"), Some(Rgba::WHITE));
        assert_eq!(Rgba::parse("#zz0000"), None);
        assert_eq!(Rgba([1, 2, 3, 255]).hex(), "#010203");
    }

    #[test]
    fn effects_serde() {
        let mut p = EffectPreset::new("x", ImageEffect::catalog());
        assert_eq!(p.active().len(), p.effects.len());
        assert!(!toml::to_string(&p).unwrap().contains("enabled"));
        p.effects[3].enabled = false;
        assert_eq!(p.active().len() + 1, p.effects.len());
        let s = toml::to_string(&p).unwrap();
        let back: EffectPreset = toml::from_str(&s).unwrap();
        assert_eq!(p, back);
        let j = serde_json::to_string(&p).unwrap();
        assert_eq!(serde_json::from_str::<EffectPreset>(&j).unwrap(), p);
    }

    /// Presets written before the ShareX effects were added must still load.
    #[test]
    fn legacy_presets_still_parse() {
        let old = r##"
[[effect_presets]]
name = "Showcase"

[[effect_presets.effects]]
type = "rounded_corners"
radius = 10

[[effect_presets.effects]]
type = "shadow"
radius = 24.0
offset_x = 0
offset_y = 12
color = "#0000006e"

[[effect_presets.effects]]
type = "background_gradient"
from = "#6366f1"
to = "#ec4899"
angle = 135.0
padding = 64
radius = 0

[[effect_presets.effects]]
type = "torn_edge"
depth = 12
step = 16

[[effect_presets.effects]]
type = "reflection"
percent = 25.0
alpha = 120

[[effect_presets.effects]]
type = "rotate"
degrees = 45.0

[[effect_presets.effects]]
type = "pixelate"
size = 10

[[effect_presets.effects]]
type = "alpha"
value = 0.8

[[effect_presets.effects]]
type = "resize"
width = 100
height = 0
keep_aspect = true
"##;
        #[derive(Deserialize)]
        struct C {
            effect_presets: Vec<EffectPreset>,
        }
        let c: C = toml::from_str(old).unwrap();
        let e = &c.effect_presets[0].effects;
        assert_eq!(e.len(), 9);
        assert!(matches!(e[3].effect, ImageEffect::TornEdge { top: true, curved_edges: true, .. }));
        assert!(matches!(e[5].effect, ImageEffect::Rotate { upsize: true, clip: false, .. }));
        assert!(matches!(e[6].effect, ImageEffect::Pixelate { border_size: 0, .. }));
    }

    #[test]
    fn params_cover_fields_and_round_trip() {
        for mut e in ImageEffect::catalog() {
            let v = serde_json::to_value(&e).unwrap();
            let fields: Vec<String> = v.as_object().unwrap().keys().filter(|k| *k != "type" && !(*k == "effect" && matches!(e, ImageEffect::More { .. }))).cloned().collect();
            let params = e.params();
            for f in &fields {
                assert!(params.iter().any(|p| p.key == f), "{}: field {f} has no ParamInfo", e.name());
            }
            for p in &params {
                assert!(fields.iter().any(|f| f == p.key), "{}: ParamInfo {} is not a field", e.name(), p.key);
                let cur = e.get_param(p.key);
                assert!(!cur.is_null(), "{} {}", e.name(), p.key);
                assert!(e.set_param(p.key, cur.clone()), "{} {} round trip", e.name(), p.key);
                assert_eq!(e.get_param(p.key), cur);
            }
            assert!(!e.set_param("nope", serde_json::json!(1)));
            assert!(!e.set_param("type", serde_json::json!("blur")));
            assert!(!e.category().is_empty());
        }
        let mut b = ImageEffect::Blur { radius: 4.0 };
        assert!(b.set_param("radius", serde_json::json!(9.5)));
        assert_eq!(b, ImageEffect::Blur { radius: 9.5 });
        assert!(!b.set_param("radius", serde_json::json!("big")));
        assert_eq!(b, ImageEffect::Blur { radius: 9.5 });
    }

    #[test]
    fn catalog_by_category_complete() {
        let n: usize = ImageEffect::catalog_by_category().iter().map(|(_, v)| v.len()).sum();
        assert_eq!(n, ImageEffect::catalog().len());
    }
}
