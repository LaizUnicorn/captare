//! Custom uploader settings: the `.sxcu` uploaders in the uploaders folder, with
//! import, an editor (a form or the JSON), a test upload, export, delete and "use as destination", plus
//! a step-by-step guide, a syntax reference and templates.

use std::sync::Arc;

use captare_upload::sxcu::{self, CustomUploader, Template};
use captare_upload::{UploadContext, UploadData, UploadResult};
use gpui_ce_elements::editable_text::{EditableTextState, StringStorage, text_area};

use super::custom_uploader_form::Draft;
use crate::i18n::n_;
use crate::ui::main_window::*;
use crate::ui::motion;

/// One file in the uploaders folder.
#[derive(Clone)]
pub(in crate::ui::main_window) struct CustomRow {
    path: PathBuf,
    uploader: Result<CustomUploader, String>,
}

/// The JSON editor: `path` is `None` for a new uploader. `generation` keys the text
/// state so every "Edit" starts from the file's current contents.
#[derive(Clone)]
struct Editing {
    path: Option<PathBuf>,
    initial: String,
    generation: u64,
    /// The form, instead of the JSON.
    draft: Option<Draft>,
}

#[derive(Clone)]
enum Status {
    Busy(String),
    Ok(String, Vec<(&'static str, String)>),
    Err(String),
}

#[derive(Default)]
pub(in crate::ui::main_window) struct CustomState {
    /// `None` until the folder has been read (it is read off the UI thread).
    rows: Option<Vec<CustomRow>>,
    loading: bool,
    editing: Option<Editing>,
    generation: u64,
    status: Option<Status>,
    /// "New from Template" chooser shown.
    templates_open: bool,
    /// Syntax reference expanded in the editor.
    syntax_open: bool,
    /// Debug hooks already applied once.
    #[cfg(debug_assertions)]
    hooks_done: bool,
}

impl CustomState {
    pub(super) fn draft_mut(&mut self) -> Option<&mut Draft> {
        self.editing.as_mut()?.draft.as_mut()
    }

    /// Re-read the folder next time the page is shown.
    pub(in crate::ui::main_window) fn invalidate(&mut self) {
        self.rows = None;
    }
}

fn dir() -> PathBuf {
    captare_core::paths::custom_uploaders_dir()
}

/// Reload the uploader registry after a change on disk, and repoint destinations that
/// used a renamed or deleted uploader.
pub(in crate::ui::main_window) fn reload_registry(renamed: Option<(String, Option<String>)>, cx: &mut App) {
    match &renamed {
        Some((old, Some(new))) if old != new => log::info!("custom uploader {old} is now {new}; the settings follow"),
        Some((old, None)) => log::info!("custom uploader {old} is gone; the settings that used it go back to the default"),
        _ => log::debug!("reloading the list of destinations"),
    }
    let registry = captare_upload::Registry::load(AppState::config(cx));
    AppState::get_mut(cx).registry = Arc::new(registry);
    if let Some((old, new)) = renamed.filter(|(o, n)| Some(o) != n.as_ref()) {
        let defaults = captare_core::TaskSettings::default();
        let fix = |dest: &mut String, fallback: &str| {
            if *dest == old {
                *dest = new.clone().unwrap_or_else(|| fallback.to_string());
            }
        };
        // Fallback lists and the archive's destinations follow a rename and drop a deleted uploader.
        let fix_list = |l: &mut Vec<String>| {
            match &new {
                Some(n) => l.iter_mut().filter(|d| **d == old).for_each(|d| *d = n.clone()),
                None => l.retain(|d| *d != old),
            }
            let mut seen = std::collections::HashSet::new();
            l.retain(|d| seen.insert(d.clone()));
        };
        AppState::update_config(cx, |c| {
            c.task.fallbacks.lists_mut().into_iter().for_each(fix_list);
            fix_list(&mut c.archive.destinations);
            // Backups follow a rename, and a deleted uploader clears the backup destination.
            if c.backup.destination.as_deref() == Some(old.as_str()) {
                c.backup.destination = new.clone();
            }
            for w in c.workflows.iter_mut() {
                if let Some(t) = &mut w.task {
                    t.fallbacks.lists_mut().into_iter().for_each(fix_list);
                }
            }
            fix(&mut c.share_service, &captare_core::Config::default().share_service);
            // A file type whose uploader is gone goes to the usual destination again.
            c.task.by_type.iter_mut().for_each(|r| fix(&mut r.destination, ""));
            fix(&mut c.task.image_destination, &defaults.image_destination);
            fix(&mut c.task.text_destination, &defaults.text_destination);
            fix(&mut c.task.file_destination, &defaults.file_destination);
            fix(&mut c.task.url_shortener, &defaults.url_shortener);
            for w in c.workflows.iter_mut() {
                if let Some(t) = &mut w.task {
                    t.by_type.iter_mut().for_each(|r| fix(&mut r.destination, ""));
                    fix(&mut t.image_destination, &defaults.image_destination);
                    fix(&mut t.text_destination, &defaults.text_destination);
                    fix(&mut t.file_destination, &defaults.file_destination);
                    fix(&mut t.url_shortener, &defaults.url_shortener);
                }
            }
        });
    }
}

/// What a test upload sends for each kind of uploader.
fn test_data(u: &CustomUploader) -> anyhow::Result<UploadData> {
    let kinds = u.destination_kinds();
    if kinds.contains(&DataKind::Image) || kinds.contains(&DataKind::File) {
        let png = captare_image::encode::encode_png(&crate::icon::draw(64, false))?;
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let path = captare_core::paths::runtime_dir().join(format!("captare-uploader-test-{}-{n}.png", std::process::id()));
        captare_core::fsutil::ensure_private_dir(path.parent().unwrap_or(std::path::Path::new("/tmp")))?;
        captare_core::fsutil::atomic_write(&path, &png, 0o600)?;
        Ok(UploadData::File { path, name: "captare-test.png".into(), mime: "image/png".into() })
    } else if kinds.contains(&DataKind::Text) {
        Ok(UploadData::Text { text: "Captare custom uploader test".into(), name: "captare-test.txt".into() })
    } else {
        Ok(UploadData::Url("https://example.com/".into()))
    }
}

/// Tooltip showing a long text in full (wrapped, width-capped).
fn full_text_tooltip(text: String) -> impl Fn(&mut Window, &mut App) -> gpui::AnyView + 'static {
    move |_, cx| cx.new(|_| FullText(text.clone())).into()
}

struct FullText(String);

impl Render for FullText {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = Theme::get(cx);
        div().max_w(px(520.0)).px_2().py_1().rounded_md().bg(t.bg_alt).border_1().border_color(t.border).text_color(t.text).text_xs().shadow_md().child(self.0.clone())
    }
}

/// Status rows for spots that behave differently in ShareX (see [`sxcu::sharex_issues`]).
fn sharex_notes(u: &CustomUploader) -> Vec<(&'static str, String)> {
    sxcu::sharex_issues(u)
        .into_iter()
        .take(5)
        .map(|(field, snippet)| (n_("ShareX"), trf!("{field}: \"{snippet}\" works in Captare but not in ShareX. Put a backslash before a literal brace, pipe or backslash.", field, snippet)))
        .collect()
}

fn summarize(r: &UploadResult) -> Vec<(&'static str, String)> {
    let mut v = Vec::new();
    for (label, val) in [(n_("URL"), &r.url), (n_("Short URL"), &r.short_url), (n_("Thumbnail URL"), &r.thumbnail_url), (n_("Deletion URL"), &r.deletion_url)] {
        if let Some(s) = val.as_ref().filter(|s| !s.is_empty()) {
            v.push((label, s.clone()));
        }
    }
    if !r.response.trim().is_empty() {
        let resp: String = r.response.trim().chars().take(600).collect();
        v.push((n_("Response"), resp));
    }
    v
}

/// `sxcu::import_files`, with each failure in the log (the error returned is only to be shown:
/// it can quote the file).
pub(super) fn import_files(files: &[PathBuf]) -> (usize, Option<anyhow::Error>) {
    let mut failed = Vec::new();
    for p in files {
        if let Err(e) = sxcu::import_into(p, &dir()) {
            log::error!("cannot import the custom uploader {}: {}", p.display(), sxcu::without_quotes(&e));
            failed.push(format!("{}: {e:#}", p.display()));
        }
    }
    (files.len() - failed.len(), (!failed.is_empty()).then(|| anyhow::anyhow!(failed.join("\n"))))
}

impl MainWindow {
    fn load_custom(&mut self, cx: &mut Context<Self>) {
        if self.custom.loading {
            return;
        }
        self.custom.loading = true;
        cx.spawn(async move |this, cx| {
            let rows = cx
                .background_spawn(async move {
                    sxcu::list_dir(&dir()).into_iter().map(|f| CustomRow { path: f.path, uploader: f.uploader.map_err(|e| format!("{e:#}")) }).collect::<Vec<_>>()
                })
                .await;
            let _ = this.update(cx, |mw, cx| {
                mw.custom.rows = Some(rows);
                mw.custom.loading = false;
                #[cfg(debug_assertions)]
                mw.custom_debug_hooks(cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// `CAPTARE_TEST_CUSTOM_UPLOADER`: `test[:N]` / `edit[:N]` the N-th valid uploader,
    /// `new:T` (template T), `templates`, `syntax` (editor with the syntax reference) or
    /// `prompt-input` / `prompt-select` / `prompt-output` (interactive function dialogs).
    #[cfg(debug_assertions)]
    fn custom_debug_hooks(&mut self, cx: &mut Context<Self>) {
        if self.custom.hooks_done {
            return;
        }
        self.custom.hooks_done = true;
        let Some(hook) = crate::debug_hooks::value(crate::debug_hooks::CUSTOM_UPLOADER) else { return };
        let (hook, arg) = hook.split_once(':').map_or((hook.as_str(), ""), |(h, n)| (h, n));
        let nth: usize = arg.parse().unwrap_or(0);
        let valid = || self.custom.rows.iter().flatten().filter_map(|r| r.uploader.as_ref().ok().map(|u| (r.path.clone(), u.clone()))).nth(nth);
        match hook {
            "test" => {
                if let Some((_, u)) = valid() {
                    self.test_custom(u, cx);
                }
            }
            "edit" => {
                if let Some((path, u)) = valid() {
                    self.edit_custom(Some(path), sxcu::export(&u), cx);
                }
            }
            "new" => {
                let t = Template::ALL.get(nth).copied().unwrap_or(Template::MultipartImage);
                self.edit_custom(None, sxcu::export(&t.build("My uploader")), cx);
            }
            "templates" => self.custom.templates_open = true,
            "syntax" => {
                self.custom.syntax_open = true;
                if self.custom.editing.is_none() {
                    self.edit_custom(None, sxcu::template("My uploader"), cx);
                }
            }
            h if h.starts_with("prompt-") => crate::ui::uploader_prompt::open_test_dialog(&h["prompt-".len()..], cx),
            _ => {}
        }
    }

    fn edit_custom(&mut self, path: Option<PathBuf>, initial: String, cx: &mut Context<Self>) {
        self.custom.generation += 1;
        // A file with a mistake in it can only be shown as it is.
        let draft = sxcu::parse(&initial).ok().map(Draft::new);
        self.custom.editing = Some(Editing { path, initial, generation: self.custom.generation, draft });
        self.custom.status = None;
        cx.notify();
    }

    /// Between the form and the JSON (`json`: as it is now); what was changed goes along.
    fn switch_editor(&mut self, form: bool, json: &str, cx: &mut Context<Self>) {
        let Some(ed) = self.custom.editing.as_mut().filter(|e| e.draft.is_some() != form) else { return };
        if form {
            match sxcu::parse(json) {
                Ok(u) => ed.draft = Some(Draft::new(u)),
                Err(e) => {
                    self.custom.status = Some(Status::Err(format!("{e:#}")));
                    return cx.notify();
                }
            }
        } else if let Some(d) = ed.draft.take() {
            ed.initial = sxcu::export(&d.uploader());
        }
        // New fields, which start from what is there now.
        self.custom.generation += 1;
        ed.generation = self.custom.generation;
        self.custom.status = None;
        cx.notify();
    }

    fn save_custom(&mut self, json: String, cx: &mut Context<Self>) {
        let Some(ed) = self.custom.editing.clone() else {
            return;
        };
        let old_id = ed.path.as_ref().and_then(|p| self.custom.rows.as_ref()?.iter().find(|r| &r.path == p)?.uploader.as_ref().ok().map(|u| u.id()));
        cx.spawn(async move |this, cx| {
            let prev = ed.path.clone();
            let r = cx.background_spawn(async move { sxcu::save_json(&json, &dir(), prev.as_deref()) }).await;
            let _ = this.update(cx, |mw, cx| {
                match r {
                    Ok((u, path)) => {
                        log::info!("custom uploader saved to {}", path.display());
                        reload_registry(old_id.map(|o| (o, Some(u.id()))), cx);
                        mw.custom.editing = None;
                        mw.custom.status = Some(Status::Ok(trf!("Saved {name} to {path}", name = u.name, path = path.display()), sharex_notes(&u)));
                        mw.custom.invalidate();
                    }
                    Err(e) => {
                        crate::trail::error("custom uploader not saved", &sxcu::without_quotes(&e));
                        mw.custom.status = Some(Status::Err(trf!("Not saved: {error}", error = format!("{e:#}"))))
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn test_custom(&mut self, u: CustomUploader, cx: &mut Context<Self>) {
        let id = u.id();
        self.custom.status = Some(Status::Busy(trf!("Testing {name}…", name = u.name)));
        cx.notify();
        let (options, secrets, settings) = {
            let st = AppState::get(cx);
            (st.config.uploader_options(&id), st.secrets.clone(), st.config.upload.clone())
        };
        let task = crate::trail::Task::start();
        log::info!("{task}test of the custom uploader {id}");
        cx.spawn(async move |this, cx| {
            let name = u.name.clone();
            let interactor = crate::ui::uploader_prompt::Interactor::new(cx);
            let r = cx
                .background_spawn(task.follow(async move {
                    let data = test_data(&u)?;
                    // Test the uploader as written, even before it is saved or registered.
                    let registry = captare_upload::Registry::new(vec![u]);
                    let cancel = std::sync::atomic::AtomicBool::new(false);
                    let progress = |_: u64, _: u64| {};
                    let interact = |i: captare_upload::syntax::Interaction| interactor.ask(i);
                    let ctx = UploadContext { options: &options, secrets: &secrets, settings: &settings, progress: &progress, cancel: &cancel, interact: Some(&interact) };
                    let r = crate::headless::logged(&id, &crate::headless::describe(&data), || captare_upload::upload(&registry, &id, &ctx, &data));
                    if let UploadData::File { path, .. } = &data {
                        let _ = std::fs::remove_file(path);
                    }
                    r
                }))
                .await;
            if let Err(e) = &r {
                task.run(|| crate::trail::error("test upload failed", e));
            }
            let _ = this.update(cx, |mw, cx| {
                mw.custom.status = Some(match r {
                    Ok(r) => Status::Ok(trf!("{name}: test upload succeeded", name), summarize(&r)),
                    Err(e) => Status::Err(trf!("{name}: test upload failed: {error}", name, error = format!("{e:#}"))),
                });
                cx.notify();
            });
        })
        .detach();
    }

    fn delete_custom(&mut self, row: CustomRow, cx: &mut Context<Self>) {
        let name = row.uploader.as_ref().map(|u| u.name.clone()).unwrap_or_else(|_| row.path.file_name().unwrap_or_default().to_string_lossy().into_owned());
        let rx = crate::ui::confirm::open(
            crate::ui::confirm::Confirm {
                title: tr("Delete Custom Uploader").into(),
                heading: trf!("Delete \"{name}\"?", name),
                warning: Vec::new(),
                message: tr("The .sxcu file is removed from the uploaders folder.").into(),
                details: vec![row.path.display().to_string()],
                changes: Vec::new(),
                confirm: tr("Delete").into(),
                cancel: tr("Cancel").into(),
                danger: true,
                checkbox: None,
                type_to_confirm: None,
            },
            cx,
        );
        cx.spawn(async move |this, cx| {
            if !rx.await.is_ok_and(|a| a.confirmed) {
                return;
            }
            let path = row.path.clone();
            let r = cx.background_spawn(async move { std::fs::remove_file(&path) }).await;
            let _ = this.update(cx, |mw, cx| {
                match r {
                    Ok(()) => {
                        reload_registry(row.uploader.as_ref().ok().map(|u| (u.id(), None)), cx);
                        if mw.custom.editing.as_ref().is_some_and(|e| e.path.as_ref() == Some(&row.path)) {
                            mw.custom.editing = None;
                        }
                        mw.custom.status = Some(Status::Ok(trf!("Deleted {name}", name), vec![]));
                        mw.custom.invalidate();
                    }
                    Err(e) => {
                        crate::trail::error("cannot delete the custom uploader", &e);
                        mw.custom.status = Some(Status::Err(trf!("Cannot delete {path}: {error}", path = row.path.display(), error = e)))
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn import_custom(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let r = cx
                .background_spawn(async {
                    let files = crate::ui::dialogs::open_file_dialog(tr("Import Custom Uploader"), true, false, &[(tr("ShareX Custom Uploader"), &["sxcu", "json"])])?;
                    anyhow::Ok(import_files(&files))
                })
                .await;
            let (n, failed) = r.unwrap_or_else(|e| {
                crate::trail::error("file dialog failed", &e);
                (0, Some(e))
            });
            let _ = this.update(cx, |mw, cx| {
                let imported = trn!("Imported {n} custom uploader", "Imported {n} custom uploaders", n);
                if n > 0 {
                    log::info!("imported {n} custom uploader(s)");
                    reload_registry(None, cx);
                    mw.custom.invalidate();
                }
                if let Some(e) = failed {
                    let e = trf!("Import failed: {error}", error = format!("{e:#}"));
                    mw.custom.status = Some(Status::Err(if n > 0 { format!("{imported}\n{e}") } else { e }));
                } else if n > 0 {
                    mw.custom.status = Some(Status::Ok(imported, vec![]));
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn export_custom(&mut self, u: CustomUploader, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let suggested = format!("{}.sxcu", captare_core::fsutil::sanitize_file_name(&u.name));
            let json = sxcu::export(&u);
            let r = cx
                .background_spawn(async move {
                    match crate::ui::dialogs::save_file_dialog(tr("Export Custom Uploader"), &suggested, &[(tr("ShareX Custom Uploader"), &["sxcu"])])? {
                        Some(p) => captare_core::fsutil::atomic_write(&p, json.as_bytes(), 0o600).map(|_| Some(p)).map_err(anyhow::Error::from),
                        None => Ok(None),
                    }
                })
                .await;
            let _ = this.update(cx, |mw, cx| {
                match r {
                    Ok(Some(p)) => mw.custom.status = Some(Status::Ok(trf!("Exported to {path}", path = p.display()), vec![])),
                    Ok(None) => {}
                    Err(e) => {
                        crate::trail::error("cannot export the custom uploader", &e);
                        mw.custom.status = Some(Status::Err(trf!("Export failed: {error}", error = format!("{e:#}"))))
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(in crate::ui::main_window) fn page_custom_uploaders(&mut self, t: &Theme, window: &mut Window, cx: &mut Context<Self>) -> gpui::Div {
        if self.custom.rows.is_none() {
            self.load_custom(cx);
        }
        let (cur_img, cur_txt, cur_file, cur_url) = {
            let c = &AppState::config(cx).task;
            (c.image_destination.clone(), c.text_destination.clone(), c.file_destination.clone(), c.url_shortener.clone())
        };
        let templates_fold = motion::fold("cu-templates-fold", self.custom.templates_open, window, cx);
        let toolbar = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .child(icon_text_button("cu-new", "plus", tr("New"), ButtonKind::Primary, t).on_click(cx.listener(|mw, _, _, cx| {
                let n = mw.custom.rows.as_ref().map_or(0, |r| r.len()) + 1;
                mw.edit_custom(None, sxcu::template(&trf!("My uploader {n}", n)), cx);
            })))
            .child(
                icon_text_button("cu-templates", "file", tr("New from Template"), if self.custom.templates_open { ButtonKind::Primary } else { ButtonKind::Normal }, t)
                    .child(motion::fold_arrow("chevron-down", 1.0, templates_fold.progress, if self.custom.templates_open { t.accent_text } else { t.text_muted }, 14.0))
                    .on_click(cx.listener(|mw, _, _, cx| {
                        mw.custom.templates_open = !mw.custom.templates_open;
                        cx.notify();
                    })),
            )
            .child(icon_text_button("cu-import", "upload", tr("Import .sxcu…"), ButtonKind::Normal, t).on_click(cx.listener(|mw, _, _, cx| mw.import_custom(cx))))
            .child(icon_text_button("cu-folder", "folder", tr("Uploaders Folder"), ButtonKind::Ghost, t).on_click(|_, _, cx| {
                let d = dir();
                crate::trail::failed("cannot create the uploaders folder", captare_core::fsutil::ensure_private_dir(&d).map_err(Into::into));
                AppState::get(cx).commands.send(Command::OpenPath { path: d });
            }))
            .child(icon_text_button("cu-reload", "rotate-right", tr("Reload"), ButtonKind::Ghost, t).on_click(cx.listener(|mw, _, _, cx| {
                reload_registry(None, cx);
                mw.custom.invalidate();
                cx.notify();
            })));

        let mut list = div().flex().flex_col().gap_1();
        match &self.custom.rows {
            None => list = list.child(muted(tr("Loading…"), t)),
            Some(rows) if rows.is_empty() => {
                list = list.child(muted(tr("No custom uploaders yet. Import a ShareX .sxcu file or create a new one."), t));
            }
            Some(rows) => {
                for (i, row) in rows.iter().enumerate() {
                    let editing = self.custom.editing.as_ref().is_some_and(|e| e.path.as_ref() == Some(&row.path));
                    let mut line = div().flex().flex_col().gap_1().p_3().rounded(px(t.radius)).border_1().border_color(if editing { t.accent } else { t.border });
                    match &row.uploader {
                        Ok(u) => {
                            let id = u.id();
                            let kinds: Vec<&str> = u
                                .destination_kinds()
                                .iter()
                                .map(|k| match k {
                                    DataKind::Image => tr("Image"),
                                    DataKind::Text => tr("Text"),
                                    DataKind::File => tr("File"),
                                    DataKind::Url => tr("URL shortener"),
                                })
                                .collect();
                            let in_use = [&cur_img, &cur_txt, &cur_file, &cur_url].iter().any(|d| **d == id);
                            let (u_edit, u_test, u_exp, u_use) = (u.clone(), u.clone(), u.clone(), u.clone());
                            let path = row.path.clone();
                            let row_del = row.clone();
                            line = line
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_2()
                                        .child(div().flex_1().min_w_0().truncate().text_sm().font_weight(gpui::FontWeight::SEMIBOLD).child(u.name.clone()))
                                        .when(in_use, |d| d.child(badge(tr("In use"), t.success)))
                                        .child(badge(kinds.join(" · "), t.accent)),
                                )
                                .child({
                                    // Long request URLs are cut to one line; the tooltip shows all of it.
                                    let line = format!("{} {}", u.method(), u.request_url);
                                    div()
                                        .id(ElementId::Name(format!("cu-url-{i}").into()))
                                        .min_w_0()
                                        .text_xs()
                                        .text_color(t.text_muted)
                                        .truncate()
                                        .tooltip(full_text_tooltip(line.clone()))
                                        .child(line)
                                })
                                .child(
                                    div()
                                        .flex()
                                        .flex_wrap()
                                        .gap_1()
                                        .pt_1()
                                        .child(button(ElementId::Name(format!("cu-edit-{i}").into()), tr("Edit"), ButtonKind::Normal, t).on_click(cx.listener(move |mw, _, _, cx| {
                                            mw.edit_custom(Some(path.clone()), sxcu::export(&u_edit), cx);
                                        })))
                                        .child(
                                            button(ElementId::Name(format!("cu-test-{i}").into()), tr("Test"), ButtonKind::Normal, t)
                                                .on_click(cx.listener(move |mw, _, _, cx| mw.test_custom(u_test.clone(), cx))),
                                        )
                                        .child(button(ElementId::Name(format!("cu-use-{i}").into()), tr("Use as Destination"), ButtonKind::Normal, t).on_click(cx.listener(
                                            move |mw, _, _, cx| {
                                                let id = u_use.id();
                                                let kinds = u_use.destination_kinds();
                                                AppState::update_config(cx, |c| {
                                                    for k in &kinds {
                                                        match k {
                                                            DataKind::Image => c.task.image_destination = id.clone(),
                                                            DataKind::Text => c.task.text_destination = id.clone(),
                                                            DataKind::File => c.task.file_destination = id.clone(),
                                                            DataKind::Url => c.task.url_shortener = id.clone(),
                                                        }
                                                    }
                                                });
                                                mw.custom.status = Some(Status::Ok(trf!("{name} is now the default destination for its upload types", name = u_use.name), vec![]));
                                                cx.notify();
                                            },
                                        )))
                                        .child(
                                            button(ElementId::Name(format!("cu-export-{i}").into()), tr("Export…"), ButtonKind::Ghost, t)
                                                .on_click(cx.listener(move |mw, _, _, cx| mw.export_custom(u_exp.clone(), cx))),
                                        )
                                        .child(
                                            button(ElementId::Name(format!("cu-del-{i}").into()), tr("Delete"), ButtonKind::Ghost, t)
                                                .on_click(cx.listener(move |mw, _, _, cx| mw.delete_custom(row_del.clone(), cx))),
                                        ),
                                );
                        }
                        Err(e) => {
                            let path = row.path.clone();
                            let row_del = row.clone();
                            line = line
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_2()
                                        .child(div().flex_1().min_w_0().truncate().text_sm().child(row.path.file_name().unwrap_or_default().to_string_lossy().into_owned()))
                                        .child(badge(tr("Invalid"), t.danger)),
                                )
                                .child(div().min_w_0().text_xs().text_color(t.danger).child(soft_wrap(e)))
                                .child(
                                    div()
                                        .flex()
                                        .gap_1()
                                        .pt_1()
                                        .child(button(ElementId::Name(format!("cu-fix-{i}").into()), tr("Edit"), ButtonKind::Normal, t).on_click(cx.listener(move |mw, _, _, cx| {
                                            match std::fs::read_to_string(&path) {
                                                Ok(text) => mw.edit_custom(Some(path.clone()), text, cx),
                                                Err(e) => {
                                                    log::error!("cannot read {}: {e}", path.display());
                                                    mw.custom.status = Some(Status::Err(trf!("Cannot open {name}: {error}", name = path.display(), error = e)));
                                                    cx.notify();
                                                }
                                            }
                                        })))
                                        .child(
                                            button(ElementId::Name(format!("cu-del-{i}").into()), tr("Delete"), ButtonKind::Ghost, t)
                                                .on_click(cx.listener(move |mw, _, _, cx| mw.delete_custom(row_del.clone(), cx))),
                                        ),
                                );
                        }
                    }
                    list = list.child(line);
                }
            }
        }

        let status = self.custom.status.clone().map(|s| {
            let (color, title, rows) = match s {
                Status::Busy(m) => (t.text_muted, m, vec![]),
                Status::Ok(m, rows) => (t.success, m, rows),
                Status::Err(m) => (t.danger, m, vec![]),
            };
            let mut c = card(None, t).child(div().min_w_0().text_sm().text_color(color).child(soft_wrap(&title)));
            for (i, (label, val)) in rows.into_iter().enumerate() {
                // URLs wrap inside the card; the raw response scrolls in a capped box.
                // gpui only wraps at word boundaries, so long URL tokens get soft breaks.
                let value = div().flex_1().min_w_0().font_family(crate::theme::mono_font()).child(soft_wrap(&val));
                let value = if label == "Response" || label == "ShareX" {
                    value.id(ElementId::Name(format!("cu-status-{i}").into())).max_h(px(160.0)).map(|d| crate::ui::scroll::scrolls(("cu-status", i), d)).into_any_element()
                } else {
                    value.into_any_element()
                };
                c = c.child(div().flex().min_w_0().gap_2().text_xs().child(div().w(px(96.0)).flex_none().text_color(t.text_muted).child(tr(label))).child(value));
            }
            c
        });

        let editor = self.custom.editing.clone().map(|ed| {
            let key = ElementId::Name(format!("cu-json-{}", ed.generation).into());
            let init = ed.initial.clone();
            let state = EditableTextState::use_keyed_init(key, window, cx, move |_, _| StringStorage::from(init));
            let s_insert = ed.draft.is_none().then(|| state.clone());
            // What is in the editor now (read live from `mw.custom.editing` so recent form
            // edits made after render aren't lost).
            let now = {
                let state = state.clone();
                move |mw: &MainWindow, cx: &App| {
                    mw.custom
                        .editing
                        .as_ref()
                        .and_then(|e| e.draft.as_ref())
                        .map_or_else(|| state.read(cx).as_str().to_string(), |d| sxcu::export(&d.uploader()))
                }
            };
            let (now_save, now_test) = (now.clone(), now.clone());
            let syntax_open = self.custom.syntax_open;
            let syntax_fold = motion::fold("cu-syntax-fold", syntax_open, window, cx);
            let me = cx.entity();
            let modes = segmented("cu-mode", &[(true, tr("Form")), (false, tr("JSON"))], &ed.draft.is_some(), move |form, cx| {
                me.update(cx, |mw, cx| {
                    let json = now(mw, cx);
                    mw.switch_editor(form, &json, cx);
                });
            }, t);
            let fields = if ed.draft.is_some() {
                self.uploader_form(ed.generation, t, window, cx)
            } else {
                    // The frame carries border and padding; the text area inside clips and
                    // scrolls, so long unbroken values (tokens, URLs) stop at the padding
                    // instead of running into the border.
                    div()
                        .h(px(380.0))
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .p_3()
                        .rounded(px(t.radius))
                        .border_1()
                        .border_color(t.border)
                        .bg(t.surface)
                        .child(
                            text_area("cu-json")
                                .state(state.downgrade())
                                .caret_color(hsla(t.accent))
                                .w_full()
                                .min_w_0()
                                .flex_1()
                                .whitespace_normal()
                                .overflow_scroll()
                                .text_xs()
                                .text_color(t.text)
                                .font_family(crate::theme::mono_font()),
                        )
            };
            card(Some(if ed.path.is_some() { tr("Edit Custom Uploader") } else { tr("New Custom Uploader") }), t)
                .child(muted(tr("The file is ShareX's .sxcu format: what you save here also works in ShareX, and ShareX files work here."), t))
                .child(div().flex().pb_1().child(modes))
                .child(fields)
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .pt_2()
                        .flex_wrap()
                        .child(button("cu-save", tr("Save"), ButtonKind::Primary, t).on_click(cx.listener(move |mw, _, _, cx| {
                            let json = now_save(mw, cx);
                            mw.save_custom(json, cx);
                        })))
                        .child(button("cu-test-draft", tr("Test"), ButtonKind::Normal, t).on_click(cx.listener(move |mw, _, _, cx| match sxcu::parse(&now_test(mw, cx)) {
                            Ok(u) => mw.test_custom(u, cx),
                            Err(e) => {
                                crate::trail::error("custom uploader not tested", &sxcu::without_quotes(&e));
                                mw.custom.status = Some(Status::Err(format!("{e:#}")));
                                cx.notify();
                            }
                        })))
                        .child(button("cu-cancel", tr("Cancel"), ButtonKind::Ghost, t).on_click(cx.listener(|mw, _, _, cx| {
                            mw.custom.editing = None;
                            cx.notify();
                        })))
                        .child(div().flex_1())
                        .child(
                            icon_text_button("cu-syntax", "info", tr("Syntax Help"), if syntax_open { ButtonKind::Primary } else { ButtonKind::Ghost }, t)
                                .child(motion::fold_arrow("chevron-down", 1.0, syntax_fold.progress, if syntax_open { t.accent_text } else { t.text_muted }, 14.0))
                                .on_click(cx.listener(|mw, _, _, cx| {
                                    mw.custom.syntax_open = !mw.custom.syntax_open;
                                    cx.notify();
                                })),
                        ),
                )
                .when(syntax_fold.visible(), |c| c.child(syntax_fold.wrap(4.0, syntax_help(s_insert, t, cx))))
        });

        let empty = self.custom.rows.as_ref().is_some_and(|r| r.is_empty());
        let guide_open = AppState::config(cx).upload.custom_uploader_guide.unwrap_or(empty);
        let templates = templates_fold.visible().then(|| templates_fold.wrap(12.0, self.template_chooser(t, cx)));
        let guide = self.custom.rows.is_some().then(|| self.guide_card(guide_open, t, window, cx));

        div()
            .flex()
            .flex_col()
            .gap_3()
            .when_some(crate::debug_hooks::parse::<f32>(crate::debug_hooks::PAGE_OFFSET), |d, y| d.mt(px(-y)))
            .child(heading(tr("Custom Uploaders"), t))
            .child(muted(soft_wrap(&trf!("ShareX custom uploaders (.sxcu) stored in {path}. \"Test\" uploads a small sample image, text or URL to the uploader's server.", path = dir().display())), t))
            .child(toolbar)
            .children(templates)
            .children(status)
            .children(guide)
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_3()
                    .items_start()
                    .child(div().flex_1().min_w(px(300.0)).max_w(px(460.0)).child(card(None, t).child(list)))
                    .child(div().flex_1().min_w(px(340.0)).children(editor)),
            )
    }

    /// "New from Template": one button per [`Template`], each filling the editor.
    fn template_chooser(&self, t: &Theme, cx: &mut Context<Self>) -> gpui::Div {
        let mut grid = div().flex().flex_wrap().gap_2();
        for (i, tpl) in Template::ALL.into_iter().enumerate() {
            let (title, desc) = template_text(tpl);
            let hover = t.surface_hover;
            grid = grid.child(
                div()
                    .id(ElementId::Name(format!("cu-tpl-{i}").into()))
                    .flex_1()
                    .min_w(px(200.0))
                    .max_w(px(320.0))
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .p_3()
                    .rounded(px(t.radius))
                    .border_1()
                    .border_color(t.border)
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover))
                    .child(div().min_w_0().text_sm().font_weight(gpui::FontWeight::SEMIBOLD).child(title))
                    .child(div().min_w_0().text_xs().text_color(t.text_muted).child(desc))
                    .on_click(cx.listener(move |mw, _, _, cx| {
                        mw.custom.templates_open = false;
                        let n = mw.custom.rows.as_ref().map_or(0, |r| r.len()) + 1;
                        mw.edit_custom(None, sxcu::export(&tpl.build(&trf!("My uploader {n}", n))), cx);
                    })),
            );
        }
        card(Some(tr("New from Template")), t).child(muted(tr("Start from a common kind of API, then replace the example address, key and fields with your service's."), t)).child(div().pt_1().child(grid))
    }

    /// The collapsible "How to Add a Custom Uploader" guide.
    fn guide_card(&self, open: bool, t: &Theme, window: &mut Window, cx: &mut Context<Self>) -> gpui::Div {
        let fold = motion::fold("cu-guide-fold", open, window, cx);
        let header = div()
            .id("cu-guide-toggle")
            .flex()
            .items_center()
            .gap_2()
            .cursor_pointer()
            .child(icon("info", t.accent, 16.0))
            .child(div().flex_1().min_w_0().text_sm().font_weight(gpui::FontWeight::SEMIBOLD).child(tr("How to Add a Custom Uploader")))
            .child(motion::fold_arrow("chevron-down", 1.0, fold.progress, t.text_muted, 16.0))
            .on_click(cx.listener(move |_, _, _, cx| {
                AppState::update_config(cx, |c| c.upload.custom_uploader_guide = Some(!open));
                cx.notify();
            }));
        let outer = card(None, t).child(header);
        if !fold.visible() {
            return outer;
        }
        let step = |n: usize, title: &str| {
            div()
                .flex()
                .items_center()
                .gap_2()
                .pt_3()
                .child(div().flex_none().size(px(22.0)).flex().items_center().justify_center().rounded_full().bg(t.accent).text_color(t.accent_text).text_xs().child(n.to_string()))
                .child(div().min_w_0().text_sm().font_weight(gpui::FontWeight::SEMIBOLD).child(title.to_string()))
        };
        let para = |text: &str| div().min_w_0().text_sm().text_color(t.text_muted).pl(px(30.0)).child(soft_wrap(text));
        let bullet = |text: &str| div().flex().gap_2().min_w_0().pl(px(30.0)).text_sm().text_color(t.text_muted).child(div().flex_none().child("•")).child(div().flex_1().min_w_0().child(soft_wrap(text)));
        let code_chip = |s: &str| div().flex_none().px_1().rounded_sm().bg(t.bg_alt).text_color(t.text).font_family(crate::theme::mono_font()).text_xs().child(s.to_string());

        let mut c = div().flex().flex_col().gap_1().min_w_0().child(div().min_w_0().text_sm().text_color(t.text_muted).pt_1().child(tr(
            "A custom uploader tells Captare where to send a file and where to find the link in the service's answer. Captare uses ShareX's .sxcu format, so configs made for ShareX work here and the other way round.",
        )));

        c = c
            .child(step(1, tr("Gather the Service's Details")))
            .child(para(tr("Look in the service's API documentation (or its ShareX instructions) for:")))
            .child(bullet(tr("The upload address (API endpoint) and the HTTP method, usually POST.")))
            .child(bullet(tr("How the file is sent: as a form field (note the field name, such as file or image), as the raw request body, or inside JSON.")))
            .child(bullet(tr("How you sign in: usually an API key sent in a header (such as Authorization) or as a form field or query parameter.")))
            .child(bullet(tr("What the answer looks like (JSON, XML, plain text or a redirect) and where the link is in it.")));

        let fields: [(&str, &str); 13] = [
            ("Name", tr("Shown in lists and menus.")),
            ("DestinationType", tr("What it uploads: ImageUploader, TextUploader, FileUploader, URLShortener or URLSharingService. Combine several with commas.")),
            ("RequestMethod", tr("GET, POST, PUT, PATCH or DELETE.")),
            ("RequestURL", tr("The upload address.")),
            ("Parameters", tr("Added to the address as ?name=value.")),
            ("Headers", tr("Extra request headers, such as Authorization with your API key.")),
            ("Body", tr("How the data is sent: MultipartFormData (a form with the file), FormURLEncoded, JSON, XML, Binary (the raw file) or None.")),
            ("FileFormName", tr("With MultipartFormData: the form field that carries the file.")),
            ("Arguments", tr("Extra form fields sent with MultipartFormData or FormURLEncoded.")),
            ("Data", tr("With JSON or XML: the body text. {input} and {filename} are filled in.")),
            ("URL", tr("Where the link is in the answer, such as {json:data.link}. Leave it empty when the answer is just the link.")),
            ("ThumbnailURL · DeletionURL", tr("Optional thumbnail and deletion links, found the same way.")),
            ("ErrorMessage", tr("Where the error text is when an upload fails, such as {json:error.message}.")),
        ];
        let mut table = div().flex().flex_col().gap_1().pl(px(30.0)).pt_1();
        for (name, desc) in fields {
            table = table.child(div().flex().flex_wrap().gap_x_2().min_w_0().items_start().child(div().w(px(190.0)).flex_none().flex().child(code_chip(name))).child(div().flex_1().min_w(px(160.0)).text_sm().text_color(t.text_muted).child(soft_wrap(desc))));
        }
        c = c.child(step(2, tr("Fill In the Fields"))).child(para(tr("Use New or New from Template, then edit the JSON:"))).child(table);

        let example = GUIDE_EXAMPLE;
        let mut code = div().id("cu-guide-example").flex().flex_col().min_w_0().max_w_full().p_3().rounded(px(t.radius)).bg(t.bg_alt).border_1().border_color(t.border).overflow_x_scroll().font_family(crate::theme::mono_font()).text_xs().text_color(t.text);
        for line in example.lines() {
            code = code.child(div().whitespace_nowrap().child(if line.is_empty() { " ".to_string() } else { line.to_string() }));
        }
        c = c
            .child(step(3, tr("Example")))
            .child(para(tr("An image host that reads the file from a form field named image, needs an API key header, and answers with JSON such as:")))
            .child(div().pl(px(30.0)).min_w_0().child(div().id("cu-guide-response").min_w_0().p_2().rounded(px(t.radius)).bg(t.bg_alt).overflow_x_scroll().font_family(crate::theme::mono_font()).text_xs().whitespace_nowrap().child(GUIDE_RESPONSE)))
            .child(div().pl(px(30.0)).min_w_0().child(code))
            .child(bullet(tr("Headers sends your API key with every upload.")))
            .child(bullet(tr("FileFormName is the form field the service reads the file from.")))
            .child(bullet(tr("URL and DeletionURL pick the links out of the answer.")))
            .child(div().pl(px(30.0)).pt_1().flex().child(button("cu-guide-use", tr("Open Example in Editor"), ButtonKind::Normal, t).on_click(cx.listener(|mw, _, _, cx| {
                mw.edit_custom(None, GUIDE_EXAMPLE.to_string(), cx);
            }))));

        c = c
            .child(step(4, tr("Save and Test")))
            .child(para(tr("Click Save, then Test. Captare uploads a small sample and shows the links it found or the server's answer. HTTP 401 or 403 usually means a wrong API key, 404 a wrong address, and \"JSON path not found\" a path that does not match the answer shown.")))
            .child(step(5, tr("Use It")))
            .child(para(tr("Click Use as Destination, or choose the uploader in the Destinations menu. Workflows can use it too.")))
            .child(step(6, tr("Import and Export")))
            .child(para(tr("Import .sxcu… adds ready-made configs: many services offer a ShareX config on their website or in their API documentation. Export… writes a file that both ShareX and Captare can import.")))
            .child(step(7, tr("Keep Your Keys Private")))
            .child(para(tr("API keys and passwords are stored in the .sxcu file. Remove them before sharing an exported file, and import files only from sources you trust.")));
        outer.child(fold.wrap(4.0, c))
    }
}

/// The guide's worked example (an image host answering `{"data":{"link":…}}`).
const GUIDE_EXAMPLE: &str = r#"{
  "Version": "17.0.0",
  "Name": "My Image Host",
  "DestinationType": "ImageUploader, FileUploader",
  "RequestMethod": "POST",
  "RequestURL": "https://img.example.com/api/upload",
  "Headers": {
    "Authorization": "Bearer YOUR_API_KEY"
  },
  "Body": "MultipartFormData",
  "FileFormName": "image",
  "URL": "{json:data.link}",
  "DeletionURL": "https://img.example.com/delete/{json:data.deletehash}",
  "ErrorMessage": "{json:error.message}"
}"#;

const GUIDE_RESPONSE: &str = r#"{"data":{"link":"https://img.example.com/AbC123.png","deletehash":"x9Yz"}}"#;

/// Title and description of a template.
fn template_text(t: Template) -> (&'static str, &'static str) {
    match t {
        Template::MultipartImage => (tr("Image Upload with API Key"), tr("Multipart form upload with an API key header; the link comes from JSON.")),
        Template::JsonBody => (tr("JSON Body"), tr("Sends text inside a JSON document.")),
        Template::BinaryPut => (tr("Raw Binary PUT"), tr("Sends the file itself as the request body; the link comes from a header.")),
        Template::ShortenerGet => (tr("URL Shortener (GET)"), tr("Passes the long URL as a query parameter.")),
        Template::TextPaste => (tr("Text or Paste Upload"), tr("Sends text as a form field; the answer is the link.")),
    }
}

/// The syntax reference under the editor: click a function to insert it at the caret.
/// `state`: where a click puts it; without one it is copied.
fn syntax_help(state: Option<gpui::Entity<EditableTextState>>, t: &Theme, cx: &mut Context<MainWindow>) -> gpui::Div {
    let items: [(&str, &str); 14] = [
        ("{response}", tr("The whole answer.")),
        ("{responseurl}", tr("The final address, after redirects.")),
        ("{header:Location}", tr("A header of the answer.")),
        ("{json:data.link}", tr("A value from a JSON answer (JSONPath: files[0].url, items[?(@.type=='image')].url…).")),
        ("{xml:/rsp/url}", tr("A value from an XML answer (XPath).")),
        ("{regex:id=([A-Za-z0-9]+)|1}", tr("A regular expression match in the answer; the number or name picks the group.")),
        ("{filename}", tr("The uploaded file's name.")),
        ("{input}", tr("The text or URL being uploaded.")),
        ("{random:a|b}", tr("One of the values, picked at random.")),
        ("{select:a|b}", tr("Asks you to pick one of the values at each upload.")),
        ("{inputbox:Title|default}", tr("Asks you for a value at each upload.")),
        ("{outputbox:Title|{response}}", tr("Shows text in a window, such as the answer.")),
        ("{base64:user:password}", tr("Base64-encodes text, such as for Basic authentication.")),
        ("{json:{response}|data.link}", tr("Most functions also take an input first, so they can be nested.")),
    ];
    let mut list = div().flex().flex_col().gap_1();
    for (i, (token, desc)) in items.into_iter().enumerate() {
        let st = state.clone();
        let hover = t.surface_hover;
        list = list.child(
            div()
                .flex()
                .flex_wrap()
                .gap_x_2()
                .items_start()
                .min_w_0()
                .child(div().w(px(220.0)).max_w_full().flex_none().flex().child(
                    div()
                        .id(ElementId::Name(format!("cu-syn-{i}").into()))
                        .min_w_0()
                        .max_w_full()
                        .px_1()
                        .rounded_sm()
                        .bg(t.bg_alt)
                        .text_color(t.accent)
                        .font_family(crate::theme::mono_font())
                        .text_xs()
                        .truncate()
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover))
                        .tooltip(text_tooltip(if st.is_some() { tr("Insert at the cursor") } else { tr("Copy") }))
                        .child(token)
                        .on_click(cx.listener(move |_, _, window, cx| {
                            match &st {
                                Some(st) => st.update(cx, |s, cx| gpui::EntityInputHandler::replace_text_in_range(s, None, token, window, cx)),
                                None => cx.write_to_clipboard(gpui::ClipboardItem::new_string(token.to_string())),
                            }
                        })),
                ))
                .child(div().flex_1().min_w(px(160.0)).text_xs().text_color(t.text_muted).child(soft_wrap(desc))),
        );
    }
    let note = |token: &str, desc: &str| {
        div()
            .flex()
            .flex_wrap()
            .gap_x_2()
            .items_start()
            .min_w_0()
            .child(div().w(px(220.0)).max_w_full().flex_none().flex().child(div().min_w_0().px_1().rounded_sm().bg(t.bg_alt).font_family(crate::theme::mono_font()).text_xs().truncate().child(token.to_string())))
            .child(div().flex_1().min_w(px(160.0)).text_xs().text_color(t.text_muted).child(soft_wrap(desc)))
    };
    div()
        .flex()
        .flex_col()
        .gap_2()
        .pt_3()
        .min_w_0()
        .child(muted(tr("Use these in the address, parameters, headers, arguments and the URL fields. Click one to insert it at the cursor."), t))
        .child(list)
        .child(note("\\{  \\}  \\|  \\\\", tr("A backslash makes the next brace, pipe or backslash literal. In .sxcu JSON a backslash itself is written \\\\.")))
        .child(note("%y %mo %d %h %mi %s %rn %ra %guid", tr("Date, random and computer name tokens, filled in in parameters, headers, arguments and Data.")))
}

/// Import custom uploader files opened from outside (Explorer, `captare FILE.sxcu`), then
/// show them on the Custom Uploaders page. They are added, never made the destination.
pub fn import_paths(paths: Vec<PathBuf>, cx: &mut App) {
    cx.spawn(async move |cx| {
        let results = cx
            .background_spawn(async move { paths.into_iter().map(|f| sxcu::import_file(&f).map_err(|e| e.context(f.display().to_string()))).collect::<Vec<_>>() })
            .await;
        cx.update(|cx| {
            let n = results.iter().filter(|r| r.is_ok()).count();
            if n > 0 {
                reload_registry(None, cx);
                crate::pipeline::notify_text(tr("Custom uploaders"), trn!("Imported {n} custom uploader", "Imported {n} custom uploaders", n), cx);
            }
            for e in results.into_iter().filter_map(Result::err) {
                crate::pipeline::error(tr("Import failed"), &e, cx);
            }
            super::super::show(Some(crate::command::Page::CustomUploaders), cx);
        });
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn logged_errors_quote_nothing() {
        for json in [r#"{"Name":"x","Headers":"Bearer hunter2"}"#, r#"{"Name":"x","Headers":{"X: \"hunter2\"":"v"}}"#, r#"{"Name":"x","RequestMethod":"hunter2"}"#, r#"{"Name":"x","Body":"hunter2"}"#] {
            let e = sxcu::parse(json).unwrap_err();
            assert!(!sxcu::without_quotes(&e).to_lowercase().contains("hunter2"), "{}", sxcu::without_quotes(&e));
        }
    }
}
