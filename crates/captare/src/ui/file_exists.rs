//! The question about a screenshot whose name is taken in its folder: another name, both
//! with a number, the old one replaced, or not saved.

use std::path::PathBuf;

use futures::channel::oneshot;
use gpui::{App, AsyncApp, Context, FocusHandle, KeyDownEvent, Window, div, prelude::*};

use crate::i18n::tr;
use crate::theme::Theme;
use crate::ui::widgets::*;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Answer {
    /// The new one gets a number.
    KeepBoth,
    /// This name (without the extension) for the new one.
    Name(String),
    Replace,
    /// Don't save it.
    Skip,
}

/// Ask about the new file `path`. Closing the window keeps both: nothing is lost that way.
pub async fn ask(path: PathBuf, cx: &mut AsyncApp) -> Answer {
    let (tx, rx) = oneshot::channel();
    cx.update(|cx| open(path, tx, cx));
    rx.await.unwrap_or(Answer::KeepBoth)
}

struct FileExists {
    path: PathBuf,
    name: String,
    done: Option<oneshot::Sender<Answer>>,
    focus: FocusHandle,
}

fn open(path: PathBuf, tx: oneshot::Sender<Answer>, cx: &mut App) {
    let opts = crate::ui::window::tool_window_options(tr("File Exists"), 520.0, 250.0, (420.0, 230.0), cx);
    let res = crate::ui::window::open(cx, opts, move |window, cx| {
        let view = cx.new(|cx| {
            let name = path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
            FileExists { path, name, done: Some(tx), focus: cx.focus_handle() }
        });
        let fh = view.read(cx).focus.clone();
        fh.focus(window, cx);
        view
    });
    if let Err(e) = res {
        crate::pipeline::error(tr("Cannot open the window"), &e, cx);
    }
}

/// What Save does with `typed` as the name.
fn named(typed: &str, taken: &str) -> Answer {
    let typed = typed.trim();
    if typed.is_empty() || typed == taken { Answer::KeepBoth } else { Answer::Name(typed.to_string()) }
}

impl FileExists {
    fn finish(&mut self, answer: Answer, window: &mut Window) {
        if let Some(tx) = self.done.take() {
            let _ = tx.send(answer);
        }
        window.remove_window();
    }

    fn save(&mut self, window: &mut Window) {
        let taken = self.path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
        self.finish(named(&self.name, &taken), window);
    }

    fn render_root(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement + gpui::Styled + use<> {
        let t = Theme::get(cx).clone();
        let (edited, field) = edited_text_field("exists-name".into(), &self.name, tr("File Name").into(), window, cx);
        if let Some(n) = edited {
            self.name = n;
            notify_after_draw(cx);
        }
        let file = self.path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let folder = self.path.parent().map(|p| p.display().to_string()).unwrap_or_default();
        div()
            .id("file-exists")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|v, ev: &KeyDownEvent, w, _| match ev.keystroke.key.as_str() {
                _ if ev.is_held => {}
                "escape" => v.finish(Answer::KeepBoth, w),
                "enter" => v.save(w),
                _ => {}
            }))
            .size_full()
            .flex()
            .flex_col()
            .gap_3()
            .p_4()
            .bg(t.bg)
            .text_color(t.text)
            .theme_font(&t)
            .child(heading(tr("File Exists"), &t))
            .child(div().text_sm().child(soft_wrap(&trf!("{file} is already in {folder}. With the same name, the new one gets a number and both are kept.", file = file, folder = folder))))
            .child(field)
            .child(div().flex_1())
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(button("exists-skip", tr("Don't Save"), ButtonKind::Normal, &t).on_click(cx.listener(|v, _, w, _| v.finish(Answer::Skip, w))))
                    .child(div().flex_1())
                    .child(button("exists-replace", tr("Replace"), ButtonKind::Danger, &t).tooltip(tooltip_text(if cfg!(windows) { tr("The old file goes to the Recycle Bin") } else { tr("The old file goes to the trash") })).on_click(cx.listener(|v, _, w, _| v.finish(Answer::Replace, w))))
                    .child(button("exists-save", tr("Save"), ButtonKind::Primary, &t).on_click(cx.listener(|v, _, w, _| v.save(w)))),
            )
    }
}

impl Render for FileExists {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let root = self.render_root(window, cx);
        crate::ui::csd::frame(root, window, cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_same_name_keeps_both() {
        assert_eq!(named(" shot ", "shot"), Answer::KeepBoth);
        assert_eq!(named("", "shot"), Answer::KeepBoth);
        assert_eq!(named("other", "shot"), Answer::Name("other".into()));
    }
}
