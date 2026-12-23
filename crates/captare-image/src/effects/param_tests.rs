//! Every editable parameter of every catalog effect must be able to change the output
//! (the Image Effects window edits presets through `set_param`, with a live preview).

use super::apply_one;
use captare_core::effects::{ImageEffect, ParamKind, ANCHORS};
use image::{Rgba as Px, RgbaImage};
use serde_json::{json, Value};

/// A sample with gradients, edges, text-like detail and a uniform border, so geometry,
/// colour and detection effects all have something to work on.
fn sample() -> RgbaImage {
    RgbaImage::from_fn(96, 64, |x, y| {
        if x < 6 || y < 6 || x >= 90 || y >= 58 {
            return Px([250, 250, 250, 255]);
        }
        // A transparent hole for alpha-driven effects (outline, checkerboard).
        if (40..56).contains(&x) && (24..40).contains(&y) {
            return Px([0, 0, 0, 0]);
        }
        let stripe = if (x / 5 + y / 7) % 2 == 0 { 40 } else { 0 };
        Px([(x * 2 + stripe) as u8, (y * 3) as u8, ((x + y) * 2) as u8, 255])
    })
}

/// Candidate values for a parameter that differ from `cur`.
fn alternatives(kind: &ParamKind, cur: &Value) -> Vec<Value> {
    match kind {
        ParamKind::Int { min, max, .. } => {
            let c = cur.as_i64().unwrap_or(0);
            let mut v: Vec<i64> = vec![c + 7, c - 7, c + 40, c - 40, c * 2 + 3, (*min).max(1), *min, (min + max) / 2, (*max).min(300)];
            v.retain(|x| x != &c && x >= min && x <= max);
            v.into_iter().map(|x| json!(x)).collect()
        }
        ParamKind::Float { min, max, .. } => {
            let c = cur.as_f64().unwrap_or(0.0);
            let mut v = vec![c + 0.5, c - 0.5, c + 3.0, c * 2.0 + 1.0, c + 45.0, *min, (min + max) / 2.0, max.min(200.0)];
            v.retain(|x| (x - c).abs() > 1e-6 && x >= min && x <= max);
            v.into_iter().map(|x| json!(x)).collect()
        }
        ParamKind::Bool => vec![json!(!cur.as_bool().unwrap_or(false))],
        ParamKind::Color => ["#ff0000", "#00ff0080", "#000000", "#ffffff"].iter().filter(|c| Some(**c) != cur.as_str()).map(|c| json!(c)).collect(),
        ParamKind::Text => vec![json!("Hello"), json!("monospace"), json!("serif"), json!("")],
        ParamKind::Path => vec![],
        ParamKind::Choice(opts) => opts.iter().filter(|o| Some(**o) != cur.as_str()).map(|o| json!(o)).collect(),
        ParamKind::Anchor => ANCHORS.iter().filter(|o| Some(**o) != cur.as_str()).map(|o| json!(o)).collect(),
        ParamKind::Gradient => vec![json!({"stops": [[0.0, "#ff0000"], [1.0, "#0000ff"]], "angle": 30.0})],
    }
}

/// Settings a parameter only matters with (a toggle that enables it, a source image…).
fn partners(e: &ImageEffect, key: &str, dir: &std::path::Path) -> Vec<(&'static str, Value)> {
    use ImageEffect::*;
    let png = json!(dir.join("w.png").display().to_string());
    let folder = json!(dir.display().to_string());
    match (e, key) {
        (Rotate { .. }, "upsize") => vec![("degrees", json!(30.0))],
        (Rotate { .. }, "clip") => vec![("degrees", json!(30.0)), ("upsize", json!(false))],
        (Resize { .. }, "keep_aspect" | "mode") => vec![("width", json!(200))],
        (Canvas { .. }, "margin_mode" | "color") => vec![("left", json!(10))],
        (ForceProportions { .. }, "method" | "grow_fill_color") => vec![("proportional_width", json!(3))],
        (AddNoise { .. }, "monochrome" | "seed") => vec![("amount", json!(0.4))],
        (UnsharpMask { .. }, "radius" | "threshold") => vec![("amount", json!(2.0))],
        (DrawBorder { .. } | DrawText { .. } | DrawTextEx { .. } | Glow { .. }, "gradient") => vec![("use_gradient", json!(true))],
        (DrawImage { .. }, "width" | "height") => vec![("path", png), ("size_mode", json!("absolute_size"))],
        (DrawImage { .. }, "size_mode") => vec![("path", png), ("width", json!(50))],
        (DrawImage { .. }, "auto_hide") => vec![("path", png), ("size_mode", json!("absolute_size")), ("width", json!(300))],
        (DrawBackgroundImage { .. } | WatermarkImage { .. } | DrawImage { .. }, k) if k != "path" => vec![("path", png)],
        // Text far larger than the test image, so hiding text that doesn't fit always shows,
        // whatever the system's fonts measure.
        (DrawText { .. } | DrawTextEx { .. }, "auto_hide") => vec![("font_size", json!(120.0)), ("placement", json!("center"))],
        (DrawTextEx { .. }, "outline_size" | "outline_color") => vec![("outline", json!(true))],
        (DrawTextEx { .. }, "shadow_offset_x" | "shadow_offset_y" | "shadow_color") => vec![("shadow", json!(true))],
        (DrawParticles { .. }, "angle_min" | "angle_max") => vec![("folder", folder), ("random_angle", json!(true))],
        (DrawParticles { .. }, "no_overlap_offset") => vec![("no_overlap", json!(true)), ("count", json!(200))],
        (ReplaceColor { .. }, "source_color" | "target_color") => vec![("threshold", json!(60))],
        (Pixelate { .. }, "border_color") => vec![("border_size", json!(2))],
        (Reflection { .. }, "skew_size") => vec![("skew", json!(true))],
        (More { effect, .. }, k) => match (effect.as_str(), k) {
            ("chain_link_border", "shine") => vec![("wire_width", json!(4.0))],
            ("fake_cursor", "count") => vec![("size", json!(3.0))],
            ("minecraft_grass", "grass_rows") => vec![("block_size", json!(4))],
            ("tilt_shift", "center_x") => vec![("mode", json!("radial"))],
            ("tile_shuffle", "gap_color") => vec![("gap", json!(4.0))],
            _ => vec![],
        },
        _ => vec![],
    }
}

/// A small non-square image (for image-drawing effects), in a fresh folder.
fn image_dir() -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("captare-fx-params-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let w = RgbaImage::from_fn(24, 12, |x, y| Px([200, (x * 10) as u8, (y * 20) as u8, if x < 4 { 120 } else { 255 }]));
    w.save(dir.join("w.png")).unwrap();
    dir
}

#[test]
fn every_parameter_changes_the_output() {
    let img = sample();
    let dir = image_dir();
    let mut dead = Vec::new();
    for base in ImageEffect::catalog() {
        for p in base.params() {
            // The sample's ground is all one color: these have a test of their own.
            if base.name() == "Remove Background" && p.key != "feather" {
                continue;
            }
            let mut start = base.clone();
            for (k, v) in partners(&base, p.key, &dir) {
                assert!(start.set_param(k, v), "{}: cannot set partner {k}", base.name());
            }
            let before = apply_one(img.clone(), &start);
            let cur = start.get_param(p.key);
            let alts = alternatives(&p.kind, &cur);
            if alts.is_empty() {
                continue;
            }
            let mut changed = false;
            for alt in alts {
                let mut e = start.clone();
                assert!(e.set_param(p.key, alt.clone()), "{}: set_param({}, {alt}) rejected", base.name(), p.key);
                if apply_one(img.clone(), &e) != before {
                    changed = true;
                    break;
                }
            }
            if !changed {
                dead.push(format!("{} / {}", base.name(), p.key));
            }
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
    assert!(dead.is_empty(), "parameters with no visible effect: {dead:#?}");
}
