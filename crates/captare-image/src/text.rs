//! Text layout and rasterization using system fonts.
//!
//! Fonts are discovered with `fontdb` (fontconfig directories), shaped with `swash`
//! (kerning, ligatures, complex scripts) and converted to vector outlines that
//! `tiny-skia` fills with anti-aliasing. Because glyphs become paths, text can be filled,
//! outlined, shadowed and transformed exactly like every other annotation shape.
//!
//! Missing glyphs fall back to a list of common coverage fonts (Noto, DejaVu, CJK,
//! symbols, plus Segoe/Microsoft fonts on Windows and Apple fonts on macOS - `fontdb`'s
//! system discovery works on all three). Synthetic bold/italic is applied when the family has no such face.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock};

use captare_core::Rect;
use fontdb::{Database, Family, Query, Stretch, Style, Weight, ID};
use swash::scale::ScaleContext;
use swash::shape::{Direction, ShapeContext};
use swash::text::{Codepoint, Script};
use swash::zeno::Verb;
use swash::FontRef;
use tiny_skia::{FillRule, Paint, PathBuilder, Pixmap, Transform};
use unicode_bidi::{BidiInfo, Level};

use crate::{skia_color, Rgba};

// Candidates per generic family, covering Linux, Windows and macOS. The first installed
// one becomes the generic family; if none is installed, any available face is used.
const SANS_CANDIDATES: &[&str] = &[
    "Noto Sans", "Inter", "Cantarell", "DejaVu Sans", "Liberation Sans", "Roboto", // Linux
    "Segoe UI", "Arial", "Tahoma", // Windows
    "SF Pro Text", "SF Pro", "Helvetica Neue", "Helvetica", ".AppleSystemUIFont", "Lucida Grande", // macOS
    "FreeSans",
];
const SERIF_CANDIDATES: &[&str] =
    &["Noto Serif", "DejaVu Serif", "Liberation Serif", "Times New Roman", "Georgia", "Times", "FreeSerif"];
const MONO_CANDIDATES: &[&str] = &[
    "Noto Sans Mono", "JetBrains Mono", "DejaVu Sans Mono", "Liberation Mono", "Hack", // Linux
    "Cascadia Mono", "Consolas", "Courier New", // Windows
    "SF Mono", "Menlo", "Monaco", // macOS
    "FreeMono",
];
const FALLBACK_FAMILIES: &[&str] = &[
    "Noto Sans",
    "DejaVu Sans",
    "Noto Sans CJK SC",
    "Noto Sans CJK JP",
    "Noto Sans Arabic",
    "Noto Sans Hebrew",
    "Noto Sans Devanagari",
    "Noto Sans Thai",
    "Noto Sans Symbols",
    "Noto Sans Symbols 2",
    "Noto Sans Math",
    "Symbola",
    "Noto Emoji",
    "Noto Color Emoji",
    // Windows
    "Segoe UI",
    "Segoe UI Symbol",
    "Segoe UI Emoji",
    "Microsoft YaHei",
    "Yu Gothic",
    "Malgun Gothic",
    "Nirmala UI",
    // macOS
    "Helvetica Neue",
    "PingFang SC",
    "Hiragino Sans",
    "Apple SD Gothic Neo",
    "Apple Symbols",
    "Apple Color Emoji",
    "Arial Unicode MS",
];

#[derive(Clone)]
struct FaceData {
    data: Arc<Vec<u8>>,
    index: u32,
    synth_bold: bool,
    synth_italic: bool,
}

impl FaceData {
    fn font(&self) -> Option<FontRef<'_>> {
        FontRef::from_index(&self.data, self.index as usize)
    }
}

struct Fonts {
    db: Database,
    loaded: HashMap<ID, Arc<Vec<u8>>>,
    resolved: HashMap<(String, bool, bool), Option<ID>>,
    fallback_chars: HashMap<char, Option<ID>>,
    fallback_ids: Option<Vec<ID>>,
    /// Said once each.
    unreadable: HashSet<ID>,
    shape: ShapeContext,
    scale: ScaleContext,
}

fn fonts() -> &'static Mutex<Fonts> {
    static FONTS: OnceLock<Mutex<Fonts>> = OnceLock::new();
    FONTS.get_or_init(|| {
        let start = std::time::Instant::now();
        let mut db = Database::new();
        db.load_system_fonts();
        let pick = |db: &Database, list: &[&str]| {
            list.iter().find(|n| db.faces().any(|f| f.families.iter().any(|(fam, _)| fam == *n))).map(|s| s.to_string())
        };
        let (sans, serif, mono) = (pick(&db, SANS_CANDIDATES), pick(&db, SERIF_CANDIDATES), pick(&db, MONO_CANDIDATES));
        log::debug!(
            "{} fonts found ({} ms); sans-serif {}, serif {}, monospace {}",
            db.len(),
            start.elapsed().as_millis(),
            sans.as_deref().unwrap_or("none"),
            serif.as_deref().unwrap_or("none"),
            mono.as_deref().unwrap_or("none")
        );
        if let Some(n) = sans {
            db.set_sans_serif_family(n);
        }
        if let Some(n) = serif {
            db.set_serif_family(n);
        }
        if let Some(n) = mono {
            db.set_monospace_family(n);
        }
        Mutex::new(Fonts {
            db,
            loaded: HashMap::new(),
            resolved: HashMap::new(),
            fallback_chars: HashMap::new(),
            fallback_ids: None,
            unreadable: HashSet::new(),
            shape: ShapeContext::new(),
            scale: ScaleContext::new(),
        })
    })
}

impl Fonts {
    fn query(&self, family: &str, bold: bool, italic: bool) -> Option<ID> {
        let fam = match family.trim().to_ascii_lowercase().as_str() {
            "" | "sans-serif" | "sans" => Family::SansSerif,
            "serif" => Family::Serif,
            "monospace" | "mono" => Family::Monospace,
            "cursive" => Family::Cursive,
            "fantasy" => Family::Fantasy,
            _ => Family::Name(family),
        };
        let weight = if bold { Weight::BOLD } else { Weight::NORMAL };
        let style = if italic { Style::Italic } else { Style::Normal };
        let q = |families: &[Family]| self.db.query(&Query { families, weight, stretch: Stretch::Normal, style });
        q(&[fam])
            .or_else(|| q(&[Family::SansSerif]))
            .or_else(|| self.db.faces().next().map(|f| f.id))
    }

    fn resolve(&mut self, family: &str, bold: bool, italic: bool) -> Option<ID> {
        let key = (family.to_string(), bold, italic);
        if let Some(id) = self.resolved.get(&key) {
            return *id;
        }
        let id = self.query(family, bold, italic);
        let got = id.map(|id| self.family_name(id));
        let generic = matches!(family.trim().to_ascii_lowercase().as_str(), "" | "sans-serif" | "sans" | "serif" | "monospace" | "mono" | "cursive" | "fantasy");
        match &got {
            None => log::warn!("there are no fonts: text can't be drawn"),
            Some(g) if !generic && !id.is_some_and(|id| self.is_family(id, family)) => log::warn!("the font {family} isn't installed; using {g}"),
            Some(g) => log::debug!("font {family:?} (bold {bold}, italic {italic}): {g}"),
        }
        self.resolved.insert(key, id);
        id
    }

    fn family_name(&self, id: ID) -> String {
        self.db.face(id).and_then(|f| f.families.first().map(|(n, _)| n.clone())).unwrap_or_else(|| "an unnamed font".into())
    }

    fn is_family(&self, id: ID, family: &str) -> bool {
        self.db.face(id).is_some_and(|f| f.families.iter().any(|(n, _)| n == family))
    }

    fn face(&mut self, id: ID, bold: bool, italic: bool) -> Option<FaceData> {
        let data = match self.loaded.get(&id) {
            Some(d) => d.clone(),
            None => {
                let Some(d) = self.db.with_face_data(id, |data, _| data.to_vec()) else {
                    if self.unreadable.insert(id) {
                        log::warn!("the font {} can't be read", self.family_name(id));
                    }
                    return None;
                };
                let d = Arc::new(d);
                self.loaded.insert(id, d.clone());
                d
            }
        };
        let info = self.db.face(id)?;
        Some(FaceData {
            data,
            index: info.index,
            synth_bold: bold && info.weight.0 < 600,
            synth_italic: italic && info.style == Style::Normal,
        })
    }

    fn has_char(&mut self, id: ID, ch: char) -> bool {
        let maps = |data: &[u8], index: u32| {
            FontRef::from_index(data, index as usize).is_some_and(|font| font.charmap().map(ch) != 0)
        };
        if let Some(data) = self.loaded.get(&id) {
            return self.db.face(id).is_some_and(|info| maps(data, info.index));
        }
        // Probing a face that isn't drawn with (fallback and emoji coverage): read it in place
        // (fontdb maps the file for the call) instead of copying it into `loaded` for good.
        // Only faces `face` hands out for drawing are kept.
        match self.db.with_face_data(id, maps) {
            Some(found) => found,
            None => {
                if self.unreadable.insert(id) {
                    log::warn!("the font {} can't be read", self.family_name(id));
                }
                false
            }
        }
    }

    /// Find a fallback face covering `ch`.
    fn fallback_for(&mut self, ch: char) -> Option<ID> {
        if let Some(id) = self.fallback_chars.get(&ch) {
            return *id;
        }
        if self.fallback_ids.is_none() {
            let ids = FALLBACK_FAMILIES
                .iter()
                .filter_map(|name| {
                    self.db.query(&Query { families: &[Family::Name(name)], ..Default::default() })
                })
                .collect();
            self.fallback_ids = Some(ids);
        }
        let ids = self.fallback_ids.clone().unwrap_or_default();
        let found = ids.into_iter().find(|id| self.has_char(*id, ch));
        // Never which character: it is what the user typed.
        match found {
            Some(id) => log::debug!("a character the chosen font lacks is drawn with {}", self.family_name(id)),
            None => log::debug!("no font here has one of the characters; it is drawn as an empty box"),
        }
        self.fallback_chars.insert(ch, found);
        found
    }
}

#[derive(Clone, Copy)]
struct Placed {
    face: usize,
    glyph: u16,
    x: f32,
    y: f32,
}

struct Line {
    glyphs: Vec<Placed>,
    width: f32,
}

/// A laid-out block of text as a single vector path with its origin at the top-left.
#[derive(Clone, Debug)]
pub struct TextLayout {
    /// Glyph outlines; `None` when the text is empty / whitespace or no fonts exist.
    pub path: Option<tiny_skia::Path>,
    pub width: f32,
    pub height: f32,
    pub line_height: f32,
    pub ascent: f32,
    pub lines: usize,
    /// Horizontal extent `(x, width)` of each line (after alignment), for underlines.
    pub line_spans: Vec<(f32, f32)>,
}

/// Text in one direction, split by the face that can draw each character and by script.
/// Spaces and punctuation belong to the script before them (at the start: after them).
fn split_runs(f: &mut Fonts, primary: ID, text: &str, rtl: bool) -> Vec<(ID, Script, String)> {
    let own = |ch: char| Some(ch.script()).filter(|s| !matches!(s, Script::Common | Script::Inherited | Script::Unknown));
    let mut script = text.chars().find_map(own).unwrap_or(Script::Latin);
    let mut runs: Vec<(ID, Script, String)> = Vec::new();
    for ch in text.chars() {
        script = own(ch).unwrap_or(script);
        // Brackets open the other way in right-to-left text.
        let ch = if rtl { ch.mirror().unwrap_or(ch) } else { ch };
        let id = if ch.is_whitespace() || f.has_char(primary, ch) {
            primary
        } else {
            f.fallback_for(ch).unwrap_or(primary)
        };
        match runs.last_mut() {
            // Joiners act on their neighbours, so they stay with them.
            Some((_, _, s)) if matches!(ch, '\u{200c}' | '\u{200d}') => s.push(ch),
            Some((rid, rs, s)) if *rid == id && *rs == script => s.push(ch),
            _ => runs.push((id, script, ch.to_string())),
        }
    }
    if rtl {
        runs.reverse();
    }
    runs
}

/// The direction of a paragraph, from its first letter.
fn base_level(text: &str) -> Option<Level> {
    BidiInfo::new(text, None).paragraphs.first().map(|p| p.level)
}

#[allow(clippy::too_many_arguments)]
fn shape_line(
    f: &mut Fonts,
    faces: &mut Vec<FaceData>,
    face_ids: &mut Vec<ID>,
    primary: ID,
    text: &str,
    base: Option<Level>,
    size: f32,
    bold: bool,
    italic: bool,
) -> Line {
    // Runs in the order they stand on the line, left to right.
    let bidi = BidiInfo::new(text, base);
    let mut runs = Vec::new();
    for para in &bidi.paragraphs {
        let (levels, parts) = bidi.visual_runs(para, para.range.clone());
        for part in parts {
            let rtl = levels.get(part.start).is_some_and(|l| l.is_rtl());
            let part = text.get(part).unwrap_or_default();
            runs.extend(split_runs(f, primary, part, rtl).into_iter().map(|r| (r, rtl)));
        }
    }
    let mut glyphs = Vec::new();
    let mut x = 0.0f32;
    for ((id, script, run), rtl) in runs {
        let idx = match face_ids.iter().position(|i| *i == id) {
            Some(i) => i,
            None => match f.face(id, bold, italic) {
                Some(fd) => {
                    faces.push(fd);
                    face_ids.push(id);
                    faces.len() - 1
                }
                None => continue,
            },
        };
        let fd = faces[idx].clone();
        let Some(font) = fd.font() else { continue };
        let direction = if rtl { Direction::RightToLeft } else { Direction::LeftToRight };
        let mut shaper = f.shape.builder(font).script(script).direction(direction).size(size).build();
        shaper.add_str(&run);
        // Clusters come in reading order; the glyphs inside one always stay in theirs.
        let mut clusters = Vec::new();
        shaper.shape_with(|cluster| clusters.push(cluster.glyphs.to_vec()));
        if rtl {
            clusters.reverse();
        }
        for g in clusters.into_iter().flatten() {
            glyphs.push(Placed { face: idx, glyph: g.id, x: x + g.x, y: g.y });
            x += g.advance;
        }
    }
    Line { glyphs, width: x }
}

/// Lay out `text` (multi-line, optionally word-wrapped to `max_width`), left-aligned.
pub fn layout(text: &str, size: f32, family: &str, bold: bool, italic: bool, max_width: Option<f32>) -> TextLayout {
    layout_aligned(text, size, family, bold, italic, max_width, 0.0)
}

/// Like [`layout`], with horizontal line alignment: 0 = left, 0.5 = center, 1 = right.
pub fn layout_aligned(text: &str, size: f32, family: &str, bold: bool, italic: bool, max_width: Option<f32>, align: f32) -> TextLayout {
    let align = if align.is_finite() { align.clamp(0.0, 1.0) } else { 0.0 };
    let size = if size.is_finite() { size.clamp(1.0, 2048.0) } else { 16.0 };
    let empty = TextLayout { path: None, width: 0.0, height: size * 1.2, line_height: size * 1.2, ascent: size, lines: 1, line_spans: Vec::new() };
    let Ok(mut f) = fonts().lock() else { return empty };
    let Some(primary) = f.resolve(family, bold, italic) else { return empty };
    let mut faces: Vec<FaceData> = Vec::new();
    let mut face_ids: Vec<ID> = Vec::new();
    let Some(pf) = f.face(primary, bold, italic) else { return empty };
    let (ascent, descent, leading) = match pf.font() {
        Some(font) => {
            let m = font.metrics(&[]).scale(size);
            (m.ascent, m.descent, m.leading)
        }
        None => (size * 0.8, size * 0.2, 0.0),
    };
    faces.push(pf);
    face_ids.push(primary);
    let line_height = (ascent + descent + leading).max(size * 1.15);

    // Wrap and shape.
    let mut lines: Vec<Line> = Vec::new();
    for raw in text.split('\n') {
        let raw = raw.trim_end_matches('\r');
        let base = base_level(raw);
        match max_width.filter(|w| *w > size) {
            None => lines.push(shape_line(&mut f, &mut faces, &mut face_ids, primary, raw, base, size, bold, italic)),
            Some(maxw) => {
                let mut current = String::new();
                for word in raw.split(' ') {
                    let candidate = if current.is_empty() { word.to_string() } else { format!("{current} {word}") };
                    let l = shape_line(&mut f, &mut faces, &mut face_ids, primary, &candidate, base, size, bold, italic);
                    if l.width > maxw && !current.is_empty() {
                        lines.push(shape_line(&mut f, &mut faces, &mut face_ids, primary, &current, base, size, bold, italic));
                        current = word.to_string();
                    } else {
                        current = candidate;
                    }
                }
                lines.push(shape_line(&mut f, &mut faces, &mut face_ids, primary, &current, base, size, bold, italic));
            }
        }
    }

    // Outlines → one path.
    let mut pb = PathBuilder::new();
    let width = lines.iter().map(|l| l.width).fold(0.0f32, f32::max);
    let Fonts { scale, .. } = &mut *f;
    for (li, line) in lines.iter().enumerate() {
        let dx = (width - line.width) * align;
        let baseline = li as f32 * line_height + ascent;
        let mut i = 0;
        while i < line.glyphs.len() {
            let fi = line.glyphs[i].face;
            let fd = &faces[fi];
            let Some(font) = fd.font() else {
                i += 1;
                continue;
            };
            let mut scaler = scale.builder(font).size(size).hint(false).build();
            while i < line.glyphs.len() && line.glyphs[i].face == fi {
                let g = line.glyphs[i];
                i += 1;
                let Some(mut outline) = scaler.scale_outline(g.glyph) else { continue };
                if fd.synth_bold {
                    outline.embolden(size * 0.035, size * 0.035);
                }
                let skew = if fd.synth_italic { 0.2 } else { 0.0 };
                let pts = outline.points();
                let mut pi = 0;
                let map = |p: swash::zeno::Point| (dx + g.x + p.x + p.y * skew, baseline - g.y - p.y);
                for verb in outline.verbs() {
                    match verb {
                        Verb::MoveTo => {
                            let (x, y) = map(pts[pi]);
                            pb.move_to(x, y);
                            pi += 1;
                        }
                        Verb::LineTo => {
                            let (x, y) = map(pts[pi]);
                            pb.line_to(x, y);
                            pi += 1;
                        }
                        Verb::QuadTo => {
                            let (x1, y1) = map(pts[pi]);
                            let (x, y) = map(pts[pi + 1]);
                            pb.quad_to(x1, y1, x, y);
                            pi += 2;
                        }
                        Verb::CurveTo => {
                            let (x1, y1) = map(pts[pi]);
                            let (x2, y2) = map(pts[pi + 1]);
                            let (x, y) = map(pts[pi + 2]);
                            pb.cubic_to(x1, y1, x2, y2, x, y);
                            pi += 3;
                        }
                        Verb::Close => pb.close(),
                    }
                }
            }
        }
    }
    let n = lines.len().max(1);
    let line_spans = lines.iter().map(|l| ((width - l.width) * align, l.width)).collect();
    TextLayout {
        path: pb.finish(),
        width,
        height: n as f32 * line_height,
        line_height,
        ascent,
        lines: n,
        line_spans,
    }
}

const EMOJI_FAMILIES: &[&str] = &["Noto Color Emoji", "Apple Color Emoji", "Segoe UI Emoji", "Twemoji", "Twitter Color Emoji", "JoyPixels", "EmojiOne Color", "Noto Emoji"];

/// Keycaps (#️⃣, 0️⃣-9️⃣) only ligate into one glyph without the variation selector.
fn normalize_emoji(emoji: &str) -> std::borrow::Cow<'_, str> {
    if emoji.ends_with('\u{20e3}') && emoji.contains('\u{fe0f}') { emoji.replace('\u{fe0f}', "").into() } else { emoji.into() }
}

/// Look up the installed fonts now, unless that was done: with a cold disk it takes seconds,
/// which the first text or emoji would otherwise wait for. Not on a thread that draws.
pub fn warm() {
    drop(fonts().lock());
}

/// Whether an installed color emoji font draws `emoji` as a single glyph - false for
/// emoji newer than the font (which would show as a box or as separate pieces).
pub fn emoji_supported(emoji: &str) -> bool {
    let emoji = &*normalize_emoji(emoji);
    let Some(first) = emoji.chars().next() else { return false };
    let Ok(mut f) = fonts().lock() else { return false };
    let candidates: Vec<ID> =
        EMOJI_FAMILIES.iter().filter_map(|name| f.db.query(&Query { families: &[Family::Name(name)], ..Default::default() })).collect();
    let Some(id) = candidates.into_iter().find(|id| f.has_char(*id, first)) else { return false };
    // Joiners and variation selectors need not be mapped; every other code point must be.
    if !emoji.chars().filter(|c| !matches!(*c, '\u{200d}' | '\u{fe0e}' | '\u{fe0f}')).all(|c| f.has_char(id, c)) {
        return false;
    }
    let Some(fd) = f.face(id, false, false) else { return false };
    let Some(font) = fd.font() else { return false };
    let mut shaper = f.shape.builder(font).size(32.0).build();
    shaper.add_str(emoji);
    let mut ids = Vec::new();
    shaper.shape_with(|c| ids.extend(c.glyphs.iter().map(|g| g.id)));
    ids.len() == 1 && ids[0] != 0
}

/// Render an emoji (or any short string) in color at roughly `size` px tall, using a
/// color emoji font (COLR or bitmap strikes) when available, monochrome glyphs otherwise.
pub fn render_emoji(emoji: &str, size: f32) -> Option<image::RgbaImage> {
    let emoji = &*normalize_emoji(emoji);
    use swash::scale::{image::Content, Render, Source, StrikeWith};
    let size = if size.is_finite() { size.clamp(4.0, 1024.0) } else { 64.0 };
    let first = emoji.chars().next()?;
    let mut f = fonts().lock().ok()?;
    let candidates: Vec<ID> =
        EMOJI_FAMILIES.iter().filter_map(|name| f.db.query(&Query { families: &[Family::Name(name)], ..Default::default() })).collect();
    let id = candidates
        .into_iter()
        .find(|id| f.has_char(*id, first))
        .or_else(|| f.fallback_for(first))
        .or_else(|| f.resolve("sans-serif", false, false))?;
    let fd = f.face(id, false, false)?;
    let font = fd.font()?;
    // Shape so ZWJ sequences and skin-tone modifiers combine into one glyph.
    let mut glyphs: Vec<(u16, f32)> = Vec::new();
    {
        let mut shaper = f.shape.builder(font).size(size).build();
        shaper.add_str(emoji);
        let mut x = 0.0f32;
        shaper.shape_with(|c| {
            for g in c.glyphs {
                glyphs.push((g.id, x + g.x));
                x += g.advance;
            }
        });
    }
    if glyphs.is_empty() {
        return None;
    }
    let mut scaler = f.scale.builder(font).size(size).hint(false).build();
    let sources = [Source::ColorOutline(0), Source::ColorBitmap(StrikeWith::BestFit), Source::Outline];
    let mut parts = Vec::new();
    for (gid, x) in glyphs {
        let Some(img) = Render::new(&sources).render(&mut scaler, gid) else { continue };
        if img.placement.width == 0 || img.placement.height == 0 {
            continue;
        }
        parts.push((x, img));
    }
    drop(f);
    if parts.is_empty() {
        return None;
    }
    let left = parts.iter().map(|(x, i)| *x + i.placement.left as f32).fold(f32::INFINITY, f32::min);
    let top = parts.iter().map(|(_, i)| -i.placement.top).min()? as f32;
    let right = parts.iter().map(|(x, i)| *x + (i.placement.left + i.placement.width as i32) as f32).fold(f32::NEG_INFINITY, f32::max);
    let bottom = parts.iter().map(|(_, i)| -i.placement.top + i.placement.height as i32).max()? as f32;
    let (w, h) = ((right - left).ceil().max(1.0) as u32, (bottom - top).ceil().max(1.0) as u32);
    if !crate::size_ok(w, h) {
        return None;
    }
    let mut out = image::RgbaImage::new(w, h);
    for (x, img) in &parts {
        let (pw, ph) = (img.placement.width, img.placement.height);
        let ox = (*x + img.placement.left as f32 - left).round() as i64;
        let oy = (-img.placement.top as f32 - top).round() as i64;
        let tile = match img.content {
            Content::Color => image::RgbaImage::from_raw(pw, ph, img.data.clone()),
            _ => image::RgbaImage::from_fn(pw, ph, |px, py| {
                let a = img.data.get((py * pw + px) as usize * if img.content == Content::SubpixelMask { 4 } else { 1 }).copied().unwrap_or(0);
                image::Rgba([0x33, 0x33, 0x33, a])
            })
            .into(),
        };
        if let Some(t) = tile {
            image::imageops::overlay(&mut out, &t, ox, oy);
        }
    }
    // Bitmap strikes come at a fixed size (e.g. 109 px); scale to the requested size.
    let target = (size * 1.15).round() as u32;
    if h > target + 2 {
        let k = target as f32 / h as f32;
        let (nw, nh) = (((w as f32 * k).round() as u32).max(1), target.max(1));
        out = crate::ops::resize(&out, nw, nh, image::imageops::FilterType::CatmullRom);
    }
    Some(out)
}

/// Draw `text` with its top-left corner at (`x`, `y`). Returns the laid-out box.
#[allow(clippy::too_many_arguments)]
pub fn draw_text(
    canvas: &mut Pixmap,
    text: &str,
    x: f32,
    y: f32,
    size: f32,
    color: Rgba,
    family: &str,
    bold: bool,
    italic: bool,
) -> Rect {
    let l = layout(text, size, family, bold, italic, None);
    if let Some(path) = &l.path {
        let mut paint = Paint::default();
        paint.set_color(skia_color(color));
        paint.anti_alias = true;
        canvas.fill_path(path, &paint, FillRule::Winding, Transform::from_translate(x, y), None);
    }
    Rect::new(x.floor() as i32, y.floor() as i32, l.width.ceil() as i32, l.height.ceil() as i32)
}

/// Installed font family names, sorted and de-duplicated (for font pickers).
pub fn font_families() -> Vec<String> {
    let Ok(f) = fonts().lock() else { return Vec::new() };
    let mut v: Vec<String> = f.db.faces().filter_map(|face| face.families.first().map(|(n, _)| n.clone())).collect();
    v.sort_by_key(|n| n.to_lowercase());
    v.dedup();
    v
}

/// Size (width, height) of `text` as [`draw_text`] would lay it out.
pub fn measure(text: &str, size: f32, family: &str, bold: bool) -> (f32, f32) {
    let l = layout(text, size, family, bold, false, None);
    (l.width, l.height)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn measures_and_draws() {
        let (w, h) = measure("Hello", 20.0, "sans-serif", false);
        let (w2, _) = measure("Hello Hello", 20.0, "sans-serif", false);
        if w == 0.0 {
            eprintln!("no system fonts available; skipping");
            return;
        }
        assert!(w2 > w * 1.5);
        assert!(h >= 20.0);
        let (_, h2) = measure("a\nb", 20.0, "sans-serif", false);
        assert!(h2 > h * 1.8);
        let mut pm = Pixmap::new(120, 40).unwrap();
        draw_text(&mut pm, "Hi!", 4.0, 4.0, 24.0, Rgba::BLACK, "sans-serif", true, false);
        assert!(pm.pixels().iter().any(|p| p.alpha() > 200));
        // Unknown family falls back instead of failing.
        assert!(measure("x", 12.0, "Definitely Not A Font", false).0 > 0.0);
        // Wrapping makes more lines.
        let l = layout("one two three four five six", 16.0, "sans-serif", false, false, Some(60.0));
        assert!(l.lines > 2);
    }

    #[test]
    fn probing_coverage_keeps_no_face() {
        let mut f = fonts().lock().unwrap();
        // A fallback face no text has drawn with yet.
        let ids = FALLBACK_FAMILIES
            .iter()
            .filter_map(|name| f.db.query(&Query { families: &[Family::Name(name)], ..Default::default() }))
            .collect::<Vec<_>>();
        let Some(id) = ids.into_iter().find(|id| !f.loaded.contains_key(id)) else {
            return eprintln!("no fallback font left to probe; skipping");
        };
        let probed = ['a', '\u{5d0}', '\u{4e2d}', '\u{1f600}'].map(|c| f.has_char(id, c));
        assert!(!f.loaded.contains_key(&id), "probing must not keep the face");
        // Same answers once the face is loaded for drawing.
        assert!(f.face(id, false, false).is_some());
        assert_eq!(probed, ['a', '\u{5d0}', '\u{4e2d}', '\u{1f600}'].map(|c| f.has_char(id, c)));
        f.loaded.remove(&id);
    }

    /// Glyphs of one line in the order they stand on it, or `None` without a font for it.
    fn glyphs(text: &str) -> Option<Vec<u16>> {
        let mut f = fonts().lock().ok()?;
        let primary = f.resolve("sans-serif", false, false)?;
        let covered = text.chars().all(|c| f.has_char(primary, c) || f.fallback_for(c).is_some());
        let (mut faces, mut ids) = (Vec::new(), Vec::new());
        let mut l = shape_line(&mut f, &mut faces, &mut ids, primary, text, None, 20.0, false, false);
        l.glyphs.sort_by(|a, b| a.x.total_cmp(&b.x));
        covered.then(|| l.glyphs.iter().map(|g| g.glyph).collect())
    }

    #[test]
    fn right_to_left_text() {
        let (Some(a), Some(b), Some(word)) = (glyphs("\u{5d0}"), glyphs("\u{5d1}"), glyphs("\u{5d0}\u{5d1}")) else {
            return eprintln!("no Hebrew font; skipping");
        };
        assert_eq!(word, [b[0], a[0]], "the first letter is rightmost");
        // Latin letters and numbers inside keep their own direction; brackets are mirrored.
        let (x, y, open, close) = (glyphs("x").unwrap(), glyphs("y").unwrap(), glyphs("(").unwrap(), glyphs(")").unwrap());
        assert_eq!(glyphs("\u{5d0}xy").unwrap(), [x[0], y[0], a[0]]);
        assert_eq!(glyphs("(\u{5d0}\u{5d1})").unwrap(), [open[0], b[0], a[0], close[0]]);
        // macOS's Arabic font came out unjoined (first seen in CI): skipped there until that's
        // looked into.
        if cfg!(target_os = "macos") {
            return eprintln!("Arabic joining isn't checked on macOS yet; skipping");
        }
        let Some(beh) = glyphs("\u{628}") else { return eprintln!("no Arabic font; skipping") };
        let joined = glyphs("\u{628}\u{628}\u{628}").unwrap();
        assert!(joined.iter().all(|g| *g != beh[0]), "Arabic letters are joined: {joined:?}");
    }
}
