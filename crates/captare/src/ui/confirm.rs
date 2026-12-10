//! Small confirmation dialog: a heading, a message, an optional "don't ask again"
//! checkbox and two buttons. Closing the window counts as "cancel".

use futures::channel::oneshot;
use gpui::{App, Context, FocusHandle, KeyDownEvent, SharedString, Window, div, prelude::*, px};

use crate::i18n::tr;
use crate::theme::Theme;
use crate::ui::changelog::changelog_link;
use crate::ui::scroll::scrolls;
use crate::ui::widgets::*;

pub struct Confirm {
    /// Window title (" - Captare" is appended).
    pub title: String,
    pub heading: String,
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
}

impl ConfirmView {
    fn finish(&mut self, confirmed: bool, dismissed: bool, window: &mut Window) {
        if let Some(tx) = self.done.take() {
            log::debug!("\"{}\": {}{}", self.spec.heading, if dismissed { "closed" } else if confirmed { &self.spec.confirm } else { &self.spec.cancel }, if self.checked && !dismissed { ", with the switch on" } else { "" });
            let _ = tx.send(Answer { confirmed, dismissed, checked: self.checked && !dismissed });
        }
        window.remove_window();
    }
}

impl Render for ConfirmView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let root = self.render_root(window, cx);
        crate::ui::csd::frame(root, window, cx)
    }
}

impl ConfirmView {
    fn render_root(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement + gpui::Styled + use<> {
        let t = Theme::get(cx).clone();
        let s = &self.spec;
        let mut body = div()
            .id("confirm-body")
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .gap_2()
            .p_5()
            .child(div().flex_none().text_lg().font_weight(gpui::FontWeight::SEMIBOLD).child(soft_wrap(&s.heading)))
            .child(div().flex_none().text_color(t.text_muted).child(soft_wrap(&s.message)));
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
        let kind = if s.danger { ButtonKind::Danger } else { ButtonKind::Primary };
        window_root(&t)
            .track_focus(&self.focus)
            // A key still held from before the question (the Enter or Delete that led to it)
            // repeats into it: only a fresh press answers.
            .on_key_down(cx.listener(|v, ev: &KeyDownEvent, w, _| match ev.keystroke.key.as_str() {
                _ if ev.is_held => {}
                "escape" => v.finish(false, true, w),
                "enter" => v.finish(true, false, w),
                _ => {}
            }))
            // Long texts (other languages) scroll; the buttons stay.
            // With a changelog only that scrolls (the wheel would move both at once).
            .child(if s.changes.is_empty() { scrolls("confirm-body", body).into_any_element() } else { body.overflow_hidden().into_any_element() })
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap_2()
                    .p_3()
                    .border_t_1()
                    .border_color(t.border)
                    .child(button("confirm-cancel", SharedString::from(s.cancel.clone()), ButtonKind::Normal, &t).on_click(cx.listener(|v, _, w, _| v.finish(false, false, w))))
                    .child(button("confirm-ok", SharedString::from(s.confirm.clone()), kind, &t).on_click(cx.listener(|v, _, w, _| v.finish(true, false, w)))),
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

/// Open the dialog. Resolves once the user answers or closes the window.
pub fn open(spec: Confirm, cx: &mut App) -> oneshot::Receiver<Answer> {
    let (tx, rx) = oneshot::channel();
    let h = 190.0 + if spec.details.is_empty() { 0.0 } else { 90.0 } + if spec.checkbox.is_some() { 34.0 } else { 0.0 };
    let (w, h, min) = if spec.changes.is_empty() { (460.0, h, (360.0, 180.0)) } else { (560.0, h + 330.0, (420.0, 400.0)) };
    let opts = crate::ui::window::tool_window_options(&spec.title, w, h, min, cx);
    log::debug!("{}asking: {}", crate::trail::current(), spec.heading);
    let res = crate::ui::window::open_dialog(cx, opts, move |window, cx| {
        let view = cx.new(|cx| ConfirmView { spec, checked: false, done: Some(tx), focus: cx.focus_handle() });
        let fh = view.read(cx).focus.clone();
        fh.focus(window, cx);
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
