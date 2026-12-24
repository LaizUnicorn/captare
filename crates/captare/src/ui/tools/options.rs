//! What was last chosen in the tool windows, kept between sessions, and the form pieces
//! that change it.

use super::*;
use crate::i18n::n_;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Options {
    pub combine: Combine,
    pub thumbs: Thumbs,
    pub sheet: Sheet,
    pub index: Index,
    pub convert: Convert,
    pub gif: Gif,
    pub network: Network,
}

/// Image Combiner.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Combine {
    pub stacked: bool,
    pub align: Align,
    pub spacing: u32,
    /// Start a new row (or column) after so many pictures; 0: never.
    pub wrap: u32,
    pub background: Ground,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Align {
    Start,
    Center,
    End,
}

/// What is behind pictures that don't fill their place.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Ground {
    Transparent,
    /// The color of the first picture's corner.
    Edge,
    White,
    Black,
}

impl Ground {
    pub fn color(self, first: Option<&RgbaImage>) -> captare_core::effects::Rgba {
        use captare_core::effects::Rgba;
        match self {
            Ground::Transparent => Rgba::TRANSPARENT,
            Ground::Edge => first.filter(|i| i.width() > 0 && i.height() > 0).map_or(Rgba::TRANSPARENT, |i| Rgba(i.get_pixel(0, 0).0)),
            Ground::White => Rgba::WHITE,
            Ground::Black => Rgba([0, 0, 0, 255]),
        }
    }
}

/// Image Thumbnailer.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Thumbs {
    pub width: u32,
    /// 0: as high as the width makes it.
    pub height: u32,
    pub jpeg: bool,
    pub quality: u32,
    pub folder: Option<PathBuf>,
}

/// Video Thumbnailer.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Sheet {
    pub count: u32,
    pub columns: u32,
    pub width: u32,
    pub padding: u32,
    pub spacing: u32,
    pub times: bool,
    pub info: bool,
    pub shadow: bool,
    pub border: bool,
    /// Take the pictures at random moments instead of evenly spread ones.
    pub random: bool,
    /// Save every picture as a file of its own instead of one sheet.
    pub separate: bool,
}

/// Directory Indexer.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Index {
    pub format: usize,
    pub depth: u32,
    pub hidden: bool,
    pub files: bool,
    pub sizes: bool,
    pub full_path: bool,
    pub footer: bool,
    /// Text: spaces instead of lines.
    pub plain: bool,
    /// JSON without line breaks.
    pub compact: bool,
    /// HTML: a style sheet of the user's.
    pub css: Option<PathBuf>,
}

/// Image Converter.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Convert {
    pub quality: u32,
    pub png: captare_core::config::PngCompression,
    pub transparency: bool,
    /// Behind see-through parts that can't be kept.
    pub background: u32,
    pub gif_quality: GifQuality,
    /// `$filename` stands for the picture's own name.
    pub name: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum GifQuality {
    Fast,
    Normal,
    Best,
}

impl GifQuality {
    /// The encoder's own measure: 1 is slow and best, 30 is fast.
    pub fn speed(self) -> i32 {
        match self {
            GifQuality::Fast => 30,
            GifQuality::Normal => 10,
            GifQuality::Best => 1,
        }
    }

    pub fn choices() -> [(GifQuality, &'static str); 3] {
        [(GifQuality::Fast, tr("Fast")), (GifQuality::Normal, tr("Normal")), (GifQuality::Best, tr("Best"))]
    }
}

/// Animated GIF Maker.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Gif {
    pub delay: u32,
    pub scale: u32,
    pub forever: bool,
    pub plays: u32,
    pub quality: GifQuality,
}

/// Network Monitor.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Network {
    /// 0: all of them; 1 Cloudflare, 2 Google, 3 Quad9.
    pub server: u8,
    /// Seconds between checks.
    pub every: u64,
    /// What the graph shows; 0: everything since the window opened.
    pub minutes: u64,
}

impl Default for Network {
    fn default() -> Self {
        Network { server: 0, every: 2, minutes: 5 }
    }
}

impl Default for Combine {
    fn default() -> Self {
        Combine { stacked: false, align: Align::Center, spacing: 0, wrap: 0, background: Ground::Transparent }
    }
}

impl Default for Thumbs {
    fn default() -> Self {
        Thumbs { width: 256, height: 0, jpeg: false, quality: 90, folder: None }
    }
}

impl Default for Sheet {
    fn default() -> Self {
        Sheet { count: 12, columns: 2, width: 320, padding: 8, spacing: 8, times: true, info: false, shadow: false, border: false, random: false, separate: false }
    }
}

impl Default for Index {
    fn default() -> Self {
        Index { format: 0, depth: 0, hidden: false, files: true, sizes: true, full_path: false, footer: false, plain: false, compact: false, css: None }
    }
}

impl Default for Convert {
    fn default() -> Self {
        Convert { quality: 90, png: Default::default(), transparency: true, background: 0xffffff, gif_quality: GifQuality::Normal, name: ORIGINAL.into() }
    }
}

impl Default for Gif {
    fn default() -> Self {
        Gif { delay: 500, scale: 100, forever: true, plays: 1, quality: GifQuality::Normal }
    }
}

/// Stands for a file's own name, without its extension.
pub(crate) const ORIGINAL: &str = "$filename";

/// The name for a converted `input`: `pattern` with its own name filled in.
pub(crate) fn named(pattern: &str, input: &Path) -> String {
    let own = input.file_stem().unwrap_or_default().to_string_lossy();
    let pattern = if pattern.trim().is_empty() { ORIGINAL } else { pattern.trim() };
    pattern.replace(ORIGINAL, &own)
}

impl Options {
    fn path() -> PathBuf {
        captare_core::paths::data_dir().join("tool-options.json")
    }

    pub fn load() -> Options {
        std::fs::read(Self::path())
            .ok()
            .and_then(|b| serde_json::from_slice(&b).inspect_err(|e| log::warn!("the tools' options can't be read, using the defaults: {e}")).ok())
            .unwrap_or_default()
    }

    /// Keep what a tool was used with. `set` changes only that tool's part: another tool's
    /// window may have saved its own meanwhile.
    pub fn keep(set: impl FnOnce(&mut Options)) {
        static GUARD: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _lock = GUARD.lock().unwrap_or_else(|e| e.into_inner());
        let old = Self::load();
        let mut new = old.clone();
        set(&mut new);
        if new == old {
            return;
        }
        let r = serde_json::to_vec_pretty(&new).map_err(anyhow::Error::from).and_then(|b| Ok(captare_core::fsutil::replace(&Self::path(), &b)?));
        if let Err(e) = r {
            log::warn!("the tools' options can't be saved: {e:#}");
        }
    }
}

impl ToolView {
    /// A choice between a few values of an option.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn choice<T: Clone + PartialEq + 'static>(&self, id: &'static str, label: &'static str, options: &[(T, &'static str)], now: &T, set: fn(&mut ToolView, T), t: &Theme, cx: &mut Context<Self>) -> gpui::Div {
        let ent = cx.entity();
        let pick = move |to: T, cx: &mut App| {
            ent.update(cx, |v, cx| {
                set(v, to);
                cx.notify();
            })
        };
        row(label, None, segmented(id, options, now, pick, t), t)
    }

    pub(super) fn toggle(&self, id: &'static str, label: &'static str, on: bool, set: fn(&mut ToolView, bool), t: &Theme, cx: &mut Context<Self>) -> gpui::Div {
        let flip = cx.listener(move |v: &mut ToolView, _: &gpui::ClickEvent, _, cx| {
            set(v, !on);
            cx.notify();
        });
        row(label, None, switch(id, on, t).on_click(flip), t)
    }

    /// Where files go: `folder`, or beside the original when none is chosen.
    pub(super) fn folder_row(&self, folder: &Option<PathBuf>, set: fn(&mut ToolView, Option<PathBuf>), t: &Theme, cx: &mut Context<Self>) -> gpui::Div {
        let label = folder.as_ref().map(|d| d.display().to_string()).unwrap_or_else(|| tr("Same folder as each original").into());
        div()
            .flex()
            .items_center()
            .gap_2()
            .child(icon_text_button("out-dir", "folder", tr("Output Folder…"), ButtonKind::Normal, t).on_click(cx.listener(move |v, _, _, cx| v.choose(tr("Choose Output Folder"), true, &[], set, cx))))
            .when(folder.is_some(), |d| {
                d.child(icon_button("close", tr("Use Original Folders"), t).on_click(cx.listener(move |v, _, _, cx| {
                    set(v, None);
                    cx.notify();
                })))
            })
            .child(div().flex_1().min_w_0().truncate().text_sm().text_color(t.text_muted).child(label))
    }

    /// Ask for a file or folder that is an option, not the tool's input.
    pub(super) fn choose(&mut self, title: &'static str, folder: bool, filter: crate::ui::dialogs::Filter, set: fn(&mut ToolView, Option<PathBuf>), cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let r = cx.background_spawn(async move { crate::ui::dialogs::open_file_dialog(title, false, folder, filter) }).await;
            let _ = this.update(cx, |v, cx| {
                match r {
                    Ok(f) => {
                        if let Some(f) = f.into_iter().next() {
                            set(v, Some(f));
                        }
                    }
                    Err(e) => {
                        crate::trail::error("file dialog failed", &e);
                        v.s.status = format!("{e:#}")
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// The files chosen, in the order they are used, to move and take out.
    pub(super) fn order_list(&self, t: &Theme, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        if self.s.files.is_empty() {
            return None;
        }
        let mut list = div().id("order").flex().flex_col().flex_none().gap_0p5().max_h(px(180.0));
        for (i, f) in self.s.files.iter().enumerate() {
            let step = |id: String, label: &'static str, to: Option<usize>, cx: &mut Context<Self>| {
                button(gpui::ElementId::Name(id.into()), label, ButtonKind::Ghost, t).on_click(cx.listener(move |v, _, _, cx| {
                    if let Some(to) = to.filter(|to| *to < v.s.files.len() && i < v.s.files.len()) {
                        v.s.files.swap(i, to);
                        cx.notify();
                    }
                }))
            };
            list = list.child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_2()
                    .rounded_md()
                    .bg(t.surface)
                    .child(div().w(px(28.0)).text_xs().text_color(t.text_muted).child((i + 1).to_string()))
                    .child(div().flex_1().min_w_0().truncate().text_sm().child(f.file_name().unwrap_or_default().to_string_lossy().into_owned()))
                    .child(step(format!("dn-{i}"), "↓", Some(i + 1), cx))
                    .child(step(format!("up-{i}"), "↑", i.checked_sub(1), cx))
                    .child(icon_button("close", tr("Remove"), t).id(gpui::ElementId::Name(format!("rm-{i}").into())).on_click(cx.listener(move |v, _, _, cx| {
                        if i < v.s.files.len() {
                            v.s.files.remove(i);
                            cx.notify();
                        }
                    }))),
            );
        }
        Some(crate::ui::scroll::scrolls("order-bar", list))
    }

    pub(super) fn combiner_ui(&mut self, t: &Theme, cx: &mut Context<Self>) -> gpui::Div {
        let o = self.o.combine.clone();
        let sides = if o.stacked { [tr("Left"), tr("Center"), tr("Right")] } else { [tr("Top"), tr("Center"), tr("Bottom")] };
        let aligns = [(Align::Start, sides[0]), (Align::Center, sides[1]), (Align::End, sides[2])];
        let grounds = [(Ground::Transparent, tr("Transparent")), (Ground::Edge, tr("Edge Color")), (Ground::White, tr("White")), (Ground::Black, tr("Black"))];
        div()
            .child(self.file_row(n_("Add Images…"), true, IMAGE_FILTER, t, cx))
            .children(self.order_list(t, cx))
            .child(
                card(None, t)
                    .child(self.choice("orient", tr("Direction"), &[(false, tr("Side by Side")), (true, tr("Stacked"))], &o.stacked, |v, b| v.o.combine.stacked = b, t, cx))
                    .child(self.choice("align", tr("Alignment"), &aligns, &o.align, |v, a| v.o.combine.align = a, t, cx))
                    .child(self.stepper(n_("Spacing (px)"), o.spacing, 0, 500, |v, n| v.o.combine.spacing = n, t, cx))
                    .child(self.stepper(if o.stacked { n_("New Column After (0 = Never)") } else { n_("New Row After (0 = Never)") }, o.wrap, 0, 100, |v, n| v.o.combine.wrap = n, t, cx))
                    .child(self.choice("ground", tr("Background"), &grounds, &o.background, |v, g| v.o.combine.background = g, t, cx)),
            )
    }

    pub(super) fn thumbs_ui(&mut self, t: &Theme, cx: &mut Context<Self>) -> gpui::Div {
        let o = self.o.thumbs.clone();
        div().child(self.file_row(n_("Add Images…"), true, IMAGE_FILTER, t, cx)).child(
            card(None, t)
                .child(self.stepper(n_("Max Width (px)"), o.width, 16, 4096, |v, n| v.o.thumbs.width = n, t, cx))
                .child(self.stepper(n_("Max Height (px, 0 = Any)"), o.height, 0, 4096, |v, n| v.o.thumbs.height = n, t, cx))
                .child(self.choice("thumb-format", tr("Format"), &[(false, "PNG"), (true, "JPEG")], &o.jpeg, |v, b| v.o.thumbs.jpeg = b, t, cx))
                .when(o.jpeg, |d| d.child(self.stepper(n_("JPEG Quality"), o.quality, 1, 100, |v, n| v.o.thumbs.quality = n, t, cx)))
                .child(self.folder_row(&o.folder, |v, f| v.o.thumbs.folder = f, t, cx)),
        )
    }

    pub(super) fn sheet_ui(&mut self, t: &Theme, cx: &mut Context<Self>) -> gpui::Div {
        let o = self.o.sheet.clone();
        div().child(self.file_row(n_("Choose Video…"), false, crate::ui::dialogs::FILM_FILTER, t, cx)).child(
            card(None, t)
                .child(self.stepper(n_("Frames"), o.count, 1, 100, |v, n| v.o.sheet.count = n, t, cx))
                .child(self.stepper(n_("Picture Width (px)"), o.width, 60, 3840, |v, n| v.o.sheet.width = n, t, cx))
                .child(self.toggle("sheet-random", tr("Random Moments"), o.random, |v, b| v.o.sheet.random = b, t, cx))
                .child(self.toggle("sheet-times", tr("Show the Time"), o.times, |v, b| v.o.sheet.times = b, t, cx))
                .child(self.toggle("sheet-separate", tr("Save Each Picture as a File"), o.separate, |v, b| v.o.sheet.separate = b, t, cx))
                .when(!o.separate, |d| {
                    d.child(self.stepper(n_("Columns"), o.columns, 1, 10, |v, n| v.o.sheet.columns = n, t, cx))
                        .child(self.stepper(n_("Padding (px)"), o.padding, 0, 200, |v, n| v.o.sheet.padding = n, t, cx))
                        .child(self.stepper(n_("Spacing (px)"), o.spacing, 0, 200, |v, n| v.o.sheet.spacing = n, t, cx))
                        .child(self.toggle("sheet-info", tr("File Name, Size and Length on Top"), o.info, |v, b| v.o.sheet.info = b, t, cx))
                        .child(self.toggle("sheet-shadow", tr("Shadow"), o.shadow, |v, b| v.o.sheet.shadow = b, t, cx))
                        .child(self.toggle("sheet-border", tr("Border"), o.border, |v, b| v.o.sheet.border = b, t, cx))
                }),
        )
    }

    pub(super) fn index_ui(&mut self, t: &Theme, cx: &mut Context<Self>) -> gpui::Div {
        let o = self.o.index.clone();
        // What is shown was made with the options before.
        macro_rules! set {
            ($field:ident) => {
                |v, now| {
                    v.o.index.$field = now;
                    v.s.input_changed();
                }
            };
        }
        let css = o.css.as_ref().map_or(tr("Captare's own").to_string(), |p| p.display().to_string());
        div().child(self.file_row(n_("Choose Folder…"), false, &[], t, cx)).child(
            card(None, t)
                .child(self.choice("fmt", tr("Format"), &[(0usize, "HTML"), (1, tr("Text")), (2, "JSON"), (3, "XML")], &o.format, set!(format), t, cx))
                .child(self.stepper(n_("Levels Deep (0 = All)"), o.depth, 0, 100, set!(depth), t, cx))
                .child(self.toggle("idx-files", tr("List Files"), o.files, set!(files), t, cx))
                .child(self.toggle("idx-hidden", tr("Hidden Files and Folders"), o.hidden, set!(hidden), t, cx))
                .child(self.toggle("idx-sizes", tr("Sizes"), o.sizes, set!(sizes), t, cx))
                .child(self.toggle("idx-path", tr("Full Path of the Folder"), o.full_path, set!(full_path), t, cx))
                .when(o.format < 2, |d| d.child(self.toggle("idx-footer", tr("Date and Captare's Name at the End"), o.footer, set!(footer), t, cx)))
                .when(o.format == 1, |d| d.child(self.toggle("idx-plain", tr("Spaces Instead of Lines"), o.plain, set!(plain), t, cx)))
                .when(o.format == 2, |d| d.child(self.toggle("idx-compact", tr("Without Line Breaks"), o.compact, set!(compact), t, cx)))
                .when(o.format == 0, |d| {
                    let controls = div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .min_w_0()
                        .child(div().min_w_0().max_w(px(180.0)).truncate().text_sm().text_color(t.text_muted).child(css))
                        .when(o.css.is_some(), |d| {
                            d.child(icon_button("close", tr("Remove"), t).id("css-off").on_click(cx.listener(|v, _, _, cx| {
                                v.o.index.css = None;
                                v.s.input_changed();
                                cx.notify();
                            })))
                        })
                        .child(button("css", tr("Choose…"), ButtonKind::Normal, t).on_click(cx.listener(|v, _, _, cx| v.choose(tr("Choose a Style Sheet"), false, &[("CSS", &["css"])], set!(css), cx))));
                    d.child(row(tr("Style Sheet"), None, controls, t))
                }),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn options_survive_a_round_trip_and_missing_parts() {
        let mut o = Options::default();
        (o.combine.wrap, o.convert.background, o.index.css) = (3, 0x112233, Some("a.css".into()));
        let text = serde_json::to_string(&o).unwrap();
        assert_eq!(serde_json::from_str::<Options>(&text).unwrap(), o);
        assert_eq!(serde_json::from_str::<Options>(r#"{"combine":{"wrap":2},"later":1}"#).unwrap().combine, Combine { wrap: 2, ..Default::default() });
    }

    #[test]
    fn names_are_filled_in() {
        let p = Path::new("/a/shot 1.png");
        assert_eq!(named("$filename", p), "shot 1");
        assert_eq!(named(" small $filename-web ", p), "small shot 1-web");
        assert_eq!(named("", p), "shot 1");
    }
}
