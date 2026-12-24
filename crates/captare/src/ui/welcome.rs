//! The window of the very first start: language, colors and starting with the desktop.
//! Everything applies at once and is also in Settings.

use gpui::{App, Context, Window, div, prelude::*};

use crate::i18n::tr;
use crate::state::AppState;
use crate::theme::Theme;
use crate::ui::widgets::*;
use captare_core::config::Theme as ThemePref;

struct Welcome {
    focus: gpui::FocusHandle,
}

pub fn open(cx: &mut App) {
    let opts = crate::ui::window::tool_window_options(tr("Welcome to Captare"), 640.0, 560.0, (480.0, 420.0), cx);
    let res = crate::ui::window::open(cx, opts, |window, cx| {
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        window.activate();
        cx.new(|_| Welcome { focus })
    });
    if let Err(e) = res {
        log::error!("cannot open the welcome window: {e:#}");
    }
}

impl Render for Welcome {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = Theme::get(cx).clone();
        let g = AppState::config(cx).general.clone();
        let mut languages = vec![(crate::i18n::SYSTEM, tr("System"))];
        languages.extend(crate::i18n::LANGUAGES.iter().map(|l| (l.code, l.native)));
        let language = if g.language.eq_ignore_ascii_case(crate::i18n::SYSTEM) { crate::i18n::SYSTEM } else { crate::i18n::resolve(&g.language) };
        let autostart = crate::ui::autostart::is_enabled().unwrap_or(g.autostart);
        let head = |s: &'static str| div().font_weight(gpui::FontWeight::SEMIBOLD).child(s);
        let body = div()
            .id("welcome")
            .size_full()
            .p_5()
            .flex()
            .flex_col()
            .gap_4()
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap_3()
                    .child(crate::ui::csd::app_icon(40.0))
                    .child(div().text_xl().font_weight(gpui::FontWeight::BOLD).child(tr("Welcome to Captare"))),
            )
            .child(div().flex().flex_col().flex_none().gap_2().child(head(tr("Language"))).child(segmented(
                "wl-lang",
                &languages,
                &language,
                crate::app::set_language,
                &t,
            )))
            .child(div().flex().flex_col().flex_none().gap_2().child(head(tr("Theme"))).child(div().flex().child(segmented(
                "wl-theme",
                &[(ThemePref::System, tr("System")), (ThemePref::Light, tr("Light")), (ThemePref::Dark, tr("Dark"))],
                &g.theme,
                |v, cx| {
                    AppState::update_config(cx, |c| c.general.theme = v);
                    crate::theme::apply(cx);
                },
                &t,
            ))))
            .child(
                row(
                    tr("Start with the Desktop"),
                    Some(tr("Runs in the background after you log in")),
                    switch("wl-start", autostart, &t).on_click(|_, _, cx| crate::app::toggle_autostart(cx)),
                    &t,
                )
                .flex_none(),
            )
            .child(muted(tr("Everything else is in Settings, and can be changed at any time"), &t).flex_none());
        let root = window_root(&t)
            .track_focus(&self.focus)
            .on_key_down(|ev: &gpui::KeyDownEvent, window, _| {
                if !ev.is_held && matches!(ev.keystroke.key.as_str(), "escape" | "enter") {
                    window.remove_window();
                }
            })
            .child(div().flex_1().min_h_0().child(crate::ui::scroll::scrolls("welcome-bar", body)))
            .child(
                div()
                    .flex()
                    .flex_none()
                    .justify_end()
                    .px_5()
                    .pb_4()
                    .child(button("wl-done", tr("Get Started"), ButtonKind::Primary, &t).on_click(|_, window, _| window.remove_window())),
            );
        crate::ui::csd::frame(root, window, cx)
    }
}
