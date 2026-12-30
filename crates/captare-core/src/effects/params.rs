//! Effect metadata for generic UIs: names, categories and editable parameters.

use super::*;

/// Describes one editable field of an effect for a generic settings UI.
#[derive(Debug, Clone, PartialEq)]
pub struct ParamInfo {
    /// Serde field name (use with [`ImageEffect::get_param`] / [`ImageEffect::set_param`]).
    pub key: &'static str,
    pub label: &'static str,
    pub kind: ParamKind,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ParamKind {
    Int { min: i64, max: i64, step: i64 },
    Float { min: f64, max: f64, step: f64 },
    Bool,
    /// Value is a `"#rrggbbaa"` string.
    Color,
    Text,
    /// Value is a file or folder path string.
    Path,
    /// Value is one of these snake_case strings.
    Choice(&'static [&'static str]),
    /// Value is an [`Anchor`] snake_case string.
    Anchor,
    /// Value is a [`Gradient`] object.
    Gradient,
}

const fn int(key: &'static str, label: &'static str, min: i64, max: i64) -> ParamInfo {
    ParamInfo { key, label, kind: ParamKind::Int { min, max, step: 1 } }
}

const fn float(key: &'static str, label: &'static str, min: f64, max: f64, step: f64) -> ParamInfo {
    ParamInfo { key, label, kind: ParamKind::Float { min, max, step } }
}

const fn boolean(key: &'static str, label: &'static str) -> ParamInfo {
    ParamInfo { key, label, kind: ParamKind::Bool }
}

const fn color(key: &'static str, label: &'static str) -> ParamInfo {
    ParamInfo { key, label, kind: ParamKind::Color }
}

const fn text(key: &'static str, label: &'static str) -> ParamInfo {
    ParamInfo { key, label, kind: ParamKind::Text }
}

const fn path(key: &'static str, label: &'static str) -> ParamInfo {
    ParamInfo { key, label, kind: ParamKind::Path }
}

const fn choice(key: &'static str, label: &'static str, options: &'static [&'static str]) -> ParamInfo {
    ParamInfo { key, label, kind: ParamKind::Choice(options) }
}

const fn anchor(key: &'static str, label: &'static str) -> ParamInfo {
    ParamInfo { key, label, kind: ParamKind::Anchor }
}

const fn gradient(key: &'static str, label: &'static str) -> ParamInfo {
    ParamInfo { key, label, kind: ParamKind::Gradient }
}

/// Snake-case [`Anchor`] values, for UIs rendering [`ParamKind::Anchor`].
pub const ANCHORS: &[&str] = &["top_left", "top", "top_right", "left", "center", "right", "bottom_left", "bottom", "bottom_right"];

impl ImageEffect {
    pub fn name(&self) -> &'static str {
        use ImageEffect::*;
        match self {
            More { effect, .. } => MoreEffect::find(effect).map_or("Unknown Effect", |e| e.name),
            Resize { .. } => "Resize",
            Scale { .. } => "Scale",
            Rotate { .. } => "Rotate",
            FlipHorizontal => "Flip Horizontal",
            FlipVertical => "Flip Vertical",
            Crop { .. } => "Crop",
            AutoCrop { .. } => "Auto Crop",
            RoundedCorners { .. } => "Rounded Corners",
            Canvas { .. } => "Canvas",
            ForceProportions { .. } => "Force Proportions",
            Skew { .. } => "Skew",
            Border { .. } => "Border",
            Padding { .. } => "Padding",
            DrawBorder { .. } => "Border (Advanced)",
            Background { .. } => "Background",
            BackgroundGradient { .. } => "Gradient Background",
            DrawBackgroundImage { .. } => "Background Image",
            DrawCheckerboard { .. } => "Checkerboard",
            Watermark { .. } => "Text Watermark",
            WatermarkImage { .. } => "Image Watermark",
            DrawImage { .. } => "Image",
            DrawText { .. } => "Text",
            DrawTextEx { .. } => "Text (Styled)",
            DrawParticles { .. } => "Particles",
            Alpha { .. } => "Opacity",
            BlackWhite => "Black & White",
            Brightness { .. } => "Brightness",
            Colorize { .. } => "Colorize",
            Contrast { .. } => "Contrast",
            Gamma { .. } => "Gamma",
            Grayscale => "Grayscale",
            Hue { .. } => "Hue",
            Invert => "Invert",
            MatrixColor { .. } => "Color Matrix",
            Polaroid => "Polaroid",
            ReplaceColor { .. } => "Replace Color",
            Saturation { .. } => "Saturation",
            SelectiveColor { .. } => "Selective Color",
            Sepia => "Sepia",
            Blur { .. } => "Blur",
            ColorDepth { .. } => "Color Depth",
            EdgeDetect => "Edge Detect",
            Emboss => "Emboss",
            GaussianBlur { .. } => "Gaussian Blur",
            Glow { .. } => "Glow",
            MatrixConvolution { .. } => "Convolution Matrix",
            MeanRemoval => "Mean Removal",
            Outline { .. } => "Outline",
            Pixelate { .. } => "Pixelate",
            Reflection { .. } => "Reflection",
            RgbSplit { .. } => "RGB Split",
            Shadow { .. } => "Drop Shadow",
            Sharpen => "Sharpen",
            Slice { .. } => "Slice",
            Smooth => "Smooth",
            TornEdge { .. } => "Torn Edge",
            WaveEdge { .. } => "Wave Edge",
            AutoContrast => "Auto Contrast",
            Exposure { .. } => "Exposure",
            Levels { .. } => "Levels",
            Posterize { .. } => "Posterize",
            Solarize { .. } => "Solarize",
            Threshold { .. } => "Threshold",
            Vibrance { .. } => "Vibrance",
            TemperatureTint { .. } => "Temperature & Tint",
            ChannelSwap { .. } => "Channel Swap",
            Vignette { .. } => "Vignette",
            AddNoise { .. } => "Add Noise",
            MotionBlur { .. } => "Motion Blur",
            MedianFilter { .. } => "Median",
            UnsharpMask { .. } => "Unsharp Mask",
            WindowFrame { .. } => "Window Frame",
            DrawLine { .. } => "Draw Line",
            DrawShape { .. } => "Draw Shape",
            InnerShadow { .. } => "Inner Shadow",
            EdgeFeather { .. } => "Feather Edges",
            GradientOverlay { .. } => "Gradient Overlay",
        }
    }

    /// ShareX's effect category.
    pub fn category(&self) -> &'static str {
        use ImageEffect::*;
        match self {
            More { effect, .. } => MoreEffect::find(effect).map_or("Filters", |e| e.category),
            Resize { .. } | Scale { .. } | Rotate { .. } | FlipHorizontal | FlipVertical | Crop { .. } | AutoCrop { .. }
            | RoundedCorners { .. } | Canvas { .. } | ForceProportions { .. } | Skew { .. } => "Manipulations",
            Border { .. } | Padding { .. } | DrawBorder { .. } | Background { .. } | BackgroundGradient { .. }
            | DrawBackgroundImage { .. } | DrawCheckerboard { .. } | Watermark { .. } | WatermarkImage { .. }
            | DrawImage { .. } | DrawText { .. } | DrawTextEx { .. } | DrawParticles { .. } | DrawLine { .. } | DrawShape { .. } | WindowFrame { .. } | InnerShadow { .. }
            | EdgeFeather { .. } | GradientOverlay { .. } => "Drawings",
            Alpha { .. } | BlackWhite | Brightness { .. } | Colorize { .. } | Contrast { .. } | Gamma { .. } | Grayscale
            | Hue { .. } | Invert | MatrixColor { .. } | Polaroid | ReplaceColor { .. } | Saturation { .. }
            | SelectiveColor { .. } | Sepia | AutoContrast | Exposure { .. } | Levels { .. } | Posterize { .. }
            | Solarize { .. } | Threshold { .. } | Vibrance { .. } | TemperatureTint { .. } | ChannelSwap { .. } => "Adjustments",
            _ => "Filters",
        }
    }

    /// Editable fields, in display order.
    pub fn params(&self) -> Vec<ParamInfo> {
        use ImageEffect::*;
        match self {
            More { effect, .. } => MoreEffect::find(effect).map_or_else(Vec::new, |e| e.params.iter().map(|(p, _)| p.clone()).collect()),
            Resize { .. } => vec![
                int("width", "Width (0 = keep aspect)", 0, 32768),
                int("height", "Height (0 = keep aspect)", 0, 32768),
                boolean("keep_aspect", "Keep Aspect Ratio"),
                choice("mode", "Mode", &["resize_all", "resize_if_bigger", "resize_if_smaller"]),
            ],
            Scale { .. } => vec![float("percent", "Percent", 1.0, 1000.0, 5.0)],
            Rotate { .. } => vec![
                float("degrees", "Angle", -360.0, 360.0, 1.0),
                boolean("upsize", "Grow Canvas (No Clipping)"),
                boolean("clip", "Clip Instead of Shrinking"),
            ],
            FlipHorizontal | FlipVertical | BlackWhite | Grayscale | Invert | Polaroid | Sepia | EdgeDetect | Emboss
            | MeanRemoval | Sharpen | Smooth | AutoContrast => vec![],
            Crop { .. } => vec![int("left", "Left", 0, 32768), int("top", "Top", 0, 32768), int("right", "Right", 0, 32768), int("bottom", "Bottom", 0, 32768)],
            AutoCrop { .. } => vec![int("tolerance", "Tolerance", 0, 255)],
            RoundedCorners { .. } => vec![int("radius", "Corner Radius", 0, 2000)],
            Canvas { .. } => vec![
                int("left", "Left", -8192, 8192),
                int("top", "Top", -8192, 8192),
                int("right", "Right", -8192, 8192),
                int("bottom", "Bottom", -8192, 8192),
                choice("margin_mode", "Margin Mode", &["absolute_size", "percentage_of_canvas"]),
                color("color", "Fill Color"),
            ],
            ForceProportions { .. } => vec![
                int("proportional_width", "Width Ratio", 1, 1000),
                int("proportional_height", "Height Ratio", 1, 1000),
                choice("method", "Method", &["grow", "crop"]),
                color("grow_fill_color", "Fill Color"),
            ],
            Skew { .. } => vec![int("horizontally", "Horizontal Skew (px)", -4096, 4096), int("vertically", "Vertical Skew (px)", -4096, 4096)],
            Border { .. } => vec![int("width", "Width", 0, 1000), color("color", "Color")],
            Padding { .. } => vec![int("size", "Size", 0, 4096), color("color", "Color")],
            DrawBorder { .. } => vec![
                choice("border_type", "Type", &["outside", "inside"]),
                int("size", "Size", 1, 1000),
                choice("dash_style", "Dash Style", &["solid", "dash", "dot", "dash_dot"]),
                color("color", "Color"),
                boolean("use_gradient", "Use Gradient"),
                gradient("gradient", "Gradient"),
            ],
            Background { .. } => vec![color("color", "Color"), int("padding", "Padding", 0, 4096), int("radius", "Corner Radius", 0, 2000)],
            BackgroundGradient { .. } => vec![
                color("from", "From"),
                color("to", "To"),
                float("angle", "Angle", 0.0, 360.0, 5.0),
                int("padding", "Padding", 0, 4096),
                int("radius", "Corner Radius", 0, 2000),
            ],
            DrawBackgroundImage { .. } => vec![path("path", "Image File"), boolean("center", "Center"), boolean("tile", "Tile")],
            DrawCheckerboard { .. } => vec![int("size", "Cell Size", 1, 1000), color("color", "Color"), color("color2", "Second Color")],
            Watermark { .. } => vec![
                text("text", "Text"),
                color("color", "Color"),
                float("size", "Font Size", 4.0, 512.0, 1.0),
                anchor("anchor", "Placement"),
                int("margin", "Margin", 0, 4096),
            ],
            WatermarkImage { .. } => vec![
                path("path", "Image File"),
                anchor("anchor", "Placement"),
                int("margin", "Margin", 0, 4096),
                float("opacity", "Opacity", 0.0, 1.0, 0.05),
            ],
            DrawImage { .. } => vec![
                path("path", "Image File"),
                anchor("placement", "Placement"),
                int("offset_x", "Offset X", -8192, 8192),
                int("offset_y", "Offset Y", -8192, 8192),
                choice("size_mode", "Size Mode", &["dont_resize", "absolute_size", "percentage_of_watermark", "percentage_of_canvas"]),
                int("width", "Width", -1, 32768),
                int("height", "Height", -1, 32768),
                int("opacity", "Opacity %", 0, 100),
                boolean("tile", "Tile"),
                boolean("auto_hide", "Hide If Bigger than Image"),
            ],
            DrawText { .. } => vec![
                text("text", "Text"),
                anchor("placement", "Placement"),
                int("offset_x", "Offset X", -8192, 8192),
                int("offset_y", "Offset Y", -8192, 8192),
                boolean("auto_hide", "Hide If Bigger than Image"),
                text("font_family", "Font"),
                float("font_size", "Font Size", 4.0, 512.0, 1.0),
                boolean("bold", "Bold"),
                color("text_color", "Text Color"),
                boolean("draw_text_shadow", "Text Shadow"),
                color("text_shadow_color", "Shadow Color"),
                int("text_shadow_offset_x", "Shadow X", -100, 100),
                int("text_shadow_offset_y", "Shadow Y", -100, 100),
                int("corner_radius", "Corner Radius", 0, 500),
                int("padding", "Padding", 0, 500),
                boolean("draw_border", "Border"),
                color("border_color", "Border Color"),
                int("border_size", "Border Size", 0, 100),
                boolean("draw_background", "Background"),
                color("background_color", "Background Color"),
                boolean("use_gradient", "Gradient Background"),
                gradient("gradient", "Gradient"),
            ],
            DrawTextEx { .. } => vec![
                text("text", "Text"),
                anchor("placement", "Placement"),
                int("offset_x", "Offset X", -8192, 8192),
                int("offset_y", "Offset Y", -8192, 8192),
                float("angle", "Angle", -360.0, 360.0, 1.0),
                boolean("auto_hide", "Hide If Bigger than Image"),
                text("font_family", "Font"),
                float("font_size", "Font Size", 4.0, 1024.0, 1.0),
                boolean("bold", "Bold"),
                color("color", "Color"),
                boolean("use_gradient", "Gradient Fill"),
                gradient("gradient", "Gradient"),
                boolean("outline", "Outline"),
                int("outline_size", "Outline Size", 1, 100),
                color("outline_color", "Outline Color"),
                boolean("shadow", "Shadow"),
                int("shadow_offset_x", "Shadow X", -200, 200),
                int("shadow_offset_y", "Shadow Y", -200, 200),
                color("shadow_color", "Shadow Color"),
            ],
            DrawParticles { .. } => vec![
                path("folder", "Image Folder (empty = dots)"),
                color("color", "Dot Color"),
                int("count", "Count", 1, 1000),
                boolean("background", "Draw Behind Image"),
                boolean("random_size", "Random Size"),
                int("size_min", "Min Size", 1, 2048),
                int("size_max", "Max Size", 1, 2048),
                boolean("random_angle", "Random Angle"),
                int("angle_min", "Min Angle", 0, 360),
                int("angle_max", "Max Angle", 0, 360),
                boolean("random_opacity", "Random Opacity"),
                int("opacity_min", "Min Opacity %", 0, 100),
                int("opacity_max", "Max Opacity %", 0, 100),
                boolean("no_overlap", "No Overlap"),
                int("no_overlap_offset", "Overlap Offset", -500, 500),
                boolean("edge_overlap", "Allow Edge Overlap"),
                int("seed", "Random Seed", 0, 1_000_000),
            ],
            Alpha { .. } => vec![float("value", "Multiply", 0.0, 1.0, 0.05), float("addition", "Add", -1.0, 1.0, 0.05)],
            Brightness { .. } => vec![float("value", "Amount", -1.0, 1.0, 0.05)],
            Colorize { .. } => vec![color("color", "Color"), float("strength", "Strength", 0.0, 1.0, 0.05)],
            Contrast { .. } => vec![float("value", "Amount", -1.0, 3.0, 0.05)],
            Gamma { .. } => vec![float("value", "Gamma", 0.1, 5.0, 0.05)],
            Hue { .. } => vec![float("degrees", "Angle", 0.0, 360.0, 5.0)],
            MatrixColor { .. } => {
                const K: [(&str, &str); 20] = [
                    ("rr", "R←R"), ("rg", "R←G"), ("rb", "R←B"), ("ra", "R←A"), ("ro", "R Offset"),
                    ("gr", "G←R"), ("gg", "G←G"), ("gb", "G←B"), ("ga", "G←A"), ("go", "G Offset"),
                    ("br", "B←R"), ("bg", "B←G"), ("bb", "B←B"), ("ba", "B←A"), ("bo", "B Offset"),
                    ("ar", "A←R"), ("ag", "A←G"), ("ab", "A←B"), ("aa", "A←A"), ("ao", "A Offset"),
                ];
                K.iter().map(|(k, l)| float(k, l, -5.0, 5.0, 0.05)).collect()
            }
            ReplaceColor { .. } => vec![
                color("source_color", "Source Color"),
                boolean("auto_source_color", "Use Top-Left Pixel as Source"),
                color("target_color", "Target Color"),
                int("threshold", "Threshold", 0, 255),
            ],
            Saturation { .. } => vec![float("value", "Amount", -1.0, 3.0, 0.05)],
            SelectiveColor { .. } => vec![color("light_color", "Light Color"), color("dark_color", "Dark Color"), int("palette_size", "Palette Size", 2, 100)],
            Blur { .. } => vec![float("radius", "Radius", 0.0, 500.0, 1.0)],
            ColorDepth { .. } => vec![int("bits_per_channel", "Bits per Channel", 1, 8)],
            GaussianBlur { .. } => vec![int("radius", "Radius", 0, 500)],
            Glow { .. } => vec![
                int("size", "Size", 1, 500),
                float("strength", "Strength", 0.1, 10.0, 0.1),
                color("color", "Color"),
                boolean("use_gradient", "Use Gradient"),
                gradient("gradient", "Gradient"),
                int("offset_x", "Offset X", -500, 500),
                int("offset_y", "Offset Y", -500, 500),
            ],
            MatrixConvolution { .. } => vec![
                int("x0y0", "Top Left", -100, 100), int("x1y0", "Top", -100, 100), int("x2y0", "Top Right", -100, 100),
                int("x0y1", "Left", -100, 100), int("x1y1", "Center", -100, 100), int("x2y1", "Right", -100, 100),
                int("x0y2", "Bottom Left", -100, 100), int("x1y2", "Bottom", -100, 100), int("x2y2", "Bottom Right", -100, 100),
                float("factor", "Divisor", 0.01, 100.0, 0.5),
                int("offset", "Offset", 0, 255),
            ],
            Outline { .. } => vec![
                int("size", "Size", 1, 500),
                int("padding", "Padding", 0, 500),
                color("color", "Color"),
                boolean("outline_only", "Outline Only"),
            ],
            Pixelate { .. } => vec![int("size", "Block Size", 1, 1000), int("border_size", "Grid Size", 0, 50), color("border_color", "Grid Color")],
            Reflection { .. } => vec![
                float("percent", "Height %", 1.0, 100.0, 1.0),
                int("alpha", "Start Opacity", 0, 255),
                int("min_alpha", "End Opacity", 0, 255),
                int("offset", "Offset", -1000, 1000),
                boolean("skew", "Skew"),
                int("skew_size", "Skew Size", -1000, 1000),
            ],
            RgbSplit { .. } => vec![
                int("red_x", "Red X", -200, 200), int("red_y", "Red Y", -200, 200),
                int("green_x", "Green X", -200, 200), int("green_y", "Green Y", -200, 200),
                int("blue_x", "Blue X", -200, 200), int("blue_y", "Blue Y", -200, 200),
            ],
            Shadow { .. } => vec![
                float("radius", "Size", 0.0, 500.0, 1.0),
                int("offset_x", "Offset X", -1000, 1000),
                int("offset_y", "Offset Y", -1000, 1000),
                color("color", "Color"),
            ],
            Slice { .. } => vec![
                int("min_slice_height", "Min Slice Height", 1, 4096),
                int("max_slice_height", "Max Slice Height", 1, 4096),
                int("min_slice_shift", "Min Shift", -4096, 4096),
                int("max_slice_shift", "Max Shift", -4096, 4096),
            ],
            TornEdge { .. } => vec![
                int("depth", "Depth", 1, 1000),
                int("step", "Range", 2, 1000),
                boolean("top", "Top"),
                boolean("bottom", "Bottom"),
                boolean("left", "Left"),
                boolean("right", "Right"),
                boolean("curved_edges", "Curved Edges"),
            ],
            WaveEdge { .. } => vec![
                int("depth", "Depth", 1, 1000),
                int("range", "Range", 2, 1000),
                boolean("top", "Top"),
                boolean("bottom", "Bottom"),
                boolean("left", "Left"),
                boolean("right", "Right"),
            ],
            Exposure { .. } => vec![float("stops", "Stops", -5.0, 5.0, 0.1)],
            Levels { .. } => vec![
                int("input_black", "Input Black", 0, 255),
                int("input_white", "Input White", 0, 255),
                float("gamma", "Gamma", 0.1, 5.0, 0.05),
                int("output_black", "Output Black", 0, 255),
                int("output_white", "Output White", 0, 255),
            ],
            Posterize { .. } => vec![int("levels", "Levels", 2, 64)],
            Solarize { .. } => vec![int("threshold", "Threshold", 0, 255)],
            Threshold { .. } => vec![int("level", "Level", 0, 255)],
            Vibrance { .. } => vec![float("value", "Amount", -1.0, 1.0, 0.05)],
            TemperatureTint { .. } => vec![float("temperature", "Temperature", -100.0, 100.0, 1.0), float("tint", "Tint", -100.0, 100.0, 1.0)],
            ChannelSwap { .. } => {
                const CH: &[&str] = &["red", "green", "blue", "alpha"];
                vec![choice("red", "Red From", CH), choice("green", "Green From", CH), choice("blue", "Blue From", CH)]
            }
            Vignette { .. } => vec![float("strength", "Strength", 0.0, 1.0, 0.05), float("size", "Clear Area", 0.0, 1.0, 0.05), color("color", "Color")],
            AddNoise { .. } => vec![float("amount", "Amount", 0.0, 1.0, 0.02), boolean("monochrome", "Monochrome"), int("seed", "Random Seed", 0, 1_000_000)],
            MotionBlur { .. } => vec![int("distance", "Distance", 1, 500), float("angle", "Angle", 0.0, 360.0, 5.0)],
            MedianFilter { .. } => vec![int("radius", "Radius", 1, 10)],
            UnsharpMask { .. } => vec![float("radius", "Radius", 0.5, 100.0, 0.5), float("amount", "Amount", 0.0, 5.0, 0.1), int("threshold", "Threshold", 0, 255)],
            WindowFrame { .. } => vec![
                choice("style", "Style", &["mac", "windows"]),
                boolean("dark", "Dark"),
                text("title", "Title"),
                int("corner_radius", "Corner Radius (0 = auto)", 0, 200),
                int("shadow_size", "Shadow Size", 0, 200),
                int("padding", "Padding", 0, 500),
            ],
            DrawLine { .. } => vec![
                int("x1", "Start X", -10_000, 10_000),
                int("y1", "Start Y", -10_000, 10_000),
                int("x2", "End X", -10_000, 10_000),
                int("y2", "End Y", -10_000, 10_000),
                int("width", "Width", 1, 200),
                color("color", "Color"),
                choice("dash_style", "Dash Style", &["solid", "dash", "dot", "dash_dot"]),
            ],
            DrawShape { .. } => vec![
                choice("shape", "Shape", &["rectangle", "ellipse"]),
                int("x", "X", -10_000, 10_000),
                int("y", "Y", -10_000, 10_000),
                int("width", "Width", 1, 10_000),
                int("height", "Height", 1, 10_000),
                int("stroke_width", "Border Width", 0, 200),
                color("stroke_color", "Border Color"),
                color("fill_color", "Fill Color"),
                int("corner_radius", "Corner Radius", 0, 500),
            ],
            InnerShadow { .. } => vec![int("size", "Size", 1, 500), color("color", "Color")],
            EdgeFeather { .. } => vec![int("size", "Size", 1, 500)],
            GradientOverlay { .. } => vec![color("from", "From"), color("to", "To"), float("angle", "Angle", 0.0, 360.0, 5.0)],
        }
    }

    /// Current value of a field (see [`ImageEffect::params`]); `Null` if unknown.
    pub fn get_param(&self, key: &str) -> serde_json::Value {
        if let ImageEffect::More { effect, values } = self {
            return MoreEffect::find(effect).and_then(|e| e.get(values, key)).unwrap_or_default();
        }
        serde_json::to_value(self).ok().and_then(|v| v.get(key).cloned()).unwrap_or(serde_json::Value::Null)
    }

    /// Set a field; returns false (and leaves the effect unchanged) if the key is unknown
    /// or the value has the wrong type.
    pub fn set_param(&mut self, key: &str, value: serde_json::Value) -> bool {
        if key == "type" {
            return false;
        }
        if let ImageEffect::More { effect, values } = self {
            return MoreEffect::find(effect).is_some_and(|e| e.set(values, key, &value));
        }
        let Ok(mut v) = serde_json::to_value(&*self) else { return false };
        let Some(obj) = v.as_object_mut() else { return false };
        if !obj.contains_key(key) {
            return false;
        }
        obj.insert(key.to_string(), value);
        match serde_json::from_value::<ImageEffect>(v) {
            Ok(e) => {
                *self = e;
                true
            }
            Err(_) => false,
        }
    }
}
