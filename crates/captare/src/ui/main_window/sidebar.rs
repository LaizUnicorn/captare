//! The navigation sidebar (ShareX's main window menu strip).

use super::*;

/// Windows draws the sidebar's text larger and heavier (Segoe UI), so the icons beside it
/// looked a size too small there.
const NAV_ICON_EXTRA: f32 = if cfg!(windows) { 2.0 } else { 0.0 };

/// Heights of the menu's parts.
const LOGO_H: f32 = 56.0;
const NO_LOGO_H: f32 = 8.0;
const SEP_H: f32 = 9.0;
/// The sections at the top whose rows are drawn at full size: what Captare does, and what
/// happens to its results. The settings and folders after them are smaller and lighter.
const MAIN_SECTIONS: usize = 2;
/// Between two rows (`gap_0p5`) and below the last (`pb_2`).
const GAP: f32 = 2.0;
const BOTTOM: f32 = 8.0;

/// How tall the window must be to show every entry, each on one line.
pub(super) fn height(items: &[(Nav, &'static str, &'static str)], logo: bool) -> f32 {
    let mut section = 0;
    let rows: f32 = items
        .iter()
        .map(|(n, ..)| {
            if matches!(n, Nav::Sep) {
                section += 1;
                SEP_H
            } else if section >= MAIN_SECTIONS {
                light_row_h()
            } else {
                row_h()
            }
        })
        .sum();
    (if logo { LOGO_H } else { NO_LOGO_H }) + rows + GAP * items.len().saturating_sub(1) as f32 + BOTTOM
}

fn row_h() -> f32 {
    crate::theme::room(34.0, 28.0)
}

fn light_row_h() -> f32 {
    crate::theme::room(28.0, 24.0)
}

impl MainWindow {
    /// The first time the window opens: taller if entries still are out of sight (long,
    /// translated names take two lines), as far as the screen goes.
    pub(super) fn fit_menu(&self, window: &mut Window, cx: &App) {
        let hidden = self.nav_scroll.max_offset().y;
        if hidden < px(1.0) || window.is_maximized() || window.is_fullscreen() {
            return;
        }
        let now = window.viewport_size();
        let Some(area) = usable_area(cx) else { return };
        // (On Wayland a window doesn't know where it is, only how tall the screen is.)
        let at = window.bounds().top();
        let most = if at >= area.top() && at < area.bottom() && !cfg!(target_os = "linux") { area.bottom() - at } else { area.size.height };
        let want = (now.height + hidden).ceil().min(most);
        if want > now.height {
            log::debug!("the main window gets {} px tall to show its whole menu", f32::from(want));
            window.resize(gpui::size(now.width, want));
        }
    }

    pub(super) fn sidebar(&self, t: &Theme, window: &Window, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        // Client-side decorations: the logo row moves the window, and window buttons the
        // desktop puts on the left go before the logo.
        let left_controls = crate::ui::csd::controls(crate::ui::csd::Side::Left, window, cx);
        let show_logo = AppState::config(cx).general.sidebar_logo;
        let open = match &self.menu.open {
            Some(MenuKey::Flyout(f)) => Some(*f),
            _ => None,
        };
        let mut nav = div().id("nav").flex_1().min_h_0().flex().flex_col().gap_0p5().px_2().pb_2().overflow_y_scroll().track_scroll(&self.nav_scroll);
        let mut section = 0;
        let mut seen: Vec<Page> = Vec::new();
        for (i, (n, ic, label)) in nav_items(cx).into_iter().enumerate() {
            if matches!(n, Nav::Sep) {
                section += 1;
                nav = nav.child(div().h(px(SEP_H)).flex_none().flex().items_center().px_3().child(div().h(px(1.0)).w_full().bg(with_alpha(t.border, 0.8))));
                continue;
            }
            let light = section >= MAIN_SECTIONS;
            let sel = match &n {
                Nav::Page(p) => {
                    let first = !seen.contains(p);
                    seen.push(*p);
                    first && open.is_none() && self.page == *p
                }
                Nav::Flyout(f) => open == Some(*f),
                _ => false,
            };
            let hover = t.surface_hover;
            let mut row = div()
                .id(ElementId::Name(format!("nav-{i}").into()))
                .flex()
                .flex_none()
                .items_center()
                .gap_3()
                .px_3()
                // Long (translated) names wrap to a second line instead of being cut.
                .min_h(px(if light { light_row_h() } else { row_h() }))
                .py(px(3.0))
                .rounded(px(t.radius))
                .cursor_pointer()
                .text_sm()
                .text_color(if light && !sel { t.text_muted } else { t.text })
                .when(sel, |d| d.bg(t.selection_bg()))
                .when(!sel, |d| d.hover(move |s| s.bg(hover)))
                .child(icon(ic, if sel { t.accent } else { t.text_muted }, if light { 16.0 } else { 18.0 } + NAV_ICON_EXTRA))
                .child(div().flex_1().min_w_0().line_clamp(2).text_ellipsis().line_height(gpui::relative(1.15)).child(label))
                // Full name on hover for long (translated) page names; flyout rows open a
                // menu on hover instead.
                .when(!matches!(n, Nav::Flyout(_)) && label.chars().count() > 20, |d| d.tooltip(crate::ui::widgets::text_tooltip(label.to_string())));
            match n {
                Nav::Flyout(f) => {
                    row = row
                        .child(icon("chevron-right", if sel { t.text } else { t.text_muted }, 14.0))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |mw, _, window, cx| {
                                cx.stop_propagation();
                                if mw.menu.open == Some(MenuKey::Flyout(f)) {
                                    mw.menu.close();
                                    cx.notify();
                                } else {
                                    mw.open_flyout(f, window, cx);
                                }
                            }),
                        )
                        // Like a menu bar: while one flyout is open, hovering another switches to it.
                        .on_hover(cx.listener(move |mw, hovered: &bool, window, cx| {
                            if *hovered && matches!(mw.menu.open, Some(MenuKey::Flyout(g)) if g != f) {
                                mw.open_flyout(f, window, cx);
                            }
                        }));
                }
                Nav::Page(p) => row = row.on_click(cx.listener(move |mw, _, _, cx| mw.go(p, cx))),
                Nav::Run(a) => row = row.on_click(move |_, _, cx| AppState::get(cx).commands.send(Command::run(a.clone()))),
                Nav::Call(f) => row = row.on_click(move |_, _, cx| f(cx)),
                Nav::Sep => {}
            }
            nav = nav.child(row);
        }
        let progress = crate::ui::progress::current();
        let recording = crate::ui::recording::is_recording(cx);
        div()
            .id("sidebar")
            .flex()
            .flex_col()
            .flex_none()
            .w(px(SIDEBAR_W))
            .h_full()
            .bg(t.bg_alt)
            .rounded_tl(crate::ui::csd::top_radii(window).0)
            .border_r_1()
            .border_color(t.border)
            // Clicking anywhere in the sidebar (outside a flyout entry) closes the flyout.
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|mw, _, _, cx| {
                    if mw.menu.is_open() {
                        mw.menu.close();
                        cx.notify();
                    }
                }),
            )
            .child(if show_logo {
                crate::ui::csd::drag_area("sidebar-logo", window)
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap_2()
                    .when(left_controls.is_none(), |d| d.px_4())
                    .when(left_controls.is_some(), |d| d.pr_4())
                    .h(px(LOGO_H))
                    .children(left_controls)
                    .child(icon_image())
                    .child(div().text_lg().font_weight(gpui::FontWeight::SEMIBOLD).child("Captare"))
            } else {
                // Logo off: window buttons on the left (client-side decorations) keep
                // their row; otherwise only a little space above the first entry.
                let has_controls = left_controls.is_some();
                crate::ui::csd::drag_area("sidebar-logo", window).flex().flex_none().items_center().when(has_controls, |d| d.h(px(40.0))).when(!has_controls, |d| d.h(px(NO_LOGO_H))).children(left_controls)
            })
            .child(nav.child(crate::ui::scroll::bar("nav", &self.nav_scroll)))
            .when(recording, |d| {
                d.child(
                    div()
                        .m_2()
                        .p_2()
                        .rounded(px(t.radius))
                        .bg(with_alpha(t.danger, 0.15))
                        .flex()
                        .items_center()
                        .gap_2()
                        .text_sm()
                        .child(icon("record", t.danger, 16.0))
                        .child(tr("Recording"))
                        .child(div().flex_1())
                        .child(button("stop-rec", tr("Stop"), ButtonKind::Danger, t).on_click(|_, _, cx| crate::ui::recording::stop(false, cx))),
                )
            })
            .children(progress.map(|(host, frac)| {
                div()
                    .m_2()
                    .p_2()
                    .rounded(px(t.radius))
                    .bg(t.surface)
                    .flex()
                    .flex_col()
                    .gap_1()
                    .text_xs()
                    .child(div().min_w_0().truncate().child(trf!("Uploading to {host}…", host)))
                    .child(div().h(px(4.0)).w_full().rounded_full().bg(t.border).child(div().h_full().rounded_full().bg(t.accent).w(gpui::relative(frac.unwrap_or(0.3)))))
                    .children(upload_rows(t))
            }))
    }
}

/// The uploads under way, each with a button that stops it.
fn upload_rows(t: &Theme) -> Vec<gpui::Div> {
    const SHOWN: usize = 5;
    let rows = crate::ui::progress::uploads();
    let more = rows.len().saturating_sub(SHOWN);
    let mut out: Vec<gpui::Div> = rows
        .into_iter()
        .take(SHOWN)
        .map(|u| {
            let id = u.id;
            let state = if u.stopping { tr("Stopping…").to_string() } else { u.percent.map(|p| format!("{p} %")).unwrap_or_default() };
            let line = div()
                .flex()
                .items_center()
                .gap_1()
                .child(div().id(ElementId::Name(format!("upload-{id:?}").into())).flex_1().min_w_0().truncate().tooltip(text_tooltip(u.what.clone())).child(u.what))
                .child(div().flex_none().text_color(t.text_muted).child(state))
                .child(icon_button("close", tr("Stop This Upload"), t).id(ElementId::Name(format!("stop-{id:?}").into())).size(px(20.0)).on_click(move |_, _, cx| {
                    crate::ui::progress::stop(id);
                    cx.refresh_windows();
                }));
            div().flex().flex_col().child(line).when(!u.times.is_empty() && !u.stopping, |d| d.child(div().truncate().text_color(t.text_muted).child(u.times)))
        })
        .collect();
    if more > 0 {
        out.push(div().text_color(t.text_muted).child(trn!("and {n} more", "and {n} more", more)));
    }
    out
}
