//! How versions of the changelog look, on the About page and in the update window.

use gpui::{Div, FontWeight, Rgba, SharedString, Stateful, div, prelude::*, px};

use crate::changelog::{Group, Version};
use crate::i18n::tr;
use crate::theme::{Theme, with_alpha};
use crate::command::Command;
use crate::state::AppState;
use crate::ui::widgets::{ButtonKind, button, soft_wrap, tooltip_text};

/// The label and color of a kind of change in CHANGELOG.md.
fn kind(name: &str, t: &Theme) -> Option<(&'static str, Rgba)> {
    Some(match name {
        "Added" => (tr("Added"), t.success),
        "Improved" => (tr("Improved"), t.accent),
        "Fixed" => (tr("Fixed"), t.warning),
        "Security" => (tr("Security"), t.accent),
        "Removed" => (tr("Removed"), t.danger),
        _ => return None,
    })
}

/// Whether CHANGELOG.md may use this heading.
#[cfg(test)]
pub fn known(name: &str) -> bool {
    ["Added", "Improved", "Fixed", "Security", "Removed"].contains(&name)
}

/// A button that opens the changelog on GitHub.
pub fn changelog_link(id: &'static str, t: &Theme) -> Stateful<Div> {
    button(id, tr("View on GitHub"), ButtonKind::Ghost, t)
        .text_color(t.accent)
        .tooltip(tooltip_text(crate::changelog::URL))
        .on_click(|_, _, cx| AppState::get(cx).commands.send(Command::OpenUrl { url: crate::changelog::URL.to_string() }))
}

/// `versions` one under the other, newest first as given. `current` is marked as the
/// installed one.
pub fn versions(versions: &[Version], current: Option<&str>, t: &Theme) -> Div {
    let mut list = div().flex().flex_col().flex_none().w_full().min_w_0();
    for (i, v) in versions.iter().enumerate() {
        let header = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .child(div().font_weight(FontWeight::SEMIBOLD).child(SharedString::from(v.version.clone())))
            .when(current == Some(v.version.as_str()), |d| d.child(pill(tr("Installed"), t.accent)))
            .when(!v.date.is_empty(), |d| d.child(div().text_xs().text_color(t.text_muted).child(SharedString::from(v.date.clone()))));
        list = list.child(
            div()
                .flex()
                .flex_col()
                .flex_none()
                .gap_3()
                .when(i > 0, |d| d.mt_4().pt_4().border_t_1().border_color(with_alpha(t.border, 0.6)))
                .child(header)
                .children(v.groups.iter().map(|g| group(g, t))),
        );
    }
    list
}

fn pill(label: impl Into<SharedString>, color: Rgba) -> Div {
    div().flex_none().px_2().py_0p5().rounded_full().bg(with_alpha(color, 0.15)).text_xs().font_weight(FontWeight::MEDIUM).text_color(color).child(label.into())
}

fn group(g: &Group, t: &Theme) -> Div {
    let (label, color) = kind(&g.kind, t).map(|(l, c)| (SharedString::from(l), c)).unwrap_or((SharedString::from(g.kind.clone()), t.text_muted));
    div().flex().flex_col().gap_1p5().when(!label.is_empty(), |d| d.child(div().flex().child(pill(label, color)))).children(g.items.iter().map(|text| {
        div()
            .flex()
            .items_start()
            .gap_2()
            .pl_1()
            .text_sm()
            .line_height(px(20.0))
            // The dot sits in the middle of the first line.
            .child(div().flex_none().h(px(20.0)).flex().items_center().child(div().size(px(5.0)).rounded_full().bg(color)))
            .child(div().flex_1().min_w_0().child(soft_wrap(text)))
    }))
}
