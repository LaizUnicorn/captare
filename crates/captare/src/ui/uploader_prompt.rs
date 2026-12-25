//! Dialogs for the interactive custom uploader functions, as in ShareX:
//! `{inputbox:title|default}` (alias `{prompt}`) asks for text, `{select:a|b|…}` lets the
//! user pick a value, `{outputbox:title|text}` shows text. The upload runs on a
//! background thread; [`Interactor`] forwards its questions to these windows on the UI
//! thread and blocks until they are answered.

use captare_upload::syntax::Interaction;
use futures::StreamExt;
use futures::channel::{mpsc, oneshot};
use gpui::{App, AsyncApp, Context, ElementId, Entity, FocusHandle, KeyDownEvent, SharedString, Window, div, prelude::*};
use gpui_ce_elements::editable_text::EditableTextState;

use crate::i18n::tr;
use crate::theme::Theme;
use crate::ui::widgets::*;

type Request = (Interaction, oneshot::Sender<Option<String>>);

/// Handle given to an upload: [`ask`](Interactor::ask) blocks the calling (background)
/// thread until the user answers. Dropping it ends the UI-side listener.
#[derive(Clone)]
pub struct Interactor {
    tx: mpsc::UnboundedSender<Request>,
}

impl Interactor {
    /// Start listening for questions on the UI thread.
    pub fn new(cx: &mut AsyncApp) -> Interactor {
        let (tx, mut rx) = mpsc::unbounded::<Request>();
        cx.spawn(async move |cx| {
            while let Some((req, reply)) = rx.next().await {
                let rx = cx.update(|cx| open(req, cx));
                let _ = reply.send(rx.await.ok().flatten());
            }
        })
        .detach();
        Interactor { tx }
    }

    /// Show `req` and wait for the answer (`None`: cancelled or closed).
    pub fn ask(&self, req: Interaction) -> Option<String> {
        let (tx, rx) = oneshot::channel();
        let t = crate::trail::current();
        let what = match &req {
            Interaction::Input { .. } => "a text".to_string(),
            Interaction::Select { choices } => format!("one of {} values", choices.len()),
            Interaction::Output { .. } => "nothing, it shows a text".to_string(),
        };
        log::info!("{t}the custom uploader asks for {what}");
        self.tx.unbounded_send((req, tx)).ok()?;
        let answer = futures::executor::block_on(rx).ok().flatten();
        log::info!("{t}the custom uploader's window was {}", if answer.is_some() { "answered" } else { "closed without an answer" });
        answer
    }
}

struct PromptView {
    req: Interaction,
    field: Option<Entity<EditableTextState>>,
    done: Option<oneshot::Sender<Option<String>>>,
    focus: FocusHandle,
}

impl PromptView {
    fn finish(&mut self, answer: Option<String>, window: &mut Window) {
        if let Some(tx) = self.done.take() {
            let _ = tx.send(answer);
        }
        window.remove_window();
    }

    fn ok(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let answer = match &self.req {
            Interaction::Input { .. } => self.field.as_ref().map(|f| f.read(cx).as_str().to_string()),
            Interaction::Select { .. } => return,
            Interaction::Output { .. } => None,
        };
        self.finish(answer, window);
    }
}

impl Render for PromptView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let root = self.render_root(window, cx);
        crate::ui::csd::frame(root, window, cx)
    }
}

impl PromptView {
    fn render_root(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement + gpui::Styled + use<> {
        let t = Theme::get(cx).clone();
        let mut body = div().flex_1().min_h_0().min_w_0().flex().flex_col().gap_2().p_5();
        let mut buttons = div().flex().justify_end().gap_2().p_3().border_t_1().border_color(t.border);
        match self.req.clone() {
            Interaction::Input { title, default } => {
                let (state, el) = text_field(ElementId::Name("up-input".into()), default, "", window, cx);
                if self.field.is_none() {
                    // Focus the field once, so typing replaces nothing but starts right away.
                    let fh = gpui::Focusable::focus_handle(state.read(cx), cx);
                    fh.focus(window, cx);
                }
                self.field = Some(state);
                body = body
                    .child(div().text_lg().font_weight(gpui::FontWeight::SEMIBOLD).min_w_0().child(SharedString::from(title)))
                    .child(div().text_sm().text_color(t.text_muted).child(tr("The custom uploader asks for a value.")))
                    .child(el);
                buttons = buttons
                    .child(button("up-cancel", tr("Cancel"), ButtonKind::Normal, &t).on_click(cx.listener(|v, _, w, _| v.finish(None, w))))
                    .child(button("up-ok", tr("OK"), ButtonKind::Primary, &t).on_click(cx.listener(|v, _, w, cx| v.ok(w, cx))));
            }
            Interaction::Select { choices } => {
                let mut list = div().id("up-choices").flex().flex_col().gap_1().min_h_0();
                for (i, c) in choices.into_iter().enumerate() {
                    let value = c.clone();
                    list = list.child(
                        button(ElementId::Name(format!("up-choice-{i}").into()), "", ButtonKind::Normal, &t)
                            .w_full()
                            .child(div().min_w_0().truncate().child(SharedString::from(c)))
                            .on_click(cx.listener(move |v, _, w, _| v.finish(Some(value.clone()), w))),
                    );
                }
                body = body
                    .child(div().text_lg().font_weight(gpui::FontWeight::SEMIBOLD).child(tr("Choose a Value")))
                    .child(div().text_sm().text_color(t.text_muted).child(tr("The custom uploader asks you to pick one of these values.")))
                    .child(crate::ui::scroll::scrolls("up-choices-bar", list));
                buttons = buttons.child(button("up-cancel", tr("Cancel"), ButtonKind::Normal, &t).on_click(cx.listener(|v, _, w, _| v.finish(None, w))));
            }
            Interaction::Output { title, text } => {
                body = body.child(div().text_lg().font_weight(gpui::FontWeight::SEMIBOLD).min_w_0().child(SharedString::from(title))).child(
                    crate::ui::scroll::scrolls("up-output-bar", div()
                        .id("up-output")
                        .flex_1()
                        .min_h_0()
                        .min_w_0()
                        .p_2()
                        .rounded_md()
                        .bg(t.bg_alt)
                        .text_sm()
                        .font_family(crate::theme::mono_font())
                        .child(SharedString::from(soft_wrap(&text)))),
                );
                buttons = buttons.child(button("up-close", tr("Close"), ButtonKind::Primary, &t).on_click(cx.listener(|v, _, w, _| v.finish(None, w))));
            }
        }
        window_root(&t)
            .track_focus(&self.focus)
            // Only a fresh press answers, not a key held from before the window opened.
            .on_key_down(cx.listener(|v, ev: &KeyDownEvent, w, cx| match ev.keystroke.key.as_str() {
                _ if ev.is_held => {}
                "escape" => v.finish(None, w),
                "enter" => v.ok(w, cx),
                _ => {}
            }))
            .child(body)
            .child(buttons)
    }
}

/// Open the dialog for `req`. Resolves to the answer, `None` when cancelled or closed.
pub fn open(req: Interaction, cx: &mut App) -> oneshot::Receiver<Option<String>> {
    let (tx, rx) = oneshot::channel();
    let (title, w, h) = match &req {
        Interaction::Input { .. } => (tr("Custom Uploader Input"), 460.0, 220.0),
        Interaction::Select { choices } => (tr("Custom Uploader Choice"), 420.0, (200.0 + 38.0 * choices.len().min(8) as f32).min(520.0)),
        Interaction::Output { .. } => (tr("Custom Uploader Output"), 560.0, 380.0),
    };
    let opts = crate::ui::window::tool_window_options(title, w, h, (320.0, 180.0), cx);
    let res = crate::ui::window::open_dialog(cx, opts, move |window, cx| {
        let view = cx.new(|cx| PromptView { req, field: None, done: Some(tx), focus: cx.focus_handle() });
        let fh = view.read(cx).focus.clone();
        fh.focus(window, cx);
        let v2 = view.clone();
        crate::ui::csd::on_close(window, cx, move |_, cx| {
            v2.update(cx, |v, _| {
                if let Some(tx) = v.done.take() {
                    let _ = tx.send(None);
                }
            });
            true
        });
        view
    });
    if let Err(e) = res {
        log::error!("cannot open custom uploader dialog: {e:#}");
    }
    rx
}

/// Debug builds: `CAPTARE_TEST_UPLOADER_PROMPT=input|select|output` opens a sample dialog.
#[cfg(debug_assertions)]
pub fn open_test_dialog(kind: &str, cx: &mut App) {
    let req = match kind {
        "select" => Interaction::Select { choices: vec!["eu.example.com".into(), "us.example.com".into(), "asia.example.com".into()] },
        "output" => Interaction::Output { title: "Result".into(), text: "{\"status\":\"ok\",\"url\":\"https://i.example.com/AbCdEf.png\",\"expires\":\"2026-12-31T23:59:59Z\"}".into() },
        _ => Interaction::Input { title: "Album name".into(), default: "screenshots".into() },
    };
    drop(open(req, cx));
}
