//! Dragging files out of a window into another program (Explorer, a browser, a mail). They
//! are only offered as copies.

use std::path::PathBuf;

use gpui::{App, Context, Div, ExternalDragPayload, FileDragPaths, Stateful, Window, div, prelude::*, px};

use crate::i18n::tr;
use crate::theme::Theme;

/// Finds the files once the drag leaves the window.
type Files = dyn Fn(&mut App) -> Vec<PathBuf>;

/// Files being dragged, still inside the window.
pub struct Dragged(Box<Files>);

impl Dragged {
    pub fn files(&self, cx: &mut App) -> Vec<PathBuf> {
        (self.0)(cx)
    }
}

/// What the pointer carries inside the window.
struct Chip(String);

impl Render for Chip {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = Theme::get(cx).clone();
        div().max_w(px(260.0)).px_3().py_1().rounded(px(t.radius)).border_1().border_color(t.accent).bg(t.surface).text_color(t.text).text_sm().map(|d| crate::ui::widgets::ThemeFont::theme_font(d, &t)).truncate().child(self.0.clone())
    }
}

fn label(files: &[PathBuf]) -> String {
    match files {
        [] => tr("The file is missing").to_string(),
        [f] => f.file_name().unwrap_or_default().to_string_lossy().into_owned(),
        _ => trn!("{n} file", "{n} files", files.len()),
    }
}

/// Let `el` be dragged out of the window as `files`, looked up when a drag begins.
pub fn drag_out(el: Stateful<Div>, files: impl Fn(&mut App) -> Vec<PathBuf> + 'static) -> Stateful<Div> {
    el.on_drag(Dragged(Box::new(files)), |d: &Dragged, _, _, cx| {
        let text = label(&(d.0)(cx));
        cx.new(|_| Chip(text))
    })
    .external_drag_payload(|d: &Dragged, _, cx| {
        let files = (d.0)(cx);
        log::debug!("{} file(s) dragged out of the window", files.len());
        (!files.is_empty()).then(|| ExternalDragPayload::Files(FileDragPaths::new(files.into_iter().map(|f| (f, false)))))
    })
}
