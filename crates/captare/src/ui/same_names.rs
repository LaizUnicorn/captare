//! Files that are to be uploaded where others have their names: both are kept. A window
//! lists the taken names, to change one by one or all at once.

use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use captare_core::config::{Secrets, UploadSettings};
use captare_upload::browse::There;
use captare_upload::{Registry, UploadContext};
use futures::channel::oneshot;
use gpui::{App, AsyncApp, Context, ElementId, FocusHandle, KeyDownEvent, Window, div, prelude::*, px};

use crate::i18n::tr;
use crate::state::AppState;
use crate::theme::Theme;
use crate::ui::widgets::*;

/// Where files go.
#[derive(Clone)]
pub struct Place {
    pub registry: Arc<Registry>,
    pub id: String,
    pub options: toml::Table,
    pub secrets: Secrets,
    pub settings: UploadSettings,
}

impl Place {
    /// The destination `id` as it is set up.
    pub fn of(id: &str, cx: &App) -> Place {
        let st = AppState::get(cx);
        Place { registry: st.registry.clone(), id: id.to_string(), options: st.config.uploader_options(id), secrets: st.secrets.clone(), settings: st.config.upload.clone() }
    }

    fn there(&self, names: &[String]) -> Option<There> {
        let ctx = UploadContext { options: &self.options, secrets: &self.secrets, settings: &self.settings, progress: &|_, _| {}, cancel: &AtomicBool::new(false), interact: None };
        crate::headless::names_there(&self.registry, &self.id, &ctx, names)
    }
}

/// Which of `names` are taken, by what is there or by one before them.
fn taken(there: &There, names: &[String]) -> Vec<bool> {
    let mut all = there.clone();
    names.iter().map(|n| !all.take(n)).collect()
}

/// The extension of `name` with its dot, or nothing.
fn extension(name: &str) -> String {
    std::path::Path::new(name).extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default()
}

fn without(name: &str, ext: &str) -> String {
    name.strip_suffix(ext).unwrap_or(name).to_string()
}

/// Names for all files from one: "Holiday 1.png", "Holiday 2.jpg", … (one file: without a
/// number), passing over what is there.
fn one_name(there: &There, originals: &[String], base: &str) -> Vec<String> {
    let base = captare_core::fsutil::sanitize_file_name(base.trim());
    let mut all = there.clone();
    let width = originals.len().to_string().len();
    originals
        .iter()
        .enumerate()
        .map(|(i, o)| {
            let ext = extension(o);
            all.free(&if originals.len() == 1 { format!("{base}{ext}") } else { format!("{base} {:0width$}{ext}", i + 1) })
        })
        .collect()
}

/// The names to upload `names` under, none of them taken: the user is asked while some are.
/// `None`: cancelled. Destinations that can't tell get the names as they are.
pub async fn settle(place: Place, names: Vec<String>, cx: &mut AsyncApp) -> Option<Vec<String>> {
    let originals = names.clone();
    let mut names = names;
    loop {
        let (p, n) = (place.clone(), names.clone());
        let Some(there) = cx.background_spawn(crate::trail::current().follow(async move { p.there(&n) })).await else { return Some(names) };
        let clashes = taken(&there, &names).iter().filter(|b| **b).count();
        if clashes == 0 {
            return Some(names);
        }
        log::info!("{}{clashes} of {} names are taken on {}: asking", crate::trail::current(), names.len(), place.id);
        let host = place.registry.get(&place.id).map(|u| u.name()).unwrap_or_else(|| place.id.clone());
        let rx = cx.update(|cx| open(host, there, originals.clone(), names, cx));
        // Asked again below: what was typed can be taken too.
        names = rx.await.ok().flatten()?;
    }
}

struct SameNames {
    host: String,
    there: There,
    originals: Vec<String>,
    /// The new names as typed, without their extensions (those stay).
    fields: Vec<String>,
    /// Which can't be used: taken, or empty.
    taken: Vec<bool>,
    /// The files listed (indexes): those with a taken name, all after One Name for All.
    rows: Vec<usize>,
    base: String,
    done: Option<oneshot::Sender<Option<Vec<String>>>>,
    focus: FocusHandle,
}

fn open(host: String, there: There, originals: Vec<String>, names: Vec<String>, cx: &mut App) -> oneshot::Receiver<Option<Vec<String>>> {
    let (tx, rx) = oneshot::channel();
    let opts = crate::ui::window::tool_window_options(tr("Same File Names"), 620.0, 440.0, (460.0, 320.0), cx);
    let res = crate::ui::window::open(cx, opts, move |window, cx| {
        let view = cx.new(|cx| {
            let rows: Vec<usize> = taken(&there, &names).iter().enumerate().filter(|(_, b)| **b).map(|(i, _)| i).collect();
            // The names offered are free: the taken ones get a number.
            let mut all = there.clone();
            for n in names.iter().enumerate().filter(|(i, _)| !rows.contains(i)).map(|(_, n)| n) {
                all.take(n);
            }
            let mut names = names;
            for &i in &rows {
                names[i] = all.free(&names[i]);
            }
            let taken = vec![false; names.len()];
            let fields = names.iter().zip(&originals).map(|(n, o)| without(n, &extension(o))).collect();
            SameNames { host, there, originals, fields, taken, rows, base: String::new(), done: Some(tx), focus: cx.focus_handle() }
        });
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
        crate::pipeline::error(tr("Cannot open the window"), &e, cx);
    }
    rx
}

impl SameNames {
    fn finish(&mut self, ok: bool, window: &mut Window) {
        if ok && self.taken.contains(&true) {
            return;
        }
        if let Some(tx) = self.done.take() {
            let _ = tx.send(ok.then(|| self.names()));
        }
        window.remove_window();
    }

    /// The names as they are now; empty where nothing is typed.
    fn names(&self) -> Vec<String> {
        self.fields.iter().zip(&self.originals).map(|(f, o)| if f.trim().is_empty() { String::new() } else { captare_core::fsutil::sanitize_file_name(&format!("{}{}", f.trim(), extension(o))) }).collect()
    }

    fn check(&mut self) {
        let names = self.names();
        self.taken = taken(&self.there, &names).into_iter().zip(&names).map(|(t, n)| t || n.is_empty()).collect();
    }

    fn name_all(&mut self, cx: &mut Context<Self>) {
        if self.base.trim().is_empty() {
            return;
        }
        self.fields = one_name(&self.there, &self.originals, &self.base).iter().zip(&self.originals).map(|(n, o)| without(n, &extension(o))).collect();
        self.rows = (0..self.fields.len()).collect();
        self.check();
        cx.notify();
    }

    fn row(&mut self, i: usize, t: &Theme, window: &mut Window, cx: &mut Context<Self>) -> gpui::Div {
        let original = self.originals[i].clone();
        let ext = extension(&original);
        let (edited, field) = edited_text_field(ElementId::Name(format!("same-{i}").into()), &self.fields[i], tr("File Name").into(), window, cx);
        if let Some(typed) = edited {
            self.fields[i] = typed;
            self.check();
            notify_after_draw(cx);
        }
        div()
            .w_full()
            .h(px(40.0))
            .flex()
            .items_center()
            .gap_2()
            .px_1()
            .text_sm()
            .child(div().id(ElementId::Name(format!("same-old-{i}").into())).w(gpui::relative(0.4)).flex_none().truncate().text_color(t.text_muted).tooltip(text_tooltip(original.clone())).child(original))
            .child(div().flex_1().min_w_0().child(field))
            .child(div().w(px(48.0)).flex_none().text_color(t.text_muted).child(ext))
            .child(div().w(px(64.0)).flex_none().text_xs().text_color(t.danger_text()).when(self.taken[i], |d| d.child(tr("Taken"))))
    }

    fn render_root(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement + gpui::Styled + use<> {
        let t = Theme::get(cx).clone();
        let count = self.originals.len();
        let (edited, base) = edited_text_field(ElementId::Name("same-base".into()), &self.base, tr("New name").into(), window, cx);
        if let Some(b) = edited {
            self.base = b;
            notify_after_draw(cx);
        }
        let ready = !self.taken.contains(&true);
        let rows = gpui::uniform_list(
            "same-list",
            self.rows.len(),
            cx.processor(|v: &mut SameNames, range: std::ops::Range<usize>, window, cx| {
                let t = Theme::get(cx).clone();
                let shown: Vec<usize> = range.filter_map(|r| v.rows.get(r).copied()).collect();
                shown.into_iter().map(|i| v.row(i, &t, window, cx)).collect::<Vec<_>>()
            }),
        )
        .flex_1()
        .min_h_0();
        div()
            .id("same-names")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|v, ev: &KeyDownEvent, w, _| match ev.keystroke.key.as_str() {
                _ if ev.is_held => {}
                "escape" => v.finish(false, w),
                "enter" => v.finish(true, w),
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
            .child(heading(tr("Same File Names"), &t))
            .child(div().text_sm().child(trf!("Files with these names are already on {host}. Both are kept: choose other names for the new ones.", host = self.host)))
            .when(count > 1, |d| {
                d.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(div().flex_none().text_sm().child(tr("One Name for All")))
                        .child(div().flex_1().min_w_0().child(base))
                        .child(button("same-all", trn!("Name {n} File", "Name All {n} Files", count), ButtonKind::Normal, &t).on_click(cx.listener(|v, _, _, cx| v.name_all(cx)))),
                )
            })
            .child(rows)
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap_2()
                    .child(button("same-cancel", tr("Cancel"), ButtonKind::Normal, &t).on_click(cx.listener(|v, _, w, _| v.finish(false, w))))
                    .child(button("same-go", tr("Upload"), ButtonKind::Primary, &t).when(!ready, |b| b.opacity(0.4)).on_click(cx.listener(|v, _, w, _| v.finish(true, w)))),
            )
    }
}

impl Render for SameNames {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let root = self.render_root(window, cx);
        crate::ui::csd::frame(root, window, cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn files_of_one_batch_dont_take_each_others_name() {
        let there = There::new(names(&["a.png"]));
        assert_eq!(taken(&there, &names(&["A.png", "b.png", "B.png", "c.png"])), [true, false, true, false]);
    }

    #[test]
    fn one_name_numbers_all_files_and_passes_over_taken_ones() {
        let there = There::new(names(&["Holiday 2.jpg", "Trip.png"]));
        assert_eq!(one_name(&there, &names(&["x.png", "y.jpg", "z"]), " Holiday "), ["Holiday 1.png", "Holiday 2 (1).jpg", "Holiday 3"]);
        assert_eq!(one_name(&there, &names(&["x.png"]), "Trip"), ["Trip (1).png"]);
        // The same width, so they sort in order; never a path.
        let many = vec!["p.png".to_string(); 10];
        let v = one_name(&there, &many, "a/b");
        assert!(v[0].ends_with(" 01.png") && v[9].ends_with(" 10.png") && !v[0].contains('/'), "{v:?}");
        assert!(!taken(&there, &v).contains(&true));
    }
}
