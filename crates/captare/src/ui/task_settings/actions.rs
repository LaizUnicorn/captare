//! The Actions page (programs run on a capture) and the Watch Folders page.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use captare_core::AfterCaptureTask;
use captare_core::config::{CustomAction, WatchFolder};
use captare_tools::actions::{join_args, split_args};

use super::menus::Pick;
use super::*;
use crate::ui::main_window::setting_rows::block;

/// Custom actions offered at most.
const MAX_ACTIONS: usize = 64;

/// Change the custom action at `i`, if it is still there.
fn at(i: usize, f: impl FnOnce(&mut CustomAction)) -> impl FnOnce(&mut Config) {
    move |c| {
        if let Some(a) = c.actions.get_mut(i) {
            f(a);
        }
    }
}

impl TaskWindow {
    /// Show or hide the details of the action at `i`.
    fn open_action(&mut self, i: usize, cx: &mut Context<Self>) {
        self.action = if self.action == Some(i) { None } else { Some(i) };
        self.drafts.clear();
        cx.notify();
    }

    /// Programs run on a capture by the "Run Custom Actions" task.
    pub(super) fn actions(&mut self, c: &Config, t: &Theme, window: &mut Window, cx: &mut Context<Self>) -> Vec<Rows> {
        use TaskGroup::Actions as G;
        let count = c.actions.len();
        let mut d = card(Some(tr("Actions")), t).child(div().pb_2().child(muted(tr("Programs run on each capture by the \"Run Custom Actions\" task, in this order."), t)));
        for (i, a) in c.actions.iter().enumerate() {
            let open = self.action == Some(i);
            let name = if a.name.trim().is_empty() { tr("Unnamed Action").to_string() } else { a.name.clone() };
            let id = |k: &str| ElementId::Name(format!("ts-act-{k}-{i}").into());
            let line = div()
                .flex()
                .items_center()
                .gap_2()
                .py_1()
                .child(
                    div()
                        .id(id("row"))
                        .flex_1()
                        .min_w_0()
                        .cursor_pointer()
                        .on_click(cx.listener(move |w, _, _, cx| w.open_action(i, cx)))
                        .child(div().text_sm().truncate().child(name))
                        .child(div().text_xs().text_color(t.text_muted).truncate().child(a.program.clone())),
                )
                .when(i > 0, |d| {
                    d.child(icon_button("chevron-up", tr("Move Up"), t).id(id("up")).on_click(cx.listener(move |w, _, _, cx| {
                        w.action = None;
                        w.drafts.clear();
                        let up = move |c: &mut Config| {
                            if i < c.actions.len() {
                                c.actions.swap(i, i - 1);
                            }
                        };
                        w.target.clone().edit(G, up, cx);
                    })))
                })
                .child(icon_button("edit", tr("Edit"), t).id(id("edit")).when(open, |b| b.bg(t.selection_bg())).on_click(cx.listener(move |w, _, _, cx| w.open_action(i, cx))))
                .child(icon_button("trash", tr("Remove"), t).id(id("del")).on_click(cx.listener(move |w, _, _, cx| {
                    w.action = None;
                    w.drafts.clear();
                    let remove = move |c: &mut Config| {
                        if i < c.actions.len() {
                            c.actions.remove(i);
                        }
                    };
                    w.target.clone().edit(G, remove, cx);
                })))
                .child(self.toggle(&format!("act-on-{i}"), a.enabled, G, move |c| at(i, |a| a.enabled = !a.enabled)(c), t));
            d = d.child(block(format!("{} {}", a.name, a.program), line));
            let details = fold(ElementId::Name(format!("ts-act-fold-{i}").into()), open, window, cx);
            if details.visible() {
                let rows = self.action_rows(i, count, a, t, window, cx);
                d = d.group(details, true, |_| rows);
            }
        }
        if count < MAX_ACTIONS {
            let add = button_row(icon_text_button("ts-act-add", "plus", tr("Add Action"), ButtonKind::Normal, t).on_click(cx.listener(move |w, _, _, cx| {
                w.action = Some(count);
                w.drafts.clear();
                let new = CustomAction { name: String::new(), program: String::new(), args: vec!["$input".into()], output_extension: None, extensions: vec![], enabled: true, hidden_window: false };
                w.target.clone().edit(G, move |c| c.actions.push(new), cx);
            })));
            d = d.child(block(tr("Add Action"), add));
        }
        if count > 0 && !c.task.after_capture.contains(&AfterCaptureTask::RunActions) {
            d = d.child(div().pt_2().text_xs().text_color(t.warning).child(tr("These actions don't run yet: turn on \"Run Custom Actions\" on the After Capture page.")));
        }
        vec![d]
    }

    /// The details of the action at `i` (of `count`: it is in the keys, so removing an
    /// action can't leave its text in the next one's fields).
    fn action_rows(&mut self, i: usize, count: usize, a: &CustomAction, t: &Theme, window: &mut Window, cx: &mut Context<Self>) -> Rows {
        use TaskGroup::Actions as G;
        let key = |k: &str| format!("act-{k}-{count}-{i}");
        let name = self.text(&key("name"), a.name.clone(), tr("Name"), G, move |c, v| at(i, |a| a.name = v)(c), window, cx);
        let program = self.text(&key("program"), a.program.clone(), tr("Program or full path"), G, move |c, v| at(i, |a| a.program = v)(c), window, cx);
        let args = List { write: |a| join_args(a), read: split_args, placeholder: "$input" };
        let args = self.list(&key("args"), &a.args, args, G, move |c, v| at(i, |a| a.args = v)(c), window, cx);
        let files = List { write: |e| e.join(", "), read: extensions, placeholder: "png, jpg" };
        let files = self.list(&key("files"), &a.extensions, files, G, move |c, v| at(i, |a| a.extensions = v)(c), window, cx);
        let output = a.output_extension.clone().unwrap_or_default();
        let output = self.text(&key("out"), output, "png", G, move |c, v| at(i, |a| a.output_extension = Some(v.trim().to_string()).filter(|v| !v.is_empty()))(c), window, cx);
        let missing = !a.program.trim().is_empty() && !program_found(&a.program);
        let target = self.target.clone();
        let browse = button(ElementId::Name(format!("ts-act-browse-{i}").into()), tr("Browse…"), ButtonKind::Normal, t).on_click(move |_, _, cx| {
            let target = target.clone();
            cx.spawn(async move |cx| {
                let r = cx.background_spawn(async { crate::ui::dialogs::open_file_dialog(tr("Choose a Program"), false, false, &[]) }).await;
                cx.update(|cx| match r {
                    Ok(f) => {
                        if let Some(p) = f.into_iter().next() {
                            target.edit(G, at(i, |a| a.program = p.display().to_string()), cx);
                        }
                    }
                    Err(e) => crate::pipeline::error(tr("File dialog failed"), &e, cx),
                });
            })
            .detach();
        });
        let wide = |field: gpui::Div| div().w(px(400.0)).max_w_full().child(field);
        Rows::default()
            .child(row(tr("Name"), None, wide(name), t))
            .child(row(tr("Program"), None, div().flex().items_center().gap_2().w(px(400.0)).max_w_full().child(div().flex_1().min_w_0().child(program)).child(browse), t))
            .when(missing, |d| d.child(div().pb_2().text_xs().text_color(t.danger).child(tr("This program was not found."))))
            .child(row(tr("Arguments"), Some(tr("$input is the file. Also $output, $dir, $name, $stem, $ext and $url. Put quotes around parts with spaces.")), wide(args), t))
            .child(row(tr("Only for These Files"), Some(tr("File types such as png, jpg; empty for all")), wide(files), t))
            .child(row(tr("Output File Type"), Some(tr("The type of the new file named by $output, if the program writes one")), wide(output), t))
    }
}

fn button_row(b: impl IntoElement) -> gpui::Div {
    div().flex().pt_1().child(b)
}

impl TaskWindow {
    /// The folders whose new files are uploaded. They are watched whatever hotkey is used, so
    /// only the defaults have this page.
    pub(super) fn watch_folders(&mut self, c: &Config, t: &Theme, window: &mut Window, cx: &mut Context<Self>) -> Vec<Rows> {
        let about = tr("New files appearing in these folders are uploaded automatically.");
        let mut d = card(Some(tr("Watch Folders")), t).child(block(format!("{about} {}", tr("Add Folder…")), div().pb_1().child(muted(about, t))));
        let label = |s: &'static str| div().flex_none().text_xs().text_color(t.text_muted).child(s);
        for (i, f) in c.watch_folders.iter().enumerate() {
            let path = f.path.display().to_string();
            let flip = |id: &str, on: bool, f: fn(&mut WatchFolder)| {
                switch(ElementId::Name(format!("ts-wf-{id}-{i}").into()), on, t).on_click(move |_, _, cx| {
                    watch_edit(cx, |c| {
                        if let Some(w) = c.watch_folders.get_mut(i) {
                            f(w);
                        }
                    })
                })
            };
            let line = div()
                .flex()
                .items_center()
                .gap_2()
                .py_1()
                .child(icon("folder", t.text_muted, 16.0))
                .child(div().flex_1().min_w_0().truncate().text_sm().child(path.clone()))
                .child(label(tr("Include Subfolders")))
                .child(flip("sub", f.recursive, |w| w.recursive = !w.recursive))
                // New files are moved there before they are uploaded.
                .child(label(tr("Move to Screenshots Folder")))
                .child(flip("move", f.move_to_screenshots_dir, |w| w.move_to_screenshots_dir = !w.move_to_screenshots_dir))
                .child(icon_button("trash", tr("Stop Watching"), t).id(ElementId::Name(format!("ts-wf-rm-{i}").into())).on_click(move |_, _, cx| {
                    watch_edit(cx, |c| {
                        if i < c.watch_folders.len() {
                            c.watch_folders.remove(i);
                        }
                    });
                }));
            let (typed, filter) = edited_text_field(ElementId::Name(format!("ts-wf-filter-{i}").into()), &f.filter, tr("All files, or *.png, *.jpg").into(), window, cx);
            if let Some(typed) = typed {
                if let Some(w) = AppState::get_mut(cx).config.watch_folders.get_mut(i) {
                    w.filter = typed;
                }
                crate::ui::main_window::save_soon(cx);
                crate::app::restart_watchers_soon(cx);
                notify_after_draw(cx);
            }
            let gone = f.workflow.as_ref().is_some_and(|n| !c.workflows.iter().any(|w| w.name == *n));
            let with = f.workflow.clone().filter(|_| !gone).unwrap_or_else(|| tr("Default Settings").into());
            let more = div()
                .flex()
                .items_center()
                .gap_2()
                .pb_2()
                .pl(px(24.0))
                .child(label(tr("Files")))
                .child(div().flex_1().min_w_0().child(filter))
                .child(label(tr("Upload With")))
                .child(self.pick(Pick::Watch(i), with, t, cx));
            d = d.child(block(path, div().flex().flex_col().child(line).child(more)));
        }
        vec![d.child(button_row(icon_text_button("ts-wf-add", "plus", tr("Add Folder…"), ButtonKind::Normal, t).on_click(|_, _, cx| {
            cx.spawn(async move |cx| {
                let r = cx.background_spawn(async { crate::ui::dialogs::open_file_dialog(tr("Watch Folder"), false, true, &[]) }).await;
                cx.update(|cx| match r {
                    Ok(dirs) if dirs.is_empty() => {}
                    Ok(dirs) => watch_edit(cx, |c| {
                        for path in dirs {
                            if !c.watch_folders.iter().any(|w| w.path == path) {
                                c.watch_folders.push(WatchFolder { path, filter: String::new(), recursive: false, move_to_screenshots_dir: false, workflow: None });
                            }
                        }
                    }),
                    Err(e) => crate::pipeline::error(tr("Cannot open the folder dialog"), &e, cx),
                });
            })
            .detach();
        })))]
    }
}

/// Change the watched folders and watch the new list.
pub(super) fn watch_edit(cx: &mut App, f: impl FnOnce(&mut Config)) {
    AppState::update_config(cx, f);
    crate::app::restart_watchers(cx);
    cx.refresh_windows();
}

/// File types typed as a list: `png, .jpg *.gif`.
fn extensions(s: &str) -> Vec<String> {
    s.split([',', ';', ' ']).map(|e| e.trim().trim_start_matches("*.").trim_start_matches('.').to_lowercase()).filter(|e| !e.is_empty()).collect()
}

/// Whether a custom action's program is there. Looked up once every few seconds: the page
/// is drawn often, and a name without a folder is searched for in `PATH`.
fn program_found(program: &str) -> bool {
    static CACHE: Mutex<Option<(String, Instant, bool)>> = Mutex::new(None);
    let mut c = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    match &*c {
        Some((p, at, found)) if p == program && at.elapsed() < Duration::from_secs(5) => *found,
        _ => {
            let found = captare_tools::actions::program_found(program);
            *c = Some((program.to_string(), Instant::now(), found));
            found
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_file_types_are_read_as_a_list() {
        assert_eq!(extensions("png, .JPG;*.gif  webp,"), ["png", "jpg", "gif", "webp"]);
        assert!(extensions(" , ").is_empty());
    }
}
