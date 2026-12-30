//! Remote storage browser and AI image analysis.
//!
//! * **Remote storage browser** (ShareX "Remote storage browser"): browse, download,
//!   delete and upload files on configured destinations that support listing
//!   (see [`captare_upload::browse`]).
//! * **Analyze image** (ShareX "Analyze image"): opt-in description of an image by a
//!   user-configured AI provider (see [`captare_upload::ai`]). Nothing is sent unless one
//!   is configured and the user asks for it.
//!
//! All network and file IO runs on the background executor.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use captare_core::ai_providers;
use captare_core::config::{AiSettings, Secrets, UploadSettings};
use captare_upload::browse::{self, RemoteEntry};
use captare_upload::{Registry, UploadContext, UploadData};
use gpui::{App, Bounds, ClickEvent, Context, ElementId, Entity, Pixels, RenderImage, SharedString, Window, canvas, div, point, prelude::*, px, size};
use gpui_ce_elements::editable_text::{EditableTextState, StringStorage, text_area, text_input};

use crate::i18n::tr;
use crate::import::Prepared;
use crate::state::AppState;
use crate::theme::{Theme, with_alpha};
use crate::ui::widgets::*;

mod analyze;
mod browser;

pub use analyze::{analyze_image, open_analyze};
pub use browser::{open_remote_browser, pick_folder};

use crate::ui::dialogs::IMAGE_FILTER;

use crate::ui::window::tool_window_options as window_options;

fn line_input(state: &Entity<EditableTextState>, placeholder: &'static str, t: &Theme) -> impl IntoElement + use<> {
    text_input(ElementId::Name(format!("rt-line-{}", state.entity_id()).into()))
        .state(state.downgrade())
        .placeholder(placeholder)
        .placeholder_color(t.text_muted)
        .caret_color(hsla(t.accent))
        .w_full()
        .whitespace_nowrap()
        // Long text scrolls inside the field instead of running past it.
        .min_w_0()
        .overflow_x_scroll()
        .px_3()
        .py(px(6.0))
        .rounded(px(t.radius))
        .border_1()
        .border_color(t.border)
        .bg(t.surface)
        .text_sm()
        .text_color(t.text)
}

fn new_text(s: &str, cx: &mut App) -> Entity<EditableTextState> {
    let s = s.to_string();
    cx.new(|cx| EditableTextState::new(StringStorage::from(s), cx))
}

fn text_of(e: &Entity<EditableTextState>, cx: &App) -> String {
    e.read(cx).as_str().to_string()
}

/// Host part of a URL for display (`https://api.x.com/v1` → `api.x.com`).
fn host_of(url: &str) -> String {
    let rest = url.trim().split_once("://").map(|(_, r)| r).unwrap_or(url.trim());
    rest.split(['/', '?', '#']).next().unwrap_or_default().rsplit('@').next().unwrap_or_default().to_string()
}

/// Persist secrets changed by uploads/browsing (refreshed tokens, pinned host keys).
pub(crate) fn save_secrets(updated: Vec<(String, String)>, cx: &mut App) {
    if updated.is_empty() {
        return;
    }
    let st = AppState::get_mut(cx);
    if captare_upload::oauth::store_updated(&mut st.secrets, updated).is_empty() {
        return;
    }
    let saved = st.secrets.save();
    crate::app::report_save(&saved, cx);
}

fn status_line(text: &str, busy: bool, error: bool, progress: Option<(u64, u64)>, t: &Theme) -> gpui::Div {
    let color = if error { t.danger } else { t.text_muted };
    let mut text = text.to_string();
    if let Some((done, total)) = progress.filter(|(d, _)| *d > 0) {
        if total > 0 {
            text = format!("{text} {}%  ({} / {})", (done * 100 / total.max(1)).min(100), human_size(done), human_size(total));
        } else {
            text = format!("{text} {}", human_size(done));
        }
    }
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap_2()
        .px_4()
        .py_2()
        .min_h(px(34.0))
        .border_t_1()
        .border_color(t.border)
        .bg(t.bg_alt)
        .text_xs()
        .text_color(color)
        .when(busy, |d| d.child(div().size(px(8.0)).flex_none().rounded_full().bg(t.accent)))
        // Wrap (up to three lines) so long paths, URLs and errors stay readable in the box.
        .child(div().flex_1().min_w_0().line_clamp(3).child(if text.is_empty() { tr("Ready").to_string() } else { crate::ui::tools::breakable(&text) }))
}
