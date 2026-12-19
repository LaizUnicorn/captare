//! Small confirmation dialog: a heading, a warning in red, a message, an optional "don't
//! ask again" checkbox, an optional word to type and two buttons. Closing the window
//! counts as "cancel". It opens where the last one with its title was left, at the size it
//! was left; the first time it takes the height its text needs, and it never opens with
//! something out of sight.

use futures::channel::oneshot;
use gpui::{App, Context, FocusHandle, Focusable as _, HighlightStyle, KeyDownEvent, Pixels, ScrollHandle, SharedString, StyledText, Window, div, prelude::*, px};

use crate::i18n::tr;
use crate::theme::{Theme, with_alpha};
use crate::ui::changelog::changelog_link;
use crate::ui::scroll::{bar, scrolls};
use crate::ui::widgets::*;

pub struct Confirm {
    /// Window title (" - Captare" is appended).
    pub title: String,
    pub heading: String,
    /// What can't be taken back, each line a sentence: shown first, in red, so it is seen
    /// at once.
    pub warning: Vec<String>,
    pub message: String,
    /// Extra lines shown in a muted box under the message (e.g. file names).
    pub details: Vec<String>,
    /// What an update changes, in a scrolling box that takes the window's spare height.
    pub changes: Vec<crate::changelog::Version>,
    pub confirm: String,
    pub cancel: String,
    /// The confirm button is red (destructive actions).
    pub danger: bool,
    /// Label of an optional checkbox, e.g. "Always do this".
    pub checkbox: Option<String>,
    /// A word that must be typed before the confirm button works (e.g. "delete").
    pub type_to_confirm: Option<String>,
}

/// `typed` is the word to type: spaces around it and capitals don't matter, in any script
/// (Unicode lowercasing; Turkish İ counts as i).
pub fn typed_matches(typed: &str, word: &str) -> bool {
    let fold = |s: &str| s.trim().replace('İ', "i").to_lowercase();
    let (typed, word) = (fold(typed), fold(word));
    !word.is_empty() && typed == word
}

/// `template` (translated, with a `{word}` placeholder) with the word put in, quoted, and
/// where the quoted word is in it.
fn with_quoted_word(template: &str, word: &str) -> (String, std::ops::Range<usize>) {
    // TRANSLATORS: the word to type to confirm, in your language's quotation marks.
    let quoted = trf!("“{word}”", word = word);
    let (before, after) = template.split_once("{word}").unwrap_or((template, ""));
    (format!("{before}{quoted}{after}"), before.len()..before.len() + quoted.len())
}

/// `template` with `word` quoted, red and semibold: the plain text (for search and logs)
/// and the label to show. The dialog and the Settings row both name the word this way.
pub fn word_label(template: &str, word: &str, t: &Theme) -> (String, StyledText) {
    let (text, at) = with_quoted_word(template, word);
    let style = HighlightStyle { color: Some(hsla(t.danger_text())), font_weight: Some(gpui::FontWeight::SEMIBOLD), ..Default::default() };
    (text.clone(), StyledText::new(text).with_highlights([(at, style)]))
}

/// The user's answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Answer {
    pub confirmed: bool,
    /// Closed with the window's close button or Escape instead of a button.
    pub dismissed: bool,
    /// State of the checkbox (false when there is none).
    pub checked: bool,
}

impl Answer {
    const DISMISSED: Answer = Answer { confirmed: false, dismissed: true, checked: false };
}

struct ConfirmView {
    spec: Confirm,
    checked: bool,
    done: Option<oneshot::Sender<Answer>>,
    focus: FocusHandle,
    /// The field the word is typed into was focused (once, when the dialog opened), and
    /// its changes redraw the dialog.
    typing: Option<gpui::Subscription>,
    /// What is typed matches the word (always true without one).
    unlocked: bool,
    /// The scrolling body: its one child is everything above the buttons.
    body: ScrollHandle,
}

impl ConfirmView {
    fn finish(&mut self, confirmed: bool, dismissed: bool, window: &mut Window) {
        if let Some(tx) = self.done.take() {
            log::debug!("\"{}\": {}{}", self.spec.heading, if dismissed { "closed" } else if confirmed { &self.spec.confirm } else { &self.spec.cancel }, if self.checked && !dismissed { ", with the switch on" } else { "" });
            let _ = tx.send(Answer { confirmed, dismissed, checked: self.checked && !dismissed });
        }
        window.remove_window();
    }

    /// [`Self::fit`] after each of the next `frames` frames: the text isn't measured before it
    /// is drawn, the field to type in comes with the first drawing, and an early resize can be
    /// overridden by the size the desktop opens the window with.
    fn fit_soon(view: gpui::WeakEntity<Self>, grow_only: bool, frames: u8, window: &mut Window) {
        window.on_next_frame(move |window, cx| {
            if view.update(cx, |v, cx| v.fit(grow_only, window, cx)).is_ok() && frames > 1 {
                Self::fit_soon(view, grow_only, frames - 1, window);
            }
        });
    }

    /// Make the window as tall as its text. `grow_only`: it was left at this size, so it only
    /// changes if something would be out of sight (a size left with a shorter text). Never
    /// past the screen's bottom or behind the taskbar.
    fn fit(&self, grow_only: bool, window: &mut Window, cx: &App) {
        let Some(content) = self.body.bounds_for_item(0) else { return };
        let extra = content.size.height - self.body.bounds().size.height;
        if extra.abs() < px(1.0) || (grow_only && extra < px(0.0)) || window.is_maximized() || window.is_fullscreen() {
            return;
        }
        let now = window.viewport_size();
        let room = crate::ui::window::room_below(window, cx);
        let want = fitted_height(now.height, extra, MIN.1, room);
        if want != now.height {
            log::debug!("\"{}\" fits its text: {} px tall", self.spec.heading, f32::from(want));
            window.resize(gpui::size(now.width, want));
        }
    }
}

/// The smallest the dialog gets (without a changelog).
const MIN: (f32, f32) = (360.0, 180.0);

/// `now` grown (or shrunk) by `extra`, but no shorter than `min` and, when the screen's
/// room below the window's top is known, no taller than that.
fn fitted_height(now: Pixels, extra: Pixels, min: f32, room: Option<Pixels>) -> Pixels {
    let want = (now + extra).ceil().max(px(min));
    match room {
        Some(r) if r > px(min) => want.min(r),
        _ => want,
    }
}

impl Render for ConfirmView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let root = self.render_root(window, cx);
        crate::ui::csd::frame(root, window, cx)
    }
}

impl ConfirmView {
    fn render_root(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement + gpui::Styled + use<> {
        let t = Theme::get(cx).clone();
        let red = t.danger_text();
        // The word to type: a field, and the confirm button only works once it matches.
        let typed_field = self.spec.type_to_confirm.clone().map(|word| {
            let (state, field) = text_field(gpui::ElementId::Name("confirm-typed".into()), String::new(), "", window, cx);
            if self.typing.is_none() {
                self.typing = Some(cx.observe(&state, |_, _, cx| cx.notify()));
                state.read(cx).focus_handle(cx).focus(window, cx);
            }
            self.unlocked = typed_matches(state.read(cx).as_str(), &word);
            let (_, prompt) = word_label(tr("Type {word} to confirm"), &word, &t);
            div()
                .flex()
                .flex_none()
                .flex_col()
                .gap_1p5()
                .pt_2()
                .child(div().text_sm().child(prompt))
                .child(div().w(px(260.0)).max_w_full().child(field))
        });
        let unlocked = self.unlocked;
        let s = &self.spec;
        let mut body = div()
            .flex()
            .flex_col()
            .gap_3()
            .p_5()
            .child(div().flex_none().text_lg().font_weight(gpui::FontWeight::SEMIBOLD).child(soft_wrap(&s.heading)));
        if !s.warning.is_empty() {
            // The look of the app's error notices, with the text itself in red.
            let mut box_ = div()
                .flex()
                .flex_none()
                .flex_col()
                .gap_1()
                .px_3()
                .py_2()
                .rounded(px(t.radius))
                .border_1()
                .border_color(with_alpha(t.danger, 0.5))
                .bg(with_alpha(t.danger, 0.1))
                .text_color(red)
                .font_weight(gpui::FontWeight::MEDIUM);
            for line in &s.warning {
                box_ = box_.child(div().child(soft_wrap(line)));
            }
            body = body.child(box_);
        }
        if !s.message.is_empty() {
            body = body.child(div().flex_none().text_color(t.text_muted).child(soft_wrap(&s.message)));
        }
        if !s.details.is_empty() {
            let mut list = div().id("confirm-details").flex().flex_col().gap_0p5().p_2().rounded_md().bg(t.bg_alt).text_sm().flex_none().max_h(px(110.0));
            for d in &s.details {
                // Never squeezed by the height limit: the list scrolls instead.
                list = list.child(div().flex_none().truncate().child(SharedString::from(d.clone())));
            }
            body = body.child(scrolls("confirm-details", list));
        }
        if !s.changes.is_empty() {
            let list = div()
                .id("confirm-changes")
                .flex_1()
                .min_h_0()
                .p_4()
                .rounded(px(t.radius + 4.0))
                .bg(t.surface)
                .border_1()
                .border_color(crate::theme::with_alpha(t.border, 0.6))
                .child(crate::ui::changelog::versions(&s.changes, None, &t));
            body = body
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .pt_2()
                        .child(div().text_sm().font_weight(gpui::FontWeight::SEMIBOLD).child(tr("What's New")))
                        .child(changelog_link("confirm-changelog", &t)),
                )
                .child(scrolls("confirm-changes", list));
        }
        if let Some(label) = &s.checkbox {
            let on = self.checked;
            body = body.child(
                div()
                    .id("confirm-check")
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap_2()
                    .pt_1()
                    .cursor_pointer()
                    .child(switch("confirm-switch", on, &t))
                    .child(SharedString::from(label.clone()))
                    .on_click(cx.listener(|v, _, _, cx| {
                        v.checked = !v.checked;
                        cx.notify();
                    })),
            );
        }
        body = body.children(typed_field);
        let kind = if s.danger { ButtonKind::Danger } else { ButtonKind::Primary };
        // Long texts (other languages, a small window) scroll; the buttons stay. With a
        // changelog only that scrolls (the wheel would move both at once).
        let body = if s.changes.is_empty() {
            div().id("confirm-body").flex_1().min_h_0().flex().flex_col().overflow_y_scroll().track_scroll(&self.body).child(body.flex_none()).child(bar("confirm-body", &self.body)).into_any_element()
        } else {
            body.flex_1().min_h_0().overflow_hidden().into_any_element()
        };
        window_root(&t)
            .track_focus(&self.focus)
            // A key still held from before the question (the Enter or Delete that led to it)
            // repeats into it: only a fresh press answers.
            .on_key_down(cx.listener(|v, ev: &KeyDownEvent, w, _| match ev.keystroke.key.as_str() {
                _ if ev.is_held => {}
                "escape" => v.finish(false, true, w),
                // Not before the word is typed.
                "enter" if v.unlocked => v.finish(true, false, w),
                _ => {}
            }))
            .child(body)
            .child(
                div()
                    .flex()
                    .flex_none()
                    .justify_end()
                    .gap_2()
                    .p_3()
                    .border_t_1()
                    .border_color(t.border)
                    .child(button("confirm-cancel", SharedString::from(s.cancel.clone()), ButtonKind::Normal, &t).on_click(cx.listener(|v, _, w, _| v.finish(false, false, w))))
                    .child(
                        button("confirm-ok", SharedString::from(s.confirm.clone()), kind, &t)
                            .when(!unlocked, |b| b.opacity(0.5).cursor_default())
                            .on_click(cx.listener(|v, _, w, _| {
                                if v.unlocked {
                                    v.finish(true, false, w);
                                }
                            })),
                    ),
            )
    }
}

/// Open the dialog and wait for the answer (dismissed if the window can't open).
pub async fn ask(spec: Confirm, cx: &mut gpui::AsyncApp) -> Answer {
    let rx = cx.update(|cx| open(spec, cx));
    rx.await.unwrap_or(Answer::DISMISSED)
}

/// Bring the open dialog with this heading to the front; `false` when there is none.
pub fn raise(heading: &str, cx: &mut App) -> bool {
    cx.windows().into_iter().filter_map(|w| w.downcast::<ConfirmView>()).any(|w| {
        w.update(cx, |v, window, _| {
            let found = v.spec.heading == heading;
            if found {
                crate::ui::window::raise(window);
            }
            found
        })
        .unwrap_or(false)
    })
}

/// A first guess at the height the dialog's text needs at `width`, so the window opens
/// close to it; [`ConfirmView::fit`] then measures the real text.
fn estimated_height(spec: &Confirm, width: f32) -> f32 {
    // Average glyph widths of the UI font at 14 px (text_sm: 12 px) and line heights.
    let lines = |text: &str, glyph: f32| -> f32 {
        let per_line = ((width - 40.0) / glyph).max(10.0);
        text.lines().map(|l| (l.chars().count() as f32 / per_line).ceil().max(1.0)).sum()
    };
    let mut h = 20.0 + 28.0 + 20.0; // padding, heading, padding
    if !spec.warning.is_empty() {
        h += 12.0 + 18.0 + spec.warning.iter().map(|w| lines(w, 7.4) * 21.0).sum::<f32>() + 4.0 * (spec.warning.len() - 1) as f32;
    }
    if !spec.message.is_empty() {
        h += 12.0 + lines(&spec.message, 7.0) * 21.0;
    }
    if !spec.details.is_empty() {
        h += 12.0 + (16.0 + 18.0 * spec.details.len() as f32).min(110.0);
    }
    if spec.checkbox.is_some() {
        h += 12.0 + 24.0;
    }
    if spec.type_to_confirm.is_some() {
        h += 12.0 + 8.0 + 18.0 + 6.0 + 32.0;
    }
    h + 57.0 // the buttons' bar
}

/// Open the dialog. Resolves once the user answers or closes the window.
pub fn open(spec: Confirm, cx: &mut App) -> oneshot::Receiver<Answer> {
    let (tx, rx) = oneshot::channel();
    let (w, h, min) = if spec.changes.is_empty() { (460.0, estimated_height(&spec, 460.0), MIN) } else { (560.0, estimated_height(&spec, 560.0) + 330.0, (420.0, 400.0)) };
    let opts = crate::ui::window::tool_window_options(&spec.title, w, h, min, cx);
    log::debug!("{}asking: {}", crate::trail::current(), spec.heading);
    let res = crate::ui::window::open_remembered_dialog(cx, opts, move |window, cx, restored| {
        let unlocked = spec.type_to_confirm.is_none();
        let fits = spec.changes.is_empty();
        let view = cx.new(|cx| ConfirmView { spec, checked: false, done: Some(tx), focus: cx.focus_handle(), typing: None, unlocked, body: ScrollHandle::new() });
        let fh = view.read(cx).focus.clone();
        fh.focus(window, cx);
        if fits {
            ConfirmView::fit_soon(view.downgrade(), restored, 3, window);
        }
        let v2 = view.clone();
        crate::ui::csd::on_close(window, cx, move |_, cx| {
            v2.update(cx, |v, _| {
                if let Some(tx) = v.done.take() {
                    let _ = tx.send(Answer::DISMISSED);
                }
            });
            true
        });
        view
    });
    if let Err(e) = res {
        log::error!("cannot open confirmation window: {e:#}");
    }
    rx
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_typed_word_ignores_spaces_and_capitals() {
        assert!(typed_matches("delete", "delete"));
        assert!(typed_matches("  DeLeTe \t", "delete"));
        assert!(!typed_matches("delet", "delete"));
        assert!(!typed_matches("delete it", "delete"));
        assert!(!typed_matches("", "delete"));
        // An empty word never unlocks anything by accident.
        assert!(!typed_matches("", " "));
        assert!(typed_matches("LÖSCHEN", "löschen"));
        // Other scripts and letters with marks: the shown word, in any capitals.
        assert!(typed_matches("УДАЛИТЬ", "удалить"));
        assert!(typed_matches("Видалити", "видалити"));
        assert!(typed_matches("USUŃ", "usuń"));
        assert!(!typed_matches("usun", "usuń"));
        assert!(typed_matches("SİL", "sil"));
        assert!(typed_matches("削除", "削除"));
        // Only the word shown counts, not the English one.
        assert!(!typed_matches("delete", "löschen"));
    }

    #[test]
    fn the_word_to_type_is_quoted() {
        let (prompt, at) = with_quoted_word("Type {word} to confirm", "delete");
        assert_eq!(prompt, "Type “delete” to confirm");
        assert_eq!(&prompt[at], "“delete”");
        // The word may come first or last in other languages.
        let (prompt, at) = with_quoted_word("{word} eingeben", "löschen");
        assert_eq!(&prompt[at], "“löschen”");
        let (prompt, at) = with_quoted_word("Onaylamak için {word}", "sil");
        assert_eq!(&prompt[at], "“sil”");
    }

    #[test]
    fn the_dialog_grows_to_its_text_but_stays_on_the_screen() {
        // Too short by 64 px: grown; with room for only 300 px: 300.
        assert_eq!(fitted_height(px(250.0), px(63.4), MIN.1, Some(px(900.0))), px(314.0));
        assert_eq!(fitted_height(px(250.0), px(63.4), MIN.1, Some(px(300.0))), px(300.0));
        // Taller than it needs: shrunk, never below the minimum.
        assert_eq!(fitted_height(px(400.0), px(-100.0), MIN.1, None), px(300.0));
        assert_eq!(fitted_height(px(250.0), px(-200.0), MIN.1, None), px(MIN.1));
        // A screen with less room than the minimum doesn't make it smaller than that.
        assert_eq!(fitted_height(px(250.0), px(40.0), MIN.1, Some(px(100.0))), px(290.0));
    }
}
