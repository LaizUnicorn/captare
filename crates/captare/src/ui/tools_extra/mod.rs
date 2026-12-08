//! Additional ShareX tools (resizer, converter, watermark, beautifier, comparer, icon
//! converter, metadata, GIF maker, video trimmer, classic ruler).
//!
//! Behaviour follows ShareX.Tools. All file IO runs on the background executor; inputs
//! come only from file dialogs and outputs never replace an input unless the user picks
//! that path in a save dialog.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::Duration;

use captare_core::config::ImageFormat;
use captare_core::effects::{Anchor, ImageEffect, Rgba as CRgba};
use captare_core::fsutil;
use gpui::AppContext as _;
use gpui::{
    App, Bounds, Context, ElementId, FocusHandle, KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, Pixels, RenderImage, ResizeEdge, Window, WindowBounds, WindowKind,
    WindowOptions, canvas, div, point, prelude::*, px, size,
};
use image::RgbaImage;

use crate::i18n::{n_, tr};
use crate::state::AppState;
use crate::theme::{Theme, with_alpha};
use crate::ui::widgets::*;

mod jobs;
mod ops;
mod panels;
mod ruler;
mod ui;

use ops::*;
use ruler::open_ruler;
use ui::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExtraTool {
    ImageResizer,
    ImageConverter,
    ImageWatermark,
    ImageBeautifier,
    ImageComparer,
    IconConverter,
    ImageMetadata,
    StripMetadata,
    AnimatedGifMaker,
    VideoTrimmer,
    ClassicRuler,
}

impl ExtraTool {
    fn title(self) -> &'static str {
        match self {
            ExtraTool::ImageResizer => tr("Image Resizer"),
            ExtraTool::ImageConverter => tr("Image Converter"),
            ExtraTool::ImageWatermark => tr("Image Watermark"),
            ExtraTool::ImageBeautifier => tr("Image Beautifier"),
            ExtraTool::ImageComparer => tr("Image Comparer"),
            ExtraTool::IconConverter => tr("Icon Converter"),
            ExtraTool::ImageMetadata => tr("Image Metadata"),
            ExtraTool::StripMetadata => tr("Strip Metadata"),
            ExtraTool::AnimatedGifMaker => tr("Animated GIF Maker"),
            ExtraTool::VideoTrimmer => tr("Video Trimmer"),
            ExtraTool::ClassicRuler => tr("Ruler"),
        }
    }

    fn size(self) -> (f32, f32) {
        match self {
            ExtraTool::ImageBeautifier | ExtraTool::ImageComparer | ExtraTool::ImageWatermark => (900.0, 640.0),
            ExtraTool::VideoTrimmer => (760.0, 600.0),
            ExtraTool::ImageMetadata => (680.0, 560.0),
            ExtraTool::AnimatedGifMaker => (640.0, 560.0),
            _ => (600.0, 520.0),
        }
    }
}

use crate::ui::dialogs::{IMAGE_FILTER, VIDEO_FILTER};

pub fn open(tool: ExtraTool, cx: &mut App) {
    open_files(tool, vec![], cx);
}

/// Open `tool` with `files` loaded.
pub fn open_files(tool: ExtraTool, files: Vec<PathBuf>, cx: &mut App) {
    if tool == ExtraTool::ClassicRuler {
        open_ruler(cx);
        return;
    }
    let (w, h) = tool.size();
    let opts = crate::ui::window::tool_window_options(tool.title(), w, h, (480.0, 360.0), cx);
    let res = crate::ui::window::open(cx, opts, move |window, cx| {
        crate::ui::window::trace_first_frame(tool.title(), window);
        cx.new(|cx| {
            let mut v = ExtraView::new(tool);
            // Debug builds only (empty in release): preload files for visual checks
            // without file dialogs.
            let files = if files.is_empty() { crate::debug_hooks::files() } else { files };
            if !files.is_empty() {
                match tool {
                    ExtraTool::ImageComparer => {
                        for (i, f) in files.into_iter().take(2).enumerate() {
                            v.picked(Pick::Compare(i), vec![f], cx);
                        }
                    }
                    ExtraTool::VideoTrimmer => v.picked(Pick::Video, files, cx),
                    ExtraTool::ImageBeautifier | ExtraTool::IconConverter | ExtraTool::ImageMetadata => v.picked(Pick::Single, files, cx),
                    _ => v.picked(Pick::Inputs, files, cx),
                }
                // Batch tools: run once preloaded (the video trimmer runs after probing).
                if crate::debug_hooks::flag(crate::debug_hooks::RUN) && matches!(tool, ExtraTool::ImageResizer | ExtraTool::ImageConverter | ExtraTool::ImageWatermark | ExtraTool::StripMetadata) {
                    v.run_batch(cx);
                }
            }
            v
        })
    });
    if let Err(e) = res {
        log::error!("cannot open {}: {e:#}", tool.title());
    }
}

// ---------------------------------------------------------------------------------------
// State.

#[derive(Clone, Copy, PartialEq, Eq)]
enum ResizeMode {
    Percent,
    Pixels,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CompareMode {
    SideBySide,
    Slider,
    Difference,
}

/// Image converter targets; ICO is written through the icon encoder.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ConvFormat {
    Img(ImageFormat),
    Ico,
}

impl ConvFormat {
    fn ext(self) -> &'static str {
        match self {
            ConvFormat::Img(f) => f.extension(),
            ConvFormat::Ico => "ico",
        }
    }
}

const WM_COLORS: &[(u32, &str)] = &[(0xffffff, n_("White")), (0x000000, n_("Black")), (0xef4444, n_("Red")), (0xfacc15, n_("Yellow")), (0x3b82f6, n_("Blue"))];

/// (name, from, to) gradient presets for the beautifier; `None` = solid.
const BG_PRESETS: &[(&str, u32, u32)] = &[
    (n_("Indigo"), 0x6366f1, 0xec4899),
    (n_("Ocean"), 0x0ea5e9, 0x22d3ee),
    (n_("Sunset"), 0xf97316, 0xdb2777),
    (n_("Forest"), 0x16a34a, 0x84cc16),
    (n_("Night"), 0x0f172a, 0x334155),
    (n_("Paper"), 0xf1f5f9, 0xe2e8f0),
];

fn crgba(v: u32, a: u8) -> CRgba {
    CRgba([(v >> 16) as u8, (v >> 8) as u8, v as u8, a])
}

struct ExtraView {
    tool: ExtraTool,
    files: Vec<PathBuf>,
    out_dir: Option<PathBuf>,
    status: String,
    busy: bool,
    done_count: Arc<AtomicU32>,
    cancel: Arc<AtomicBool>,
    // Resizer
    resize_mode: ResizeMode,
    percent: u32,
    width: u32,
    height: u32,
    keep_aspect: bool,
    only_shrink: bool,
    // Converter / resizer output format
    conv: ConvFormat,
    keep_format: bool,
    quality: u32,
    // Watermark
    wm_text: String,
    wm_size: u32,
    wm_color: usize,
    wm_anchor: Anchor,
    wm_margin: u32,
    wm_opacity: u32,
    wm_use_image: bool,
    wm_image: Option<PathBuf>,
    // Beautifier
    bt_preset: usize,
    bt_padding: u32,
    bt_radius: u32,
    bt_shadow: bool,
    // Shared preview
    source: Option<Arc<RgbaImage>>,
    result: Option<Arc<RgbaImage>>,
    preview: Option<Arc<RenderImage>>,
    stale: crate::ui::tools_more::Stale,
    preview_gen: u64,
    /// Counts the files loaded, to tell a late one from the current one.
    load_gen: u64,
    /// The file `source` was (or is being) loaded from.
    source_path: Option<PathBuf>,
    // Comparer
    cmp_gen: [u64; 2],
    cmp: [Option<Arc<RgbaImage>>; 2],
    cmp_render: [Option<Arc<RenderImage>>; 2],
    cmp_paths: [Option<PathBuf>; 2],
    diff: Option<Arc<RenderImage>>,
    diff_pct: Option<f64>,
    cmp_mode: CompareMode,
    split: f32,
    cmp_bounds: Bounds<Pixels>,
    // Icon
    ico_sizes: Vec<u32>,
    // Metadata
    meta: Vec<(String, String)>,
    // GIF
    gif_delay: u32,
    gif_scale: u32,
    gif_loop: bool,
    // Video
    video: Option<captare_tools::video::ProbeInfo>,
    t_start: f64,
    t_end: f64,
    copy_streams: bool,
    frames: [Option<Arc<RenderImage>>; 2],
    frame_gen: u64,
}

impl ExtraView {
    fn new(tool: ExtraTool) -> Self {
        ExtraView {
            tool,
            files: Vec::new(),
            out_dir: None,
            status: String::new(),
            busy: false,
            done_count: Arc::new(AtomicU32::new(0)),
            cancel: Arc::new(AtomicBool::new(false)),
            resize_mode: ResizeMode::Percent,
            percent: 50,
            width: 1280,
            height: 720,
            keep_aspect: true,
            only_shrink: true,
            conv: if tool == ExtraTool::ImageConverter { ConvFormat::Img(ImageFormat::Webp) } else { ConvFormat::Img(ImageFormat::Png) },
            keep_format: tool != ExtraTool::ImageConverter,
            quality: 90,
            wm_text: "© Captare".into(),
            wm_size: 24,
            wm_color: 0,
            wm_anchor: Anchor::BottomRight,
            wm_margin: 16,
            wm_opacity: 80,
            wm_use_image: false,
            wm_image: None,
            bt_preset: 0,
            bt_padding: 64,
            bt_radius: 12,
            bt_shadow: true,
            source: None,
            result: None,
            preview: None,
            stale: Default::default(),
            preview_gen: 0,
            load_gen: 0,
            source_path: None,
            cmp_gen: [0; 2],
            cmp: [None, None],
            cmp_render: [None, None],
            cmp_paths: [None, None],
            diff: None,
            diff_pct: None,
            cmp_mode: CompareMode::Slider,
            split: 0.5,
            cmp_bounds: Bounds::default(),
            ico_sizes: vec![16, 32, 48, 256],
            meta: Vec::new(),
            gif_delay: 500,
            gif_scale: 100,
            gif_loop: true,
            video: None,
            t_start: 0.0,
            t_end: 0.0,
            copy_streams: true,
            frames: [None, None],
            frame_gen: 0,
        }
    }
}

impl Drop for ExtraView {
    fn drop(&mut self) {
        // Nothing is left to show the job's result or to cancel it.
        self.cancel.store(true, Ordering::Relaxed);
    }
}

#[derive(Clone, Copy)]
enum Pick {
    Inputs,
    Single,
    Video,
    OutDir,
    WatermarkImage,
    Compare(usize),
}

impl Render for ExtraView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let root = self.render_root(window, cx);
        crate::ui::csd::frame(root, window, cx)
    }
}

impl ExtraView {
    fn render_root(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement + gpui::Styled + use<> {
        self.stale.drain(window);
        let t = Theme::get(cx).clone();
        let body = self.body(window, cx);
        let progress = if self.busy {
            let n = self.done_count.load(Ordering::Relaxed);
            if n > 0 { trf!("{status} · {n} done", status = self.status, n) } else { self.status.clone() }
        } else {
            self.status.clone()
        };
        let wide = matches!(self.tool, ExtraTool::ImageBeautifier | ExtraTool::ImageWatermark);
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(t.bg)
            .text_color(t.text)
            .theme_font(&t)
            .text_size(px(t.font_size))
            .child({
                let area = div().id("extra-body").flex_1().min_h_0();
                if wide { area.child(body).into_any_element() } else { crate::ui::scroll::scrolls("extra-bar", area.p_4().child(body)).into_any_element() }
            })
            .when(!progress.is_empty(), |d| {
                d.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .px_4()
                        .py_2()
                        .border_t_1()
                        .border_color(t.border)
                        .text_xs()
                        .text_color(t.text_muted)
                        .when(self.busy, |d| d.child(div().flex_none().size(px(8.0)).rounded_full().bg(t.accent)))
                        .child(div().flex_1().min_w_0().line_clamp(3).child(crate::ui::tools::breakable(&progress))),
                )
            })
    }
}

#[cfg(test)]
mod view_tests {
    use super::*;

    fn picture(w: u32, h: u32) -> Option<Arc<RgbaImage>> {
        Some(Arc::new(RgbaImage::from_pixel(w, h, image::Rgba([9, 9, 9, 255]))))
    }

    #[test]
    fn a_new_file_drops_what_the_one_before_gave() {
        let mut v = ExtraView::new(ExtraTool::ImageBeautifier);
        (v.source, v.result) = (picture(8, 8), picture(9, 9));
        v.meta.push(("a".into(), "b".into()));
        let (load, preview) = (v.load_gen, v.preview_gen);
        assert_ne!(v.clear_loaded(), load, "a late load is told apart");
        assert_ne!(v.preview_gen, preview, "and a late preview");
        assert!(v.source.is_none() && v.result.is_none() && v.meta.is_empty());
        assert!(v.finished().is_none(), "nothing to save");

        let mut v = ExtraView::new(ExtraTool::ImageComparer);
        (v.cmp, v.diff_pct) = ([picture(8, 8), picture(9, 9)], Some(1.0));
        v.clear_compared(1, "b.png".into());
        assert!(v.cmp[0].is_some() && v.cmp[1].is_none() && v.diff_pct.is_none());
    }

    #[test]
    fn the_output_has_the_settings_of_now() {
        let mut v = ExtraView::new(ExtraTool::ImageBeautifier);
        v.source = picture(20, 10);
        (v.bt_radius, v.bt_shadow) = (0, false);
        for padding in [8, 24] {
            v.bt_padding = padding;
            assert_eq!(v.finished().unwrap()().dimensions(), (20 + 2 * padding, 10 + 2 * padding));
        }
        v.result = picture(3, 3);
        assert_eq!(v.finished().unwrap()().dimensions(), (3, 3), "a ready preview is used");
    }

    #[test]
    fn closing_stops_the_job() {
        let v = ExtraView::new(ExtraTool::ImageResizer);
        let cancel = v.cancel.clone();
        drop(v);
        assert!(cancel.load(Ordering::Relaxed));
    }
}
