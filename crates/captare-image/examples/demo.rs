//! Renders one of every annotation shape and a grid of image effects.
//!
//! `cargo run -p captare-image --example demo --release [-- <output dir>]`

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use captare_image::annotate::{ArrowHead, Document, Point, Shape, ShapeKind, Style};
use captare_image::tools::{combine, Align, Orientation};
use captare_image::{effects, encode, text, ImageEffect, Rgba, RgbaImage};


/// A fake app window over a gradient, so blur/pixelate/magnify have detail to work on.
fn backdrop(w: u32, h: u32) -> RgbaImage {
    let mut img = RgbaImage::from_fn(w, h, |x, y| {
        let t = x as f32 / w as f32;
        let u = y as f32 / h as f32;
        image::Rgba([(40.0 + 60.0 * t) as u8, (50.0 + 40.0 * u) as u8, (90.0 + 100.0 * (1.0 - t)) as u8, 255])
    });
    // Window card.
    let (cx, cy, cw, ch) = (60u32, 50u32, w - 120, h - 100);
    for y in cy..cy + ch {
        for x in cx..cx + cw {
            let title = y < cy + 36;
            img.put_pixel(x, y, if title { image::Rgba([235, 236, 240, 255]) } else { image::Rgba([250, 250, 252, 255]) });
        }
    }
    let mut pm = captare_image::to_pixmap(&img).unwrap();
    text::draw_text(&mut pm, "Account settings - Captare", 80.0, 58.0, 16.0, Rgba([60, 60, 70, 255]), "sans-serif", true, false);
    let lines = [
        "Email: someone@example.com",
        "API key: sk-live-9f8a7b6c5d4e3f2a1b0c",
        "Card ending in 4242 · expires 12/29",
        "The quick brown fox jumps over the lazy dog.",
        "Résumé naïve café - ünïcödé ✓ 漢字 → ←",
    ];
    for (i, l) in lines.iter().enumerate() {
        text::draw_text(&mut pm, l, 90.0, 110.0 + i as f32 * 40.0, 20.0, Rgba([30, 30, 40, 255]), "sans-serif", false, false);
    }
    // A button.
    text::draw_text(&mut pm, "Save changes", 840.0, 640.0, 18.0, Rgba([20, 90, 200, 255]), "sans-serif", true, false);
    captare_image::from_pixmap(&pm)
}

fn s(kind: ShapeKind, a: (f32, f32), b: (f32, f32), f: impl FnOnce(&mut Style)) -> Shape {
    let mut st = Style::default();
    f(&mut st);
    Shape::new(kind, Point::new(a.0, a.1), Point::new(b.0, b.1), st)
}

fn main() -> anyhow::Result<()> {
    let out = std::env::args().nth(1).map(PathBuf::from).unwrap_or_else(|| std::env::temp_dir().join("captare-demo"));
    std::fs::create_dir_all(&out)?;
    let mut d = Document::new(backdrop(1200, 760));
    let blue = Rgba([0x3d, 0xae, 0xe9, 255]);
    let yellow = Rgba([0xff, 0xe0, 0x3a, 255]);

    d.add(s(ShapeKind::Rectangle, (80.0, 98.0), (420.0, 140.0), |st| st.corner_radius = 8.0));
    d.add(s(ShapeKind::Pixelate, (175.0, 145.0), (520.0, 178.0), |st| st.effect_strength = 8.0));
    d.add(s(ShapeKind::Blur, (220.0, 185.0), (520.0, 218.0), |st| st.effect_strength = 8.0));
    d.add(s(ShapeKind::Highlighter { points: vec![Point::new(92.0, 280.0), Point::new(300.0, 279.0), Point::new(560.0, 281.0)] }, (0.0, 0.0), (0.0, 0.0), |st| {
        st.stroke = yellow;
        st.width = 8.0;
    }));
    d.add(s(ShapeKind::Highlight, (88.0, 310.0), (560.0, 338.0), |st| st.stroke = Rgba([0x7d, 0xf0, 0x9a, 255])));
    d.add(s(ShapeKind::Arrow { head: ArrowHead::End }, (720.0, 160.0), (540.0, 200.0), |st| st.width = 5.0));
    let mut arrow = s(ShapeKind::Arrow { head: ArrowHead::Both }, (640.0, 420.0), (900.0, 560.0), |st| st.stroke = blue);
    arrow.bend = Some(Point::new(0.5, 0.125));
    d.add(arrow);
    d.add(s(ShapeKind::Ellipse, (820.0, 620.0), (1000.0, 680.0), |st| {
        st.stroke = Rgba([0x22, 0xc5, 0x5e, 255]);
        st.width = 4.0;
    }));
    d.add(s(ShapeKind::Line, (90.0, 400.0), (560.0, 400.0), |st| {
        st.stroke = Rgba([0x8b, 0x5c, 0xf6, 255]);
        st.width = 3.0;
    }));
    let pts: Vec<Point> = (0..40).map(|i| {
        let t = i as f32 / 39.0;
        Point::new(100.0 + t * 300.0, 470.0 + (t * 12.0).sin() * 22.0)
    }).collect();
    d.add(s(ShapeKind::Freehand { points: pts }, (0.0, 0.0), (0.0, 0.0), |st| st.width = 4.0));
    for (i, (x, y)) in [(760.0, 130.0), (860.0, 300.0), (1010.0, 610.0)].into_iter().enumerate() {
        d.add(s(ShapeKind::Step { number: i as u32 + 1 }, (x, y), (x, y), |_| {}));
    }
    d.add(s(ShapeKind::Text { text: "Redact secrets\nbefore sharing".into(), background: true, outline: false }, (760.0, 220.0), (760.0, 220.0), |st| {
        st.stroke = Rgba::WHITE;
        st.fill = Rgba([0x1f, 0x29, 0x37, 235]);
        st.font_size = 22.0;
        st.bold = true;
    }));
    d.add(s(ShapeKind::Text { text: "Outlined text".into(), background: false, outline: true }, (620.0, 330.0), (620.0, 330.0), |st| {
        st.stroke = Rgba([0xef, 0x44, 0x44, 255]);
        st.font_size = 30.0;
        st.bold = true;
    }));
    d.add(s(ShapeKind::SpeechBalloon { text: "Click here to save your changes".into(), tail: Point::new(900.0, 632.0) }, (930.0, 480.0), (1130.0, 570.0), |st| {
        st.stroke = Rgba([0x1f, 0x29, 0x37, 255]);
        st.width = 2.0;
        st.font_size = 18.0;
    }));
    d.add(s(ShapeKind::Magnify, (200.0, 400.0), (360.0, 560.0), |st| {
        st.effect_strength = 2.5;
        st.stroke = Rgba::WHITE;
        st.width = 3.0;
    }));
    d.add(s(ShapeKind::SmartEraser, (300.0, 232.0), (560.0, 262.0), |st| st.shadow = false));
    d.add(s(ShapeKind::Cursor, (950.0, 650.0), (950.0, 650.0), |st| st.font_size = 22.0));
    let logo = encode::encode_png(&RgbaImage::from_fn(48, 48, |x, y| {
        let d = ((x as f32 - 24.0).powi(2) + (y as f32 - 24.0).powi(2)).sqrt();
        if d < 22.0 { image::Rgba([0xec, 0x48, 0x99, 255]) } else { image::Rgba([0, 0, 0, 0]) }
    }))?;
    d.add(s(ShapeKind::Image { png: Arc::new(logo) }, (1080.0, 60.0), (1128.0, 108.0), |st| st.shadow = true));
    let mut rot = s(ShapeKind::Rectangle, (600.0, 640.0), (760.0, 690.0), |st| {
        st.stroke = Rgba([0xf5, 0x9e, 0x0b, 255]);
        st.fill = Rgba([0xf5, 0x9e, 0x0b, 60]);
        st.corner_radius = 10.0;
    });
    rot.rotation = -8.0;
    d.add(rot);
    d.add(s(ShapeKind::Spotlight, (60.0, 50.0), (1140.0, 710.0), |st| {
        st.effect_strength = 35.0;
        st.corner_radius = 12.0;
    }));

    let t = Instant::now();
    let img = d.render();
    let full = t.elapsed();
    let t = Instant::now();
    let _preview = d.render_scaled(0.5);
    let preview = t.elapsed();
    let p = out.join("annotate_demo.png");
    std::fs::write(&p, encode::encode_png(&img)?)?;
    println!("{} ({}×{}, render {full:?}, 0.5× preview {preview:?})", p.display(), img.width(), img.height());

    // Cursor types, emoji, border styles and text alignment.
    {
        use captare_image::annotate::{BorderStyle, CursorType, TextAlign};
        let mut d = Document::new(RgbaImage::from_pixel(900, 330, image::Rgba([0xf4, 0xf5, 0xf7, 255])));
        for (i, ct) in CursorType::all().iter().enumerate() {
            let x = 40.0 + i as f32 * 60.0;
            d.add(s(ShapeKind::Cursor, (x, 40.0), (x, 40.0), |st| {
                st.font_size = 26.0;
                st.cursor_type = *ct;
            }));
        }
        for (i, e) in ["😀", "👍", "🔥", "✅", "🚀", "❤️"].iter().enumerate() {
            let x = 40.0 + i as f32 * 80.0;
            d.add(s(ShapeKind::Emoji { emoji: (*e).into() }, (x, 110.0), (x + 60.0, 170.0), |st| st.shadow = false));
        }
        for (i, b) in [BorderStyle::Solid, BorderStyle::Dash, BorderStyle::Dot, BorderStyle::DashDot, BorderStyle::DashDotDot].iter().enumerate() {
            let y = 200.0 + i as f32 * 24.0;
            d.add(s(ShapeKind::Line, (40.0, y), (420.0, y), |st| {
                st.border_style = *b;
                st.width = 4.0;
                st.stroke = Rgba([0x3b, 0x82, 0xf6, 255]);
            }));
        }
        for (i, a) in [TextAlign::Left, TextAlign::Center, TextAlign::Right].iter().enumerate() {
            let x = 470.0 + i as f32 * 140.0;
            d.add(s(ShapeKind::SpeechBalloon { text: "Aligned\ntext".into(), tail: Point::new(x + 30.0, 320.0) }, (x, 200.0), (x + 125.0, 280.0), |st| {
                st.text_align = *a;
                st.font_size = 18.0;
            }));
        }
        let mut c = s(ShapeKind::Clone { source: captare_core::Rect::new(40, 110, 220, 60) }, (560.0, 100.0), (870.0, 185.0), |st| st.shadow = true);
        c.style.shadow_color = Rgba([0x3b, 0x82, 0xf6, 200]);
        c.style.shadow_offset = Some((6.0, 6.0));
        d.add(c);
        let img = d.render();
        let p = out.join("annotate_extras.png");
        std::fs::write(&p, encode::encode_png(&img)?)?;
        println!("{}", p.display());
    }

    // Effects showcase: a small "screenshot" through several effects, labelled.
    let sample = captare_image::tools::crop(&backdrop(1200, 760), captare_core::Rect::new(40, 30, 560, 300));
    let sample = encode::thumbnail(&sample, 280, 0);
    // A small logo file for the image-based effects.
    let logo_path = out.join("demo_logo.png");
    std::fs::write(
        &logo_path,
        encode::encode_png(&RgbaImage::from_fn(64, 64, |x, y| {
            let d = ((x as f32 - 32.0).powi(2) + (y as f32 - 32.0).powi(2)).sqrt();
            if d < 28.0 { image::Rgba([0xfa, 0xcc, 0x15, 230]) } else { image::Rgba([0, 0, 0, 0]) }
        }))?,
    )?;
    let logo = logo_path.display().to_string();
    let mut looks: Vec<(String, Vec<ImageEffect>)> = vec![
        ("Original".into(), vec![]),
        ("Preset: Showcase".into(), captare_core::Config::default().effect_presets[0].active()),
    ];
    for mut e in ImageEffect::catalog() {
        // Make image-based effects visible and transparent-edge effects meaningful.
        if e.get_param("path").is_string() {
            e.set_param("path", serde_json::json!(logo));
        }
        if let ImageEffect::DrawBackgroundImage { tile, .. } = &mut e {
            *tile = true;
        }
        if let ImageEffect::MatrixConvolution { x1y1, x0y1, x2y1, x1y0, x1y2, .. } = &mut e {
            (*x1y1, *x0y1, *x2y1, *x1y0, *x1y2) = (5, -1, -1, -1, -1);
        }
        if let ImageEffect::MatrixColor { rr, rg, gg, gr, bb, .. } = &mut e {
            // Swap red and green.
            (*rr, *rg, *gg, *gr, *bb) = (0.0, 1.0, 0.0, 1.0, 1.0);
        }
        if let ImageEffect::ReplaceColor { auto_source_color, threshold, target_color, .. } = &mut e {
            (*auto_source_color, *threshold, *target_color) = (true, 60, Rgba([0xec, 0x48, 0x99, 255]));
        }
        if let ImageEffect::DrawTextEx { outline, shadow, use_gradient, .. } = &mut e {
            (*outline, *shadow, *use_gradient) = (true, true, true);
        }
        if let ImageEffect::Pixelate { border_size, .. } = &mut e {
            *border_size = 1;
        }
        if let ImageEffect::Reflection { skew, .. } = &mut e {
            *skew = true;
        }
        let needs_alpha = matches!(e, ImageEffect::Outline { .. } | ImageEffect::Glow { .. } | ImageEffect::DrawCheckerboard { .. } | ImageEffect::DrawBackgroundImage { .. });
        let mut chain = vec![];
        if needs_alpha {
            chain.push(ImageEffect::RoundedCorners { radius: 40 });
            chain.push(ImageEffect::Padding { size: 16, color: Rgba::TRANSPARENT });
        }
        let label = format!("{} · {}", e.category(), e.name());
        chain.push(e);
        looks.push((label, chain));
    }
    let t = Instant::now();
    let tiles: Vec<RgbaImage> = looks
        .iter()
        .map(|(name, fx)| {
            let img = effects::apply(sample.clone(), fx);
            // Label above, on a fixed-size neutral tile.
            let tile_w = 300;
            let tile_h = 230;
            let mut tile = RgbaImage::from_pixel(tile_w, tile_h, image::Rgba([0x2a, 0x2d, 0x34, 255]));
            let img = encode::thumbnail(&img, tile_w - 20, tile_h - 50);
            image::imageops::overlay(&mut tile, &img, ((tile_w - img.width()) / 2) as i64, 40 + ((tile_h - 50 - img.height()) / 2) as i64);
            let mut pm = captare_image::to_pixmap(&tile).unwrap();
            text::draw_text(&mut pm, name, 10.0, 8.0, 13.0, Rgba([0xe5, 0xe7, 0xeb, 255]), "sans-serif", true, false);
            captare_image::from_pixmap(&pm)
        })
        .collect();
    let rows: Vec<RgbaImage> = tiles
        .chunks(6)
        .map(|c| combine(c, Orientation::Horizontal, Align::Start, 8, Rgba([0x18, 0x1a, 0x1f, 255])))
        .collect::<anyhow::Result<_>>()?;
    let grid = combine(&rows, Orientation::Vertical, Align::Start, 8, Rgba([0x18, 0x1a, 0x1f, 255]))?;
    let p = out.join("effects_showcase.png");
    std::fs::write(&p, encode::encode_png(&grid)?)?;
    println!("{} ({}×{}, {:?})", p.display(), grid.width(), grid.height(), t.elapsed());
    Ok(())
}
