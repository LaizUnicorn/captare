//! ShareX's packaged image effect presets (`.sxie`): a ZIP file with the preset
//! (`Config.json`) and the pictures it uses.

use std::fs::{self, File};
use std::io::{BufReader, Read, Write};
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, bail};
use captare_core::effects::{
    Anchor, BorderType, CanvasMarginMode, DashStyle, DrawShapeKind, EffectPreset, EffectStep, FrameStyle, Gradient, ImageEffect, ImageSizeMode, ProportionsMethod, ResizeMode, Rgba,
};
use serde_json::Value;

/// As ShareX: what a package may take on the disk.
const MAX_FILES: u64 = 100_000_000;
const MAX_CONFIG: u64 = 4 << 20;
const PICTURES: &[&str] = &["png", "jpg", "jpeg", "jpe", "jfif", "gif", "bmp", "tif", "tiff", "webp"];
/// ShareX's name for the folder its packages are unpacked to.
const FOLDER: &str = "%ShareXImageEffects%";

/// A preset read from a package.
#[derive(Debug)]
pub struct Imported {
    pub preset: EffectPreset,
    /// What Captare does not have, by ShareX's names.
    pub left_out: Vec<String>,
}

/// Read the package `path`. Its pictures go to a new folder in `pictures`; nothing that
/// is there is replaced.
pub fn import(path: &Path, pictures: &Path) -> Result<Imported> {
    let mut zip = zip::ZipArchive::new(BufReader::new(File::open(path)?)).context("not a ShareX effect package")?;
    let mut config = String::new();
    let mut files = Vec::new();
    let mut total = 0u64;
    for i in 0..zip.len() {
        let f = zip.by_index(i)?;
        if f.is_dir() {
            continue;
        }
        if f.name()?.eq_ignore_ascii_case("Config.json") {
            f.take(MAX_CONFIG).read_to_string(&mut config).context("the preset in the package can't be read")?;
        } else if let Some(p) = f.enclosed_name().filter(|p| is_picture(p)) {
            total = total.saturating_add(f.size());
            files.push((i, p));
        }
    }
    if config.is_empty() {
        bail!("the package has no Config.json");
    }
    if total > MAX_FILES {
        bail!("the package is too large");
    }
    let config: Value = serde_json::from_str(config.trim_start_matches('\u{feff}')).context("the preset in the package can't be read")?;
    let name = config["Name"].as_str().map(str::trim).filter(|n| !n.is_empty()).map(str::to_string);
    let name = name.unwrap_or_else(|| path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default());
    let dir = if files.is_empty() { PathBuf::new() } else { new_folder(pictures, &name)? };
    let mut left = MAX_FILES;
    for (i, p) in &files {
        // The size in the list may be wrong on purpose.
        left -= unpack(&mut zip, *i, &dir.join(p), left).inspect_err(|_| {
            let _ = fs::remove_dir_all(&dir);
        })?;
    }
    Ok(preset(&config, name, &dir))
}

fn is_picture(p: &Path) -> bool {
    p.extension().and_then(|e| e.to_str()).is_some_and(|e| PICTURES.contains(&e.to_ascii_lowercase().as_str()))
}

/// `parent/name`, or `parent/name (2)` and so on: a folder that was not there.
fn new_folder(parent: &Path, name: &str) -> Result<PathBuf> {
    fs::create_dir_all(parent)?;
    let name = captare_core::fsutil::sanitize_file_name(name);
    for n in 1..1000 {
        let dir = parent.join(if n == 1 { name.clone() } else { format!("{name} ({n})") });
        match fs::create_dir(&dir) {
            Ok(()) => return Ok(dir),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e).with_context(|| format!("cannot create {}", dir.display())),
        }
    }
    bail!("no free folder name for {name:?}")
}

/// Write one file of the package; its size, which may be `max` at most.
fn unpack(zip: &mut zip::ZipArchive<BufReader<File>>, i: usize, to: &Path, max: u64) -> Result<u64> {
    if let Some(d) = to.parent() {
        fs::create_dir_all(d)?;
    }
    let mut out = File::create_new(to).with_context(|| format!("cannot write {}", to.display()))?;
    let n = std::io::copy(&mut zip.by_index(i)?.take(max + 1), &mut out)?;
    out.flush()?;
    if n > max {
        bail!("the package is too large");
    }
    Ok(n)
}

/// ShareX's preset as one of Captare's. `dir`: where the package's pictures are.
fn preset(config: &Value, name: String, dir: &Path) -> Imported {
    let mut out = Imported { preset: EffectPreset { name, effects: Vec::new() }, left_out: Vec::new() };
    for e in config["Effects"].as_array().into_iter().flatten() {
        // "ShareX.ImageEffectsLib.DrawText, ShareX.ImageEffectsLib"
        let class = e["$type"].as_str().unwrap_or_default();
        let class = class.split(',').next().unwrap_or_default().rsplit('.').next().unwrap_or_default();
        let enabled = e["Enabled"].as_bool().unwrap_or(true);
        match effects(class, &Fields { v: e, dir }) {
            Some(list) => out.preset.effects.extend(list.into_iter().map(|effect| EffectStep { enabled, effect })),
            None => out.left_out.push(if class.is_empty() { "?".into() } else { class.to_string() }),
        }
    }
    log::info!("ShareX effect preset: {} effects taken over, left out: {:?}", out.preset.effects.len(), out.left_out);
    out
}

/// An effect's values as ShareX writes them, with its defaults for the ones that are not there.
struct Fields<'a> {
    v: &'a Value,
    dir: &'a Path,
}

impl Fields<'_> {
    fn f(&self, k: &str, default: f64) -> f32 {
        self.v[k].as_f64().unwrap_or(default) as f32
    }
    fn i(&self, k: &str, default: i64) -> i32 {
        self.v[k].as_f64().map_or(default, |v| v as i64).clamp(-100_000, 100_000) as i32
    }
    fn u(&self, k: &str, default: i64) -> u32 {
        self.i(k, default).max(0) as u32
    }
    fn b(&self, k: &str, default: bool) -> bool {
        self.v[k].as_bool().unwrap_or(default)
    }
    fn s(&self, k: &str, default: &str) -> String {
        self.v[k].as_str().unwrap_or(default).to_string()
    }
    /// An enum value: its number, or its name.
    fn choice(&self, k: &str, names: &[&str], default: usize) -> usize {
        match &self.v[k] {
            Value::String(s) => names.iter().position(|n| n.eq_ignore_ascii_case(s)).unwrap_or(default),
            v => v.as_u64().map_or(default, |v| v as usize),
        }
    }
    /// "1, 2" and so on.
    fn list<const N: usize>(&self, k: &str, default: [i32; N]) -> [i32; N] {
        let Some(s) = self.v[k].as_str() else { return default };
        let n: Vec<i32> = s.split([',', ';']).filter_map(|p| p.trim().parse().ok()).collect();
        match n[..] {
            [all] => [all; N],
            _ => n.try_into().unwrap_or(default),
        }
    }
    fn color(&self, k: &str, default: &str) -> Rgba {
        self.v[k].as_str().and_then(color).or_else(|| color(default)).unwrap_or(Rgba::BLACK)
    }
    fn gradient(&self, k: &str) -> Gradient {
        let g = &self.v[k];
        let stops = g["Colors"].as_array().into_iter().flatten().take(64);
        let mut stops: Vec<(f32, Rgba)> = stops.map(|s| ((s["Location"].as_f64().unwrap_or(0.0) as f32 / 100.0).clamp(0.0, 1.0), s["Color"].as_str().and_then(color).unwrap_or(Rgba::BLACK))).collect();
        stops.sort_by(|a, b| a.0.total_cmp(&b.0));
        if stops.is_empty() {
            return Gradient::default();
        }
        let kind = Fields { v: g, dir: self.dir }.choice("Type", &["Horizontal", "Vertical", "ForwardDiagonal", "BackwardDiagonal"], 1);
        Gradient { stops, angle: [0.0, 90.0, 45.0, 135.0][kind.min(3)] }
    }
    fn anchor(&self, k: &str, default: Anchor) -> Anchor {
        use Anchor::*;
        match &self.v[k] {
            Value::Null => default,
            v => match (v.as_u64(), v.as_str()) {
                (Some(1), _) | (_, Some("TopLeft")) => TopLeft,
                (Some(2), _) | (_, Some("TopCenter")) => Top,
                (Some(4), _) | (_, Some("TopRight")) => TopRight,
                (Some(16), _) | (_, Some("MiddleLeft")) => Left,
                (Some(32), _) | (_, Some("MiddleCenter")) => Center,
                (Some(64), _) | (_, Some("MiddleRight")) => Right,
                (Some(256), _) | (_, Some("BottomLeft")) => BottomLeft,
                (Some(512), _) | (_, Some("BottomCenter")) => Bottom,
                (Some(1024), _) | (_, Some("BottomRight")) => BottomRight,
                _ => default,
            },
        }
    }
    /// Top, right, bottom, left.
    fn sides(&self) -> [bool; 4] {
        let on = |name: &str, bit: u64| match &self.v["Sides"] {
            Value::String(s) => s.contains(name),
            v => v.as_u64().unwrap_or(15) & bit != 0,
        };
        [on("Top", 1), on("Right", 8), on("Bottom", 2), on("Left", 4)]
    }
    /// A font as "Arial, 11.25pt, style=Bold": its name, its size in pixels, bold.
    fn font(&self, k: &str, safe: &str, default: &str) -> (String, f32, bool) {
        let s = self.v[k].as_str().or(self.v[safe]["Font"].as_str()).unwrap_or(default);
        let mut p = s.split(',').map(str::trim);
        let name = p.next().unwrap_or_default().to_string();
        let size = p.next().unwrap_or_default();
        let digits = size.trim_end_matches(|c: char| !c.is_ascii_digit());
        let per_unit = match size[digits.len()..].trim() {
            "px" | "world" | "display" => 1.0,
            "in" => 96.0,
            "doc" => 96.0 / 300.0,
            "mm" => 96.0 / 25.4,
            _ => 96.0 / 72.0,
        };
        (name, (digits.parse::<f32>().unwrap_or(12.0) * per_unit).clamp(1.0, 2000.0), p.any(|s| s.contains("Bold")))
    }
    /// A picture or folder of the package, or a place on this computer. Never one on the
    /// network: opening it would tell its owner who uses the preset.
    fn path(&self, k: &str) -> String {
        let s = self.v[k].as_str().unwrap_or_default().trim();
        let inside = match s.get(..FOLDER.len()) {
            Some(f) if f.eq_ignore_ascii_case(FOLDER) => &s[FOLDER.len()..],
            _ => {
                let local = matches!(s.as_bytes(), [d, b':', b'\\' | b'/', ..] if d.is_ascii_alphabetic());
                return if local { s.to_string() } else { String::new() };
            }
        };
        let inside: PathBuf = inside.split(['/', '\\']).filter(|p| !p.is_empty()).collect();
        if self.dir.as_os_str().is_empty() || !inside.components().all(|c| matches!(c, Component::Normal(_))) {
            return String::new();
        }
        self.dir.join(inside).display().to_string()
    }
}

/// ShareX's colors: "White", "255, 0, 0", or with the alpha first, "128, 255, 0, 0".
fn color(s: &str) -> Option<Rgba> {
    let parts: Vec<&str> = s.split(',').map(str::trim).collect();
    let n = |i: usize| parts[i].parse::<u8>().ok();
    match parts.len() {
        3 => Some(Rgba([n(0)?, n(1)?, n(2)?, 255])),
        4 => Some(Rgba([n(1)?, n(2)?, n(3)?, n(0)?])),
        _ if s.eq_ignore_ascii_case("transparent") => Some(Rgba([255, 255, 255, 0])),
        // "#AARRGGBB" is read the same way.
        _ if s.starts_with('#') && s.len() == 9 => Rgba::parse(&format!("{}{}", s.get(3..)?, s.get(1..3)?)),
        _ => crate::color::Color::parse(s).map(|c| Rgba([c.r, c.g, c.b, c.a])),
    }
}

/// The color matrix with `rows` for red, green and blue.
fn matrix(rows: [[f32; 3]; 3]) -> ImageEffect {
    let [[rr, rg, rb], [gr, gg, gb], [br, bg, bb]] = rows;
    let (ra, ro, ga, go, ba, bo, ar, ag, ab, aa, ao) = (0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0);
    ImageEffect::MatrixColor { rr, rg, rb, ra, ro, gr, gg, gb, ga, go, br, bg, bb, ba, bo, ar, ag, ab, aa, ao }
}

/// What does the same as ShareX's effect `class`; `None`: nothing does.
fn effects(class: &str, f: &Fields) -> Option<Vec<ImageEffect>> {
    use ImageEffect::*;
    let same = |a: f32, b: f32| (a - b).abs() < 1e-4;
    Some(vec![match class {
        // ---- Adjustments
        "Alpha" => Alpha { value: f.f("Value", 1.0), addition: f.f("Addition", 0.0) },
        "BlackWhite" => BlackWhite,
        "Brightness" => Brightness { value: f.f("Value", 0.0) },
        "Colorize" => Colorize { color: f.color("Color", "Red"), strength: f.f("Value", 0.0) },
        // ShareX's goes out from black, Captare's from the middle gray.
        "Contrast" => {
            let v = f.f("Value", 1.0);
            matrix([[v, 0.0, 0.0], [0.0, v, 0.0], [0.0, 0.0, v]])
        }
        "Gamma" => Gamma { value: f.f("Value", 1.0) },
        "Grayscale" => match f.f("Value", 1.0) {
            v if same(v, 1.0) => Grayscale,
            v => matrix([[0.2126 * v, 0.7152 * v, 0.0722 * v]; 3]),
        },
        "Hue" => Hue { degrees: f.f("Angle", 0.0) },
        "Inverse" => Invert,
        "MatrixColor" => MatrixColor {
            rr: f.f("Rr", 1.0), rg: f.f("Rg", 0.0), rb: f.f("Rb", 0.0), ra: f.f("Ra", 0.0), ro: f.f("Ro", 0.0),
            gr: f.f("Gr", 0.0), gg: f.f("Gg", 1.0), gb: f.f("Gb", 0.0), ga: f.f("Ga", 0.0), go: f.f("Go", 0.0),
            br: f.f("Br", 0.0), bg: f.f("Bg", 0.0), bb: f.f("Bb", 1.0), ba: f.f("Ba", 0.0), bo: f.f("Bo", 0.0),
            ar: f.f("Ar", 0.0), ag: f.f("Ag", 0.0), ab: f.f("Ab", 0.0), aa: f.f("Aa", 1.0), ao: f.f("Ao", 0.0),
        },
        "Polaroid" => Polaroid,
        "ReplaceColor" => ReplaceColor {
            source_color: f.color("SourceColor", "White"),
            auto_source_color: f.b("AutoSourceColor", false),
            target_color: f.color("TargetColor", "Transparent"),
            threshold: f.u("Threshold", 0),
        },
        "Saturation" => Saturation { value: f.f("Value", 1.0) - 1.0 },
        "SelectiveColor" => SelectiveColor { light_color: f.color("LightColor", "White"), dark_color: f.color("DarkColor", "Black"), palette_size: f.u("PaletteSize", 10) },
        "Sepia" => match f.f("Value", 1.0) {
            v if same(v, 1.0) => Sepia,
            v => matrix([[0.393, 0.769, 0.189], [0.349, 0.686, 0.168], [0.272, 0.534, 0.131]].map(|r| r.map(|x| x * v))),
        },
        // ---- Drawings
        "DrawBackground" if f.b("UseGradient", false) => {
            let g = f.gradient("Gradient");
            BackgroundGradient { from: g.stops[0].1, to: g.stops[g.stops.len() - 1].1, angle: g.angle, padding: 0, radius: 0 }
        }
        "DrawBackground" => Background { color: f.color("Color", "Black"), padding: 0, radius: 0 },
        "DrawBackgroundImage" => DrawBackgroundImage { path: f.path("ImageFilePath"), center: f.b("Center", true), tile: f.b("Tile", false) },
        "DrawBorder" => DrawBorder {
            border_type: if f.choice("Type", &["Outside", "Inside"], 0) == 1 { BorderType::Inside } else { BorderType::Outside },
            size: f.u("Size", 1).max(1),
            dash_style: match f.choice("DashStyle", &["Solid", "Dash", "Dot", "DashDot", "DashDotDot"], 0) {
                1 => DashStyle::Dash,
                2 => DashStyle::Dot,
                3 | 4 => DashStyle::DashDot,
                _ => DashStyle::Solid,
            },
            color: f.color("Color", "Black"),
            use_gradient: f.b("UseGradient", false),
            gradient: f.gradient("Gradient"),
        },
        "DrawCheckerboard" => DrawCheckerboard { size: f.u("Size", 10).max(1), color: f.color("Color", "LightGray"), color2: f.color("Color2", "White") },
        "DrawImage" => {
            let ([offset_x, offset_y], [width, height]) = (f.list("Offset", [0, 0]), f.list("Size", [0, 0]));
            DrawImage {
                path: f.path("ImageLocation"),
                placement: f.anchor("Placement", Anchor::TopLeft),
                offset_x,
                offset_y,
                size_mode: match f.choice("SizeMode", &["DontResize", "AbsoluteSize", "PercentageOfWatermark", "PercentageOfCanvas"], 0) {
                    1 => ImageSizeMode::AbsoluteSize,
                    2 => ImageSizeMode::PercentageOfWatermark,
                    3 => ImageSizeMode::PercentageOfCanvas,
                    _ => ImageSizeMode::DontResize,
                },
                width,
                height,
                opacity: f.u("Opacity", 100).min(100),
                tile: f.b("Tile", false),
                auto_hide: f.b("AutoHide", false),
            }
        }
        "DrawParticles" => DrawParticles {
            folder: f.path("ImageFolder"),
            color: Rgba::WHITE,
            count: f.u("ImageCount", 1).clamp(1, 1000),
            background: f.b("Background", false),
            random_size: f.b("RandomSize", false),
            size_min: f.u("RandomSizeMin", 64),
            size_max: f.u("RandomSizeMax", 128),
            random_angle: f.b("RandomAngle", false),
            angle_min: f.i("RandomAngleMin", 0),
            angle_max: f.i("RandomAngleMax", 360),
            random_opacity: f.b("RandomOpacity", false),
            opacity_min: f.u("RandomOpacityMin", 0),
            opacity_max: f.u("RandomOpacityMax", 100),
            no_overlap: f.b("NoOverlap", false),
            no_overlap_offset: f.i("NoOverlapOffset", 0),
            edge_overlap: f.b("EdgeOverlap", false),
            seed: 1,
        },
        "DrawText" => {
            let (font_family, font_size, bold) = f.font("TextFont", "textFontSafe", "Arial, 11.25pt");
            let ([offset_x, offset_y], [text_shadow_offset_x, text_shadow_offset_y]) = (f.list("Offset", [5, 5]), f.list("TextShadowOffset", [-1, -1]));
            DrawText {
                text: f.s("Text", "Text watermark"),
                placement: f.anchor("Placement", Anchor::BottomRight),
                offset_x,
                offset_y,
                auto_hide: f.b("AutoHide", false),
                font_family,
                font_size,
                bold,
                text_color: f.color("TextColor", "235, 235, 235"),
                draw_text_shadow: f.b("DrawTextShadow", true),
                text_shadow_color: f.color("TextShadowColor", "Black"),
                text_shadow_offset_x,
                text_shadow_offset_y,
                corner_radius: f.u("CornerRadius", 4),
                padding: f.list("Padding", [5; 4]).into_iter().max().unwrap_or(5).max(0) as u32,
                draw_border: f.b("DrawBorder", true),
                border_color: f.color("BorderColor", "Black"),
                border_size: f.u("BorderSize", 1),
                draw_background: f.b("DrawBackground", true),
                background_color: f.color("BackgroundColor", "42, 47, 56"),
                use_gradient: f.b("UseGradient", false),
                gradient: f.gradient("Gradient"),
            }
        }
        "DrawTextEx" => {
            let (font_family, font_size, bold) = f.font("Font", "fontSafe", "Arial, 36pt");
            let ([offset_x, offset_y], [shadow_offset_x, shadow_offset_y]) = (f.list("Offset", [0, 0]), f.list("ShadowOffset", [0, 5]));
            DrawTextEx {
                text: f.s("Text", "Text"),
                placement: f.anchor("Placement", Anchor::TopLeft),
                offset_x,
                offset_y,
                angle: f.f("Angle", 0.0),
                auto_hide: f.b("AutoHide", false),
                font_family,
                font_size,
                bold,
                color: f.color("Color", "235, 235, 235"),
                use_gradient: f.b("UseGradient", false),
                gradient: f.gradient("Gradient"),
                outline: f.b("Outline", false),
                outline_size: f.u("OutlineSize", 5),
                outline_color: f.color("OutlineColor", "235, 0, 0"),
                shadow: f.b("Shadow", false),
                shadow_offset_x,
                shadow_offset_y,
                shadow_color: f.color("ShadowColor", "125, 0, 0, 0"),
            }
        }
        // ---- Filters
        // The size of its box; Captare's radius is twice the standard deviation.
        "Blur" => Blur { radius: f.f("Radius", 15.0).max(3.0) * 0.577 },
        "ColorDepth" => ColorDepth { bits_per_channel: f.u("BitsPerChannel", 4).clamp(1, 8) },
        "EdgeDetect" => EdgeDetect,
        "Emboss" => Emboss,
        "GaussianBlur" => GaussianBlur { radius: f.u("Radius", 15).max(1) },
        "Glow" => {
            let [offset_x, offset_y] = f.list("Offset", [0, 0]);
            Glow { size: f.u("Size", 20), strength: f.f("Strength", 1.0), color: f.color("Color", "White"), use_gradient: f.b("UseGradient", false), gradient: f.gradient("Gradient"), offset_x, offset_y }
        }
        "MatrixConvolution" => MatrixConvolution {
            x0y0: f.i("X0Y0", 0), x1y0: f.i("X1Y0", 0), x2y0: f.i("X2Y0", 0),
            x0y1: f.i("X0Y1", 0), x1y1: f.i("X1Y1", 1), x2y1: f.i("X2Y1", 0),
            x0y2: f.i("X0Y2", 0), x1y2: f.i("X1Y2", 0), x2y2: f.i("X2Y2", 0),
            factor: f.f("Factor", 1.0),
            offset: f.u("Offset", 0).min(255) as u8,
        },
        "MeanRemoval" => MeanRemoval,
        "Outline" => Outline { size: f.u("Size", 1).max(1), padding: f.u("Padding", 0), color: f.color("Color", "Black"), outline_only: f.b("OutlineOnly", false) },
        "Pixelate" => Pixelate { size: f.u("Size", 10).max(2), border_size: f.u("BorderSize", 0), border_color: f.color("BorderColor", "Black") },
        "RGBSplit" => {
            let ([red_x, red_y], [green_x, green_y], [blue_x, blue_y]) = (f.list("OffsetRed", [-5, 0]), f.list("OffsetGreen", [0, 0]), f.list("OffsetBlue", [5, 0]));
            RgbSplit { red_x, red_y, green_x, green_y, blue_x, blue_y }
        }
        "Reflection" => Reflection {
            percent: f.f("Percentage", 20.0).clamp(1.0, 100.0),
            alpha: f.u("MaxAlpha", 255).min(255) as u8,
            min_alpha: f.u("MinAlpha", 0).min(255) as u8,
            offset: f.i("Offset", 0),
            skew: f.b("Skew", false),
            skew_size: f.i("SkewSize", 25),
        },
        "Shadow" => {
            let [offset_x, offset_y] = f.list("Offset", [0, 0]);
            let mut color = f.color("Color", "Black");
            color.0[3] = (color.0[3] as f32 * f.f("Opacity", 0.6).clamp(0.1, 1.0) * (f.f("Darkness", 0.0) + 1.0)).clamp(0.0, 255.0) as u8;
            Shadow { radius: f.f("Size", 10.0).max(0.0), offset_x, offset_y, color }
        }
        "Sharpen" => Sharpen,
        "Slice" => Slice {
            min_slice_height: f.u("MinSliceHeight", 10).max(1),
            max_slice_height: f.u("MaxSliceHeight", 100).max(1),
            min_slice_shift: f.i("MinSliceShift", 0),
            max_slice_shift: f.i("MaxSliceShift", 10),
        },
        "Smooth" => Smooth,
        "TornEdge" => {
            let [top, right, bottom, left] = f.sides();
            TornEdge { depth: f.u("Depth", 15), step: f.u("Range", 20), top, bottom, left, right, curved_edges: f.b("CurvedEdges", true) }
        }
        "WaveEdge" => {
            let [top, right, bottom, left] = f.sides();
            WaveEdge { depth: f.u("Depth", 15), range: f.u("Range", 20), top, bottom, left, right }
        }
        // ---- Manipulations
        "AutoCrop" => AutoCrop { tolerance: 0 },
        "Canvas" => {
            let [left, top, right, bottom] = f.list("Margin", [0; 4]);
            let percent = f.choice("MarginMode", &["AbsoluteSize", "PercentageOfCanvas"], 0) == 1;
            let margin_mode = if percent { CanvasMarginMode::PercentageOfCanvas } else { CanvasMarginMode::AbsoluteSize };
            Canvas { left, top, right, bottom, margin_mode, color: f.color("Color", "Transparent") }
        }
        "Crop" => {
            let [left, top, right, bottom] = f.list("Margin", [0; 4]).map(|v: i32| v.max(0) as u32);
            Crop { left, top, right, bottom }
        }
        "Flip" => {
            let both = [(f.b("Horizontally", false), FlipHorizontal), (f.b("Vertically", false), FlipVertical)];
            return Some(both.into_iter().filter(|(on, _)| *on).map(|(_, e)| e).collect());
        }
        "ForceProportions" => ForceProportions {
            proportional_width: f.u("ProportionalWidth", 1).max(1),
            proportional_height: f.u("ProportionalHeight", 1).max(1),
            method: if f.choice("Method", &["Grow", "Crop"], 0) == 1 { ProportionsMethod::Crop } else { ProportionsMethod::Grow },
            grow_fill_color: f.color("GrowFillColor", "Transparent"),
        },
        "Resize" => Resize {
            width: f.u("Width", 250),
            height: f.u("Height", 0),
            keep_aspect: f.u("Width", 250) == 0 || f.u("Height", 0) == 0,
            mode: match f.choice("Mode", &["ResizeAll", "ResizeIfBigger", "ResizeIfSmaller"], 0) {
                1 => ResizeMode::ResizeIfBigger,
                2 => ResizeMode::ResizeIfSmaller,
                _ => ResizeMode::ResizeAll,
            },
        },
        "Rotate" => Rotate { degrees: f.f("Angle", 0.0), upsize: f.b("Upsize", true), clip: f.b("Clip", false) },
        "RoundedCorners" => RoundedCorners { radius: f.u("CornerRadius", 20) },
        "Scale" => {
            let (w, h) = (f.f("WidthPercentage", 100.0), f.f("HeightPercentage", 0.0));
            // Captare keeps the shape.
            if w > 0.0 && h > 0.0 && !same(w, h) {
                return None;
            }
            Scale { percent: if w > 0.0 { w } else { h } }
        }
        "Skew" => Skew { horizontally: f.i("Horizontally", 0), vertically: f.i("Vertically", 0) },
        // ---- ShareX v22 ImageEditor effect names
        "DrawLine" => DrawLine {
            x1: f.i("StartX", 0),
            y1: f.i("StartY", 0),
            x2: f.i("EndX", 100),
            y2: f.i("EndY", 100),
            width: f.u("Thickness", 2).max(1),
            color: f.color("Color", "Red"),
            dash_style: match f.choice("DashStyle", &["Solid", "Dash", "Dot", "DashDot"], 0) {
                1 => DashStyle::Dash,
                2 => DashStyle::Dot,
                3 => DashStyle::DashDot,
                _ => DashStyle::Solid,
            },
        },
        "DrawShape" => DrawShape {
            shape: if f.choice("Shape", &["Rectangle", "Ellipse"], 0) == 1 { DrawShapeKind::Ellipse } else { DrawShapeKind::Rectangle },
            x: f.i("X", 0),
            y: f.i("Y", 0),
            width: f.u("Width", 100).max(1),
            height: f.u("Height", 100).max(1),
            stroke_width: f.u("BorderSize", 2),
            stroke_color: f.color("BorderColor", "Red"),
            fill_color: f.color("FillColor", "Transparent"),
            corner_radius: f.u("CornerRadius", 0),
        },
        "Rotate90CW" | "Rotate90ClockwiseImageEffect" => Rotate { degrees: 90.0, upsize: true, clip: false },
        "Rotate90CCW" | "Rotate90CounterClockwiseImageEffect" => Rotate { degrees: -90.0, upsize: true, clip: false },
        "Rotate180" | "Rotate180ImageEffect" => Rotate { degrees: 180.0, upsize: true, clip: false },
        "MacOSWindow" | "MacOSWindowImageEffect" => WindowFrame {
            style: FrameStyle::Mac,
            dark: f.b("DarkMode", false),
            title: f.s("Title", ""),
            corner_radius: f.u("CornerRadius", 0),
            shadow_size: f.u("ShadowSize", 0),
            padding: f.u("Padding", 0),
        },
        "Windows11" | "Windows11ImageEffect" => WindowFrame {
            style: FrameStyle::Windows,
            dark: f.b("DarkMode", false),
            title: f.s("Title", ""),
            corner_radius: f.u("CornerRadius", 0),
            shadow_size: f.u("ShadowSize", 0),
            padding: f.u("Padding", 0),
        },
        "InnerShadow" | "InnerShadowImageEffect" => InnerShadow { size: f.u("Size", 20), color: f.color("Color", "Black") },
        "EdgeFeather" | "EdgeFeatherImageEffect" => EdgeFeather { size: f.u("Size", 20) },
        "GradientOverlay" | "GradientOverlayImageEffect" => {
            GradientOverlay { from: f.color("StartColor", "Transparent"), to: f.color("EndColor", "Black"), angle: f.f("Angle", 90.0) }
        }
        _ => return None,
    }])
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn package(dir: &Path, config: &Value, files: &[(&str, &[u8])]) -> PathBuf {
        let p = dir.join("My Preset.sxie");
        let mut z = zip::ZipWriter::new(File::create(&p).unwrap());
        let o = zip::write::SimpleFileOptions::default();
        for (name, data) in [("Config.json", config.to_string().as_bytes())].iter().chain(files) {
            z.start_file(*name, o).unwrap();
            z.write_all(data).unwrap();
        }
        z.finish().unwrap();
        p
    }

    #[test]
    fn a_package_is_read() {
        let d = tempfile::tempdir().unwrap();
        let t = |c: &str| format!("ShareX.ImageEffectsLib.{c}, ShareX.ImageEffectsLib");
        let config = json!({"Name": "Paper", "Effects": [
            {"$type": t("Canvas"), "Margin": "0, 10, 20, 30", "Color": "128, 255, 0, 0", "Enabled": false},
            {"$type": t("DrawImage"), "ImageLocation": "%ShareXImageEffects%\\Paper\\logo.png", "Placement": 1024, "Offset": "3, -4"},
            {"$type": t("DrawImage"), "ImageLocation": "\\\\server\\share\\x.png"},
            {"$type": t("DrawImage"), "ImageLocation": "%ShareXImageEffects%\\..\\x.png"},
            {"$type": t("DrawText"), "TextFont": "Segoe UI, 18pt, style=Bold", "UseGradient": true, "Gradient": {"Type": 2, "Colors": [{"Color": "White", "Location": 100.0}, {"Color": "1, 2, 3"}]}},
            {"$type": t("Flip"), "Horizontally": true, "Vertically": true},
            {"$type": t("TornEdge"), "Sides": 3},
            {"$type": t("WaveEdge"), "Sides": "Left, Right"},
            {"$type": t("FromTheFuture")},
        ]});
        let files: &[(&str, &[u8])] = &[("Paper/logo.png", b"png"), ("../evil.png", b"x"), ("Paper/run.exe", b"x")];
        let p = package(d.path(), &config, files);
        let to = d.path().join("pictures");
        let got = import(&p, &to).unwrap();
        assert_eq!((got.preset.name.as_str(), &got.left_out[..]), ("Paper", &["FromTheFuture".to_string()][..]));
        let e = &got.preset.effects;
        assert_eq!(e.len(), 9);
        assert!(!e[0].enabled && e[1].enabled);
        assert_eq!(e[0].effect, ImageEffect::Canvas { left: 0, top: 10, right: 20, bottom: 30, margin_mode: CanvasMarginMode::AbsoluteSize, color: Rgba([255, 0, 0, 128]) });
        let picture = |i: usize| match &e[i].effect {
            ImageEffect::DrawImage { path, .. } => path.clone(),
            e => panic!("{e:?}"),
        };
        assert_eq!(fs::read(picture(1)).unwrap(), b"png");
        assert_eq!((picture(2), picture(3)), (String::new(), String::new()), "neither the network nor outside the folder");
        assert!(matches!(e[1].effect, ImageEffect::DrawImage { placement: Anchor::BottomRight, offset_x: 3, offset_y: -4, opacity: 100, .. }));
        match &e[4].effect {
            ImageEffect::DrawText { font_family, font_size, bold: true, gradient, .. } => {
                assert_eq!((font_family.as_str(), *font_size, gradient.angle), ("Segoe UI", 24.0, 45.0));
                assert_eq!(gradient.stops, [(0.0, Rgba([1, 2, 3, 255])), (1.0, Rgba::WHITE)]);
            }
            e => panic!("{e:?}"),
        }
        assert!(matches!(e[7].effect, ImageEffect::TornEdge { top: true, bottom: true, left: false, right: false, .. }));
        assert!(matches!(e[8].effect, ImageEffect::WaveEdge { top: false, bottom: false, left: true, right: true, .. }));
        assert!(!d.path().join("evil.png").exists() && !to.join("Paper/Paper/run.exe").exists());
        // Again: another folder, and what was there stays.
        fs::write(picture(1), b"mine").unwrap();
        let again = import(&p, &to).unwrap();
        assert_ne!(again.preset.effects[1].effect, e[1].effect);
        assert_eq!(fs::read(picture(1)).unwrap(), b"mine");
    }

    #[test]
    fn other_files_are_refused() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("x.sxie");
        fs::write(&p, "not a zip").unwrap();
        assert!(import(&p, d.path()).is_err());
        let mut z = zip::ZipWriter::new(File::create(&p).unwrap());
        z.start_file("a.png", zip::write::SimpleFileOptions::default()).unwrap();
        z.finish().unwrap();
        assert!(import(&p, d.path()).is_err());
    }

    /// Every effect of ShareX's list, without any value: its defaults.
    #[test]
    fn all_effects_are_known() {
        let v = json!({});
        let f = Fields { v: &v, dir: Path::new("") };
        for c in [
            "Alpha", "BlackWhite", "Brightness", "Colorize", "Contrast", "Gamma", "Grayscale", "Hue", "Inverse", "MatrixColor", "Polaroid", "ReplaceColor", "Saturation",
            "SelectiveColor", "Sepia", "DrawBackground", "DrawBackgroundImage", "DrawBorder", "DrawCheckerboard", "DrawImage", "DrawParticles", "DrawText", "DrawTextEx", "Blur",
            "ColorDepth", "EdgeDetect", "Emboss", "GaussianBlur", "Glow", "MatrixConvolution", "MeanRemoval", "Outline", "Pixelate", "RGBSplit", "Reflection", "Shadow", "Sharpen",
            "Slice", "Smooth", "TornEdge", "WaveEdge", "AutoCrop", "Canvas", "Crop", "Flip", "ForceProportions", "Resize", "Rotate", "RoundedCorners", "Scale", "Skew",
            "DrawLine", "DrawShape", "Rotate90CW", "Rotate90CCW", "Rotate180", "MacOSWindow", "Windows11", "InnerShadow", "EdgeFeather", "GradientOverlay",
        ] {
            assert!(effects(c, &f).is_some(), "{c}");
        }
    }
}
