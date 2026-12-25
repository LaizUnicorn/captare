//! File dialogs (translated filter names) and the filters shared by several windows.

use std::path::PathBuf;

use crate::i18n::{n_, tr_str};

/// `(name, extensions)` pairs as taken by the portal file dialogs.
pub type Filter = &'static [(&'static str, &'static [&'static str])];

/// Every image format the tools can open.
pub const IMAGE_FILTER: Filter = &[(n_("Images"), &["png", "jpg", "jpeg", "webp", "gif", "bmp", "tif", "tiff", "ico"])];
/// Images that can be inserted into an annotation (editor and overlay).
pub const INSERT_IMAGE_FILTER: Filter = &[(n_("Images"), &["png", "jpg", "jpeg", "webp", "gif", "bmp"])];
/// Videos the converter, thumbnailer and trimmer accept.
pub const VIDEO_FILTER: Filter = &[(n_("Videos"), &["mp4", "mkv", "webm", "mov", "avi", "m4v", "flv", "wmv", "gif"])];
/// Videos the trimmer and the thumbnailer accept (a GIF has its own trimmer).
pub const FILM_FILTER: Filter = &[(n_("Videos"), &["mp4", "mkv", "webm", "mov", "avi", "m4v", "flv", "wmv"])];
pub const GIF_FILTER: Filter = &[("GIF", &["gif"])];
pub const TOML_FILTER: Filter = &[("TOML", &["toml"])];

fn translated<'a>(filters: &[(&'a str, &'a [&'a str])]) -> Vec<(&'a str, &'a [&'a str])> {
    filters.iter().map(|(name, ext)| (tr_str(name), *ext)).collect()
}

/// [`captare_capture::portal::open_file_dialog`] with translated filter names.
pub fn open_file_dialog(title: &str, multiple: bool, directory: bool, filters: &[(&str, &[&str])]) -> anyhow::Result<Vec<PathBuf>> {
    let r = captare_capture::portal::open_file_dialog(title, multiple, directory, &translated(filters));
    if let Ok(v) = &r {
        match &v[..] {
            [] => log::debug!("dialog \"{title}\": cancelled"),
            [p] => log::debug!("dialog \"{title}\": {}", p.display()),
            _ => log::debug!("dialog \"{title}\": {} chosen", v.len()),
        }
    }
    r
}

/// [`captare_capture::portal::save_file_dialog`] with translated filter names.
pub fn save_file_dialog(title: &str, suggested_name: &str, filters: &[(&str, &[&str])]) -> anyhow::Result<Option<PathBuf>> {
    let r = captare_capture::portal::save_file_dialog(title, suggested_name, &translated(filters));
    if let Ok(p) = &r {
        log::debug!("dialog \"{title}\": {}", p.as_ref().map_or("cancelled".to_string(), |p| p.display().to_string()));
    }
    r
}

/// A save dialog for a file that is always written in one format (`ext`): a name typed
/// without that extension, or with another one, gets it, so the file's name says what it
/// holds (PNG bytes never end up in a ".jpg").
pub fn save_file_dialog_as(title: &str, suggested_name: &str, filter_name: &str, ext: &str) -> anyhow::Result<Option<SaveTarget>> {
    let path = save_file_dialog(title, suggested_name, &[(filter_name, &[ext])])?;
    Ok(path.map(|p| with_own_extension(p, ext)))
}

/// Where a save dialog's file goes.
#[derive(Debug, PartialEq)]
pub struct SaveTarget {
    path: PathBuf,
    /// The dialog's own answer: it asked before replacing a file of that name.
    asked: bool,
}

impl SaveTarget {
    /// The file the user chose in the dialog, under this very name.
    pub fn chosen(path: PathBuf) -> SaveTarget {
        SaveTarget { path, asked: true }
    }

    /// The name was changed after the dialog.
    pub fn renamed(path: PathBuf) -> SaveTarget {
        SaveTarget { path, asked: false }
    }

    /// Write `data` and return where it went. A file the dialog didn't ask about is never
    /// replaced: the new one is called "name (1)" then.
    pub fn write(&self, data: &[u8]) -> anyhow::Result<PathBuf> {
        if self.asked {
            captare_core::fsutil::replace(&self.path, data)?;
            return Ok(self.path.clone());
        }
        Ok(captare_core::fsutil::write_unique(&self.path, data)?)
    }
}

fn with_own_extension(p: PathBuf, ext: &str) -> SaveTarget {
    let has = p.extension().map(|e| e.to_string_lossy().to_lowercase());
    match has {
        Some(e) if e == ext => SaveTarget::chosen(p),
        // Another kind of picture: that ending goes. Anything else after a dot is part of the
        // name ("trip 2026.12").
        Some(e) if IMAGE_FILTER[0].1.contains(&e.as_str()) => SaveTarget::renamed(p.with_extension(ext)),
        _ => {
            let mut name = p.file_name().unwrap_or_default().to_os_string();
            name.push(format!(".{ext}"));
            SaveTarget::renamed(p.with_file_name(name))
        }
    }
}

/// Close the message windows opened by [`show_message`] with this heading (e.g. a hint
/// that no longer applies).
pub fn close_message(heading: &str, cx: &mut gpui::App) {
    for w in cx.windows().into_iter().filter_map(|w| w.downcast::<MessageView>()) {
        let _ = w.update(cx, |v, window, _| {
            if v.heading == heading {
                window.remove_window();
            }
        });
    }
}

/// An informational window with an OK button: errors when no notification server runs
/// (so failures are never invisible) and one-time desktop hints. Messages with the same
/// heading replace each other instead of piling up.
pub fn show_message(heading: &str, message: &str, cx: &mut gpui::App) {
    use gpui::{AppContext as _, Global, WindowHandle};
    struct Open(Vec<(String, WindowHandle<MessageView>)>);
    impl Global for Open {}
    if !cx.has_global::<Open>() {
        cx.set_global(Open(Vec::new()));
    }
    let existing: Vec<WindowHandle<MessageView>> = cx.global::<Open>().0.iter().filter(|(h, _)| h == heading).map(|(_, w)| *w).collect();
    log::debug!("message shown: {heading}");
    let (heading_s, message_s) = (heading.to_string(), message.to_string());
    for w in existing {
        let (h2, m2) = (heading_s.clone(), message_s.clone());
        if w.update(cx, |v, window, cx| {
            v.heading = h2;
            v.message = m2;
            crate::ui::window::raise(window);
            cx.notify();
        })
        .is_ok()
        {
            return;
        }
    }
    let lines = message.chars().count() / 60 + message.lines().count();
    let h = (150.0 + 20.0 * lines as f32).min(480.0);
    let opts = crate::ui::window::tool_window_options(heading, 480.0, h, (360.0, 160.0), cx);
    match crate::ui::window::open_dialog(cx, opts, |window, cx| {
        let view = cx.new(|cx| MessageView { heading: heading_s.clone(), message: message_s.clone(), focus: cx.focus_handle() });
        view.read(cx).focus.clone().focus(window, cx);
        view
    }) {
        Ok(w) => {
            let open = &mut cx.global_mut::<Open>().0;
            open.retain(|(h, _)| h != heading);
            open.push((heading.to_string(), w));
        }
        Err(e) => log::error!("cannot open message window: {e:#}"),
    }
}

pub struct MessageView {
    heading: String,
    message: String,
    focus: gpui::FocusHandle,
}

impl gpui::Render for MessageView {
    fn render(&mut self, window: &mut gpui::Window, cx: &mut gpui::Context<Self>) -> impl gpui::IntoElement {
        let root = self.render_root(window, cx);
        crate::ui::csd::frame(root, window, cx)
    }
}

impl MessageView {
    fn render_root(&mut self, _: &mut gpui::Window, cx: &mut gpui::Context<Self>) -> impl gpui::IntoElement + gpui::Styled + use<> {
        use crate::ui::widgets::*;
        use gpui::{div, prelude::*};
        let t = crate::theme::Theme::get(cx).clone();
        window_root(&t)
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|_, ev: &gpui::KeyDownEvent, w, _| {
                // Not a key held from before the message opened: it would close it unread.
                if !ev.is_held && matches!(ev.keystroke.key.as_str(), "escape" | "enter") {
                    w.remove_window();
                }
            }))
            .child(crate::ui::scroll::scrolls(
                "message-body",
                div()
                    .id("message-body")
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .p_5()
                    .child(div().flex_none().text_lg().font_weight(gpui::FontWeight::SEMIBOLD).child(soft_wrap(&self.heading)))
                    .child(div().flex_none().text_color(t.text_muted).child(soft_wrap(&self.message))),
            ))
            .child(
                div()
                    .flex()
                    .justify_end()
                    .p_3()
                    .border_t_1()
                    .border_color(t.border)
                    .child(button("message-ok", crate::i18n::tr("OK"), ButtonKind::Primary, &t).on_click(|_, w, _| w.remove_window())),
            )
    }
}

/// Config text (shortcut or startup lines) in a monospace box with a Copy button. The
/// copy goes through the window's own clipboard (works on every desktop, GNOME
/// included, since the click gives the window focus).
pub fn code_block(id: &str, text: String, t: &crate::theme::Theme) -> gpui::Div {
    use crate::ui::widgets::*;
    use gpui::{ElementId, div, prelude::*};
    let copied = text.clone();
    div()
        .flex()
        .items_start()
        .gap_2()
        .child(
            div()
                .flex_1()
                .min_w_0()
                .p_2()
                .rounded(gpui::px(t.radius))
                .bg(t.surface)
                .border_1()
                .border_color(t.border)
                .text_xs()
                .font_family(crate::theme::mono_font())
                .children(text.lines().map(|l| div().min_h(gpui::px(14.0)).child(soft_wrap(l))).collect::<Vec<_>>()),
        )
        .child(icon_text_button(ElementId::Name(format!("{id}-copy").into()), "copy", crate::i18n::tr("Copy"), ButtonKind::Normal, t).on_click(move |_, _, cx| {
            cx.write_to_clipboard(gpui::ClipboardItem::new_string(copied.clone()));
        }))
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_saved_in_one_format_gets_its_extension() {
        assert_eq!(with_own_extension(PathBuf::from("a/shot"), "png"), SaveTarget::renamed("a/shot.png".into()));
        assert_eq!(with_own_extension(PathBuf::from("a/shot.PNG"), "png"), SaveTarget::chosen("a/shot.PNG".into()));
        assert_eq!(with_own_extension(PathBuf::from("a/shot.jpg"), "png"), SaveTarget::renamed("a/shot.png".into()));
        assert_eq!(with_own_extension(PathBuf::from("a/trip 2026.12"), "png"), SaveTarget::renamed("a/trip 2026.12.png".into()));
    }

    /// The dialog asked about "photo.jpg": the "photo.png" that is there stays.
    #[test]
    fn a_file_the_dialog_did_not_ask_about_is_never_replaced() {
        let d = tempfile::tempdir().unwrap();
        let there = d.path().join("photo.png");
        std::fs::write(&there, b"old").unwrap();
        let p = with_own_extension(d.path().join("photo.jpg"), "png").write(b"new").unwrap();
        assert_eq!((std::fs::read(&there).unwrap(), std::fs::read(&p).unwrap()), (b"old".to_vec(), b"new".to_vec()));
        assert_eq!(p, d.path().join("photo (1).png"));
        // Chosen by its own name, after the dialog's question.
        assert_eq!(with_own_extension(there.clone(), "png").write(b"new").unwrap(), there);
        assert_eq!(std::fs::read(&there).unwrap(), b"new");
    }
}
