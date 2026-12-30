//! Remote storage browser (ShareX "Remote storage browser"): browse, download, delete,
//! rename and upload files on configured destinations that support listing.

use gpui::Focusable;

use super::*;

/// Everything a background browse/upload job needs (cloned from the app state).
struct Job {
    registry: Arc<Registry>,
    id: String,
    options: toml::Table,
    secrets: Secrets,
    settings: UploadSettings,
    cancel: Arc<AtomicBool>,
    done: Arc<AtomicU64>,
    total: Arc<AtomicU64>,
}

impl Job {
    fn run<R>(&self, options: Option<&toml::Table>, f: impl FnOnce(&Registry, &UploadContext) -> R) -> R {
        let (done, total) = (self.done.clone(), self.total.clone());
        let progress = move |d: u64, t: u64| {
            done.store(d, Ordering::Relaxed);
            total.store(t, Ordering::Relaxed);
        };
        let ctx = UploadContext { options: options.unwrap_or(&self.options), secrets: &self.secrets, settings: &self.settings, progress: &progress, cancel: &self.cancel, interact: None };
        f(&self.registry, &ctx)
    }
}

/// Upload `files` one after the other; returns the last link and the problems of files
/// that are stored all the same. The clean copies among them are removed.
fn send_files(j: &Job, options: Option<&toml::Table>, files: &[(Prepared, String)]) -> anyhow::Result<(usize, Option<String>, Vec<String>)> {
    let (mut sent, mut link, mut problems, mut failed) = (0, None, Vec::new(), None);
    let mut send = |f: &Prepared, name: &str| -> anyhow::Result<()> {
        let name = name.to_string();
        let data = UploadData::File { path: f.path.clone(), name: name.clone(), mime: captare_upload::mime_for_path(&f.path).to_string() };
        let r = j.run(options, |reg, ctx| captare_upload::upload(reg, &j.id, ctx, &data))?;
        // Saved when the job ends, also when a later file fails.
        browse::queue_updated_secrets(r.updated_secrets);
        link = r.url.or(link.take());
        problems.extend(r.warning.map(|w| format!("{name}: {w}")));
        sent += 1;
        Ok(())
    };
    // One that fails doesn't keep the others from being sent.
    let mut errors = Vec::new();
    for (f, name) in files {
        if let Err(e) = send(f, name) {
            errors.push(format!("{}: {e:#}", f.original.file_name().unwrap_or_default().to_string_lossy()));
            let stopped = captare_upload::is_cancelled(&e);
            failed.get_or_insert(e);
            if stopped {
                break;
            }
        }
    }
    files.iter().for_each(|(f, _)| f.cleanup());
    problems.extend(errors);
    match failed {
        Some(e) if sent == 0 => Err(e),
        _ => Ok((sent, link, problems)),
    }
}

struct Browser {
    dests: Vec<(String, String)>,
    dest: Option<String>,
    /// Navigation stack below the root: (display name, path).
    crumbs: Vec<(String, String)>,
    entries: Vec<RemoteEntry>,
    selected: Option<usize>,
    confirm_delete: bool,
    naming: Option<Naming>,
    /// Open to choose the folder uploads go to, for the only destination in `dests`.
    picking: bool,
    busy: bool,
    status: String,
    error: bool,
    cancel: Arc<AtomicBool>,
    done: Arc<AtomicU64>,
    total: Arc<AtomicU64>,
}

/// A name being typed: for a new folder in the open one, or for `entry`.
struct Naming {
    entry: Option<RemoteEntry>,
    text: Entity<EditableTextState>,
}

pub fn open_remote_browser(cx: &mut App) {
    open(None, cx);
}

/// Choose the folder of the destination `id` that uploads go to.
pub fn pick_folder(id: String, cx: &mut App) {
    open(Some(id), cx);
}

fn open(pick: Option<String>, cx: &mut App) {
    let title = if pick.is_some() { tr("Choose Folder") } else { tr("Remote Storage Browser") };
    let opts = window_options(title, 860.0, 580.0, (520.0, 360.0), cx);
    let res = crate::ui::window::open(cx, opts, |_, cx| {
        cx.new(|cx| {
            let mut b = Browser {
                dests: vec![],
                dest: None,
                crumbs: vec![],
                entries: vec![],
                selected: None,
                confirm_delete: false,
                naming: None,
                picking: pick.is_some(),
                busy: false,
                status: String::new(),
                error: false,
                cancel: Arc::new(AtomicBool::new(false)),
                done: Arc::new(AtomicU64::new(0)),
                total: Arc::new(AtomicU64::new(0)),
            };
            b.load_destinations(cx);
            if let Some(id) = pick {
                b.dests.retain(|(d, _)| *d == id);
                b.dest = b.dests.first().map(|(d, _)| d.clone());
            }
            if b.dest.is_some() {
                b.refresh(cx);
            }
            b
        })
    });
    if let Err(e) = res {
        log::error!("cannot open remote storage browser: {e:#}");
    }
}

impl Browser {
    fn load_destinations(&mut self, cx: &mut Context<Self>) {
        let st = AppState::get(cx);
        self.dests = st
            .registry
            .all()
            .into_iter()
            .filter(|u| browse::supports_browse(&u.id()) && u.is_configured(&st.config.uploader_options(&u.id()), &st.secrets))
            .map(|u| (u.id(), u.name()))
            .collect();
        let preferred = [st.config.task.image_destination.clone(), st.config.task.file_destination.clone()];
        if self.dest.as_ref().is_none_or(|d| !self.dests.iter().any(|(id, _)| id == d)) {
            self.dest = preferred.iter().find(|p| self.dests.iter().any(|(id, _)| id == *p)).cloned().or_else(|| self.dests.first().map(|(id, _)| id.clone()));
        }
    }

    fn dir(&self) -> String {
        self.crumbs.last().map(|(_, p)| p.clone()).unwrap_or_default()
    }

    fn job_env(&mut self, cx: &App) -> Option<Job> {
        let id = self.dest.clone()?;
        let st = AppState::get(cx);
        self.cancel = Arc::new(AtomicBool::new(false));
        self.done.store(0, Ordering::Relaxed);
        self.total.store(0, Ordering::Relaxed);
        let mut options = st.config.uploader_options(&id);
        // Google Drive is shown from the folder that is set: all of it, to choose another.
        if self.picking && browse::folder_key(&id) == Some("folder_id") {
            options.remove("folder_id");
        }
        Some(Job {
            registry: st.registry.clone(),
            options,
            id,
            secrets: st.secrets.clone(),
            settings: st.config.upload.clone(),
            cancel: self.cancel.clone(),
            done: self.done.clone(),
            total: self.total.clone(),
        })
    }

    /// Run `work` on the background executor with a status line; `done` runs on success.
    fn job<T: Send + 'static>(
        &mut self,
        label: &str,
        cx: &mut Context<Self>,
        work: impl FnOnce(&Job) -> anyhow::Result<T> + Send + 'static,
        done: impl FnOnce(&mut Browser, T, &mut Context<Self>) + 'static,
    ) {
        self.job_async(label, cx, async move |env, cx| cx.background_spawn(async move { work(&env) }).await, done)
    }

    /// [`job`](Self::job) for work that also needs the app (a question to the user).
    fn job_async<T: 'static>(
        &mut self,
        label: &str,
        cx: &mut Context<Self>,
        work: impl AsyncFnOnce(Job, &mut gpui::AsyncApp) -> anyhow::Result<T> + 'static,
        done: impl FnOnce(&mut Browser, T, &mut Context<Self>) + 'static,
    ) {
        if self.busy {
            return;
        }
        let Some(env) = self.job_env(cx) else { return };
        self.busy = true;
        self.error = false;
        let label = label.to_string();
        self.status = label.clone();
        cx.notify();
        // Repaint while busy so the progress line moves.
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(250)).await;
                let busy = this.update(cx, |v, cx| {
                    cx.notify();
                    v.busy
                });
                if !matches!(busy, Ok(true)) {
                    break;
                }
            }
        })
        .detach();
        cx.spawn(async move |this, cx| {
            let (id, at) = (env.id.clone(), std::time::Instant::now());
            let r = work(env, cx).await;
            match &r {
                Ok(_) => log::debug!("remote files on {id}: \"{label}\" done in {} ms", crate::trail::ms(at)),
                Err(e) => crate::trail::error(&format!("remote files on {id}: \"{label}\" failed after {} ms", crate::trail::ms(at)), e),
            }
            let _ = this.update(cx, |v, cx| {
                save_secrets(browse::take_updated_secrets(), cx);
                v.busy = false;
                match r {
                    Ok(t) => {
                        v.status.clear();
                        done(v, t, cx)
                    }
                    Err(e) => {
                        v.error = true;
                        v.status = format!("{e:#}");
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        self.refresh_after(None, cx);
    }

    /// Load the folder again; `message` (what was just done) stays in the status line
    /// instead of the number of files.
    fn refresh_after(&mut self, message: Option<String>, cx: &mut Context<Self>) {
        let dir = self.dir();
        self.confirm_delete = false;
        self.naming = None;
        self.job(
            tr("Loading…"),
            cx,
            move |j| j.run(None, |r, ctx| browse::list(r, &j.id, ctx, &dir)),
            move |v, entries, _| {
                v.selected = None;
                let (dirs, files) = (entries.iter().filter(|e| e.is_dir).count(), entries.iter().filter(|e| !e.is_dir).count());
                v.status = message.unwrap_or_else(|| format!("{}, {}", trn!("{n} folder", "{n} folders", dirs), trn!("{n} file", "{n} files", files)));
                v.entries = entries;
            },
        );
    }

    fn select_dest(&mut self, id: String, cx: &mut Context<Self>) {
        if self.busy || self.dest.as_deref() == Some(&id) {
            return;
        }
        self.dest = Some(id);
        self.crumbs.clear();
        self.entries.clear();
        self.selected = None;
        self.refresh(cx);
    }

    fn enter(&mut self, idx: usize, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let Some(e) = self.entries.get(idx).cloned() else {
            return;
        };
        if e.is_dir {
            self.crumbs.push((e.name, e.path));
            self.entries.clear();
            self.refresh(cx);
        } else if e.public_url.is_some() {
            self.open_url(cx);
        }
    }

    fn go_to(&mut self, depth: usize, cx: &mut Context<Self>) {
        if self.busy || depth == self.crumbs.len() {
            return;
        }
        self.crumbs.truncate(depth);
        self.entries.clear();
        self.refresh(cx);
    }

    fn selected_entry(&self) -> Option<&RemoteEntry> {
        self.selected.and_then(|i| self.entries.get(i))
    }

    fn selected_url(&self) -> Option<String> {
        self.selected_entry().and_then(|e| e.public_url.clone())
    }

    fn open_url(&mut self, cx: &mut Context<Self>) {
        let Some(url) = self.selected_url() else {
            return;
        };
        cx.spawn(async move |_, cx| {
            if let Err(e) = cx.background_spawn(async move { captare_capture::portal::open_uri(&url) }).await {
                cx.update(|cx| crate::pipeline::error(tr("Cannot open the link"), &e, cx));
            }
        })
        .detach();
    }

    fn copy_url(&mut self, cx: &mut Context<Self>) {
        let Some(url) = self.selected_url() else {
            return;
        };
        cx.spawn(async move |this, cx| {
            let r = cx.background_spawn(async move { captare_capture::clipboard::set_text(url) }).await;
            if let Err(e) = &r {
                crate::trail::error("cannot copy the file's link", e);
            }
            let _ = this.update(cx, |v, cx| {
                v.error = r.is_err();
                v.status = match r {
                    Ok(()) => tr("URL copied to the clipboard").into(),
                    Err(e) => format!("{e:#}"),
                };
                cx.notify();
            });
        })
        .detach();
    }

    fn download(&mut self, cx: &mut Context<Self>) {
        let Some(e) = self.selected_entry().filter(|e| !e.is_dir).cloned() else {
            return;
        };
        self.job(
            tr("Downloading…"),
            cx,
            move |j| {
                let Some(dest) = crate::ui::dialogs::save_file_dialog(tr("Save File"), &e.name, &[])? else {
                    return Ok(None);
                };
                j.run(None, |r, ctx| browse::download(r, &j.id, ctx, &e.path, &dest))?;
                Ok(Some(dest))
            },
            |v, dest: Option<PathBuf>, _| {
                if let Some(d) = dest {
                    log::info!("remote files: saved {}", d.display());
                    v.status = trf!("Saved to {path}", path = d.display());
                }
            },
        );
    }

    fn delete(&mut self, cx: &mut Context<Self>) {
        let Some(e) = self.selected_entry().filter(|e| !e.is_dir).cloned() else {
            return;
        };
        self.confirm_delete = false;
        self.job(
            tr("Deleting…"),
            cx,
            move |j| j.run(None, |r, ctx| browse::delete(r, &j.id, ctx, &e.path)).map(|_| e.name),
            |v, name, cx| {
                log::info!("remote files: deleted {name}");
                v.refresh_after(Some(trf!("Deleted {name}", name)), cx);
            },
        );
    }

    fn start_naming(&mut self, entry: Option<RemoteEntry>, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.confirm_delete = false;
        let text = new_text(entry.as_ref().map(|e| e.name.as_str()).unwrap_or_default(), cx);
        text.read(cx).focus_handle(cx).focus(window, cx);
        self.naming = Some(Naming { entry, text });
        cx.notify();
    }

    fn finish_naming(&mut self, cx: &mut Context<Self>) {
        let Some(n) = self.naming.as_ref().filter(|_| !self.busy) else { return };
        let (name, dir) = (text_of(&n.text, cx).trim().to_string(), self.dir());
        if name.is_empty() {
            return;
        }
        match n.entry.clone() {
            Some(e) if e.name == name => {
                self.naming = None;
                cx.notify();
            }
            Some(e) => {
                let (new, old) = (name.clone(), e.name.clone());
                self.job(
                    tr("Renaming…"),
                    cx,
                    move |j| j.run(None, |r, ctx| browse::rename(r, &j.id, ctx, &dir, &e.path, &name)),
                    move |v, _, cx| v.refresh_after(Some(trf!("Renamed {old} to {new}", old, new)), cx),
                );
            }
            None => {
                let shown = name.clone();
                self.job(
                    tr("Making the folder…"),
                    cx,
                    move |j| j.run(None, |r, ctx| browse::new_folder(r, &j.id, ctx, &dir, &name)),
                    move |v, path: String, cx| {
                        let real = v.dest.as_deref().is_some_and(browse::has_folders);
                        v.crumbs.push((shown, path));
                        v.entries.clear();
                        v.refresh_after((!real).then(|| tr("The server shows this folder once a file is in it").to_string()), cx);
                    },
                );
            }
        }
    }

    /// Uploads go to the open folder from now on.
    fn use_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.dest.clone().filter(|_| !self.busy) else { return };
        let dir = self.dir();
        let Some((key, value)) = browse::folder_setting(&id, &AppState::config(cx).uploader_options(&id), &dir) else {
            self.error = true;
            self.status = tr("This folder's name can't be used in the settings").into();
            return cx.notify();
        };
        AppState::update_config(cx, |c| {
            c.uploaders.entry(id).or_default().insert(key.to_string(), toml::Value::String(value));
        });
        cx.refresh_windows();
        window.remove_window();
    }

    fn upload_here(&mut self, cx: &mut Context<Self>) {
        let dir = self.dir();
        self.job_async(
            tr("Uploading…"),
            cx,
            async move |j, cx| {
                let files = cx.background_spawn(async { crate::ui::dialogs::open_file_dialog(tr("Upload Files"), true, false, &[]) }).await?;
                // Private metadata is asked about or removed, as for every other upload.
                let (tx, rx) = futures::channel::oneshot::channel();
                cx.update(|cx| {
                    crate::import::prepare(files, cx, move |files, _| {
                        let _ = tx.send(files);
                    })
                });
                // Dropped when the question was closed.
                let files = rx.await.unwrap_or_default();
                if files.is_empty() {
                    return Ok((0, None, Vec::new(), true));
                }
                let options = browse::upload_options(&j.id, &j.options, &dir);
                let here = options.is_some();
                // Many destinations replace a file of the same name: both are kept instead.
                let names = files.iter().map(|f| f.original.file_name().unwrap_or_default().to_string_lossy().into_owned()).collect();
                let place = crate::ui::same_names::Place {
                    registry: j.registry.clone(),
                    id: j.id.clone(),
                    options: options.clone().unwrap_or_else(|| j.options.clone()),
                    secrets: j.secrets.clone(),
                    settings: j.settings.clone(),
                };
                let Some(names) = crate::ui::same_names::settle(place, names, cx).await else {
                    files.iter().for_each(Prepared::cleanup);
                    return Ok((0, None, Vec::new(), true));
                };
                let files: Vec<_> = files.into_iter().zip(names).collect();
                cx.background_spawn(async move {
                    let (n, link, problems) = send_files(&j, options.as_ref(), &files)?;
                    Ok((n, link, problems, here))
                })
                .await
            },
            |v, (n, link, problems, here), cx| {
                if n == 0 {
                    return;
                }
                log::info!("remote files: uploaded {n} file(s) {}", if here { "into the open folder" } else { "to the default folder" });
                let mut message = match (link, here) {
                    (Some(u), true) => trn!("Uploaded {n} file into this folder: {url}", "Uploaded {n} files into this folder: {url}", n, url = u),
                    (Some(u), false) => trn!("Uploaded {n} file to the destination's default folder: {url}", "Uploaded {n} files to the destination's default folder: {url}", n, url = u),
                    (None, true) => trn!("Uploaded {n} file into this folder", "Uploaded {n} files into this folder", n),
                    (None, false) => trn!("Uploaded {n} file to the destination's default folder", "Uploaded {n} files to the destination's default folder", n),
                };
                if !problems.is_empty() {
                    message = format!("{message} · {}: {}", tr("Uploaded, with a problem"), problems.join("; "));
                }
                v.refresh_after(Some(message), cx);
            },
        );
    }

    fn toolbar(&mut self, t: &Theme, cx: &mut Context<Self>) -> gpui::Div {
        let sel = self.selected_entry().cloned();
        let has_url = sel.as_ref().is_some_and(|e| e.public_url.is_some());
        let is_file = sel.as_ref().is_some_and(|e| !e.is_dir);
        let enabled = |d: gpui::Stateful<gpui::Div>, on: bool| {
            if on { d } else { d.opacity(0.45).cursor_default() }
        };
        let can_rename = sel.is_some() && self.dest.as_deref().is_some_and(browse::has_folders);
        let mut bar = div().flex().flex_wrap().items_center().gap_2().px_4().py_2().border_b_1().border_color(t.border);
        let new_folder = icon_text_button("rb-new", "folder", tr("New Folder…"), ButtonKind::Normal, t).on_click(cx.listener(|v, _, w, cx| v.start_naming(None, w, cx)));
        bar = bar.child(icon_text_button("rb-refresh", "rotate-right", tr("Refresh"), ButtonKind::Normal, t).on_click(cx.listener(|v, _, _, cx| v.refresh(cx))));
        if self.picking {
            return bar
                .child(new_folder)
                .child(div().flex_1())
                .child(icon_text_button("rb-use", "check", tr("Use This Folder"), ButtonKind::Primary, t).on_click(cx.listener(|v, _, w, cx| v.use_folder(w, cx))));
        }
        bar = bar
            .child(icon_text_button("rb-upload", "upload", tr("Upload Here…"), ButtonKind::Normal, t).on_click(cx.listener(|v, _, _, cx| v.upload_here(cx))))
            .child(new_folder)
            .child(div().w(px(1.0)).h(px(20.0)).bg(t.border))
            .child(enabled(icon_text_button("rb-open", "open", tr("Open URL"), ButtonKind::Normal, t), has_url).on_click(cx.listener(|v, _, _, cx| v.open_url(cx))))
            .child(enabled(icon_text_button("rb-copy", "copy", tr("Copy URL"), ButtonKind::Normal, t), has_url).on_click(cx.listener(|v, _, _, cx| v.copy_url(cx))))
            .child(enabled(icon_text_button("rb-dl", "save", tr("Download…"), ButtonKind::Normal, t), is_file).on_click(cx.listener(|v, _, _, cx| v.download(cx))))
            .child(enabled(icon_text_button("rb-rename", "edit", tr("Rename…"), ButtonKind::Normal, t), can_rename).on_click(cx.listener(|v, _, w, cx| {
                if let Some(e) = v.selected_entry().cloned().filter(|_| v.dest.as_deref().is_some_and(browse::has_folders)) {
                    v.start_naming(Some(e), w, cx);
                }
            })))
            .child(enabled(icon_text_button("rb-del", "trash", tr("Delete"), ButtonKind::Danger, t), is_file).on_click(cx.listener(|v, _, _, cx| {
                if v.selected_entry().is_some_and(|e| !e.is_dir) {
                    v.confirm_delete = true;
                    v.naming = None;
                    cx.notify();
                }
            })));
        bar
    }

    fn breadcrumb(&mut self, t: &Theme, cx: &mut Context<Self>) -> gpui::Div {
        let root_name = self.dests.iter().find(|(id, _)| Some(id) == self.dest.as_ref()).map(|(_, n)| n.clone()).unwrap_or_default();
        let mut bc = div().flex().flex_wrap().items_center().gap_1().px_4().py_2().text_sm();
        let up_ok = !self.crumbs.is_empty();
        bc = bc.child(
            div()
                .id("rb-up")
                .flex()
                .items_center()
                .justify_center()
                .size(px(26.0))
                .rounded(px(t.radius))
                .when(up_ok, |d| d.cursor_pointer().hover(|s| s.bg(t.surface_hover)))
                .when(!up_ok, |d| d.opacity(0.4))
                .tooltip(tooltip_text(tr("Up One Folder")))
                .on_click(cx.listener(|v, _, _, cx| {
                    let n = v.crumbs.len();
                    if n > 0 {
                        v.go_to(n - 1, cx);
                    }
                }))
                .child(icon("chevron-left", t.text, 16.0)),
        );
        let mut parts: Vec<(usize, String)> = vec![(0, root_name)];
        parts.extend(self.crumbs.iter().enumerate().map(|(i, (n, _))| (i + 1, n.clone())));
        let last = parts.len() - 1;
        for (depth, name) in parts {
            if depth > 0 {
                bc = bc.child(icon("chevron-right", t.text_muted, 12.0));
            }
            let current = depth == last;
            bc = bc.child(
                div()
                    .id(ElementId::Name(format!("rb-crumb-{depth}").into()))
                    .px_2()
                    .py_0p5()
                    .rounded(px(t.radius))
                    .when(current, |d| d.text_color(t.text).font_weight(gpui::FontWeight::SEMIBOLD))
                    .when(!current, |d| d.text_color(t.accent).cursor_pointer().hover(|s| s.bg(t.surface_hover)))
                    .on_click(cx.listener(move |v, _, _, cx| v.go_to(depth, cx)))
                    .child(if depth == 0 { format!("{name}  /") } else { name }),
            );
        }
        bc
    }

    fn list_view(&mut self, t: &Theme, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        let header = div()
            .flex()
            .items_center()
            .gap_3()
            .px_3()
            .h(px(30.0))
            .flex_none()
            .border_b_1()
            .border_color(t.border)
            .bg(t.bg_alt)
            .text_xs()
            .text_color(t.text_muted)
            .child(div().w(px(18.0)).flex_none())
            .child(div().flex_1().min_w_0().truncate().child(tr("Name")))
            .child(div().w(px(90.0)).flex_none().text_right().truncate().child(tr("Size")))
            .child(div().w(px(150.0)).flex_none().truncate().child(tr("Modified")));
        let mut rows = div().flex().flex_col();
        let hover = t.surface_hover;
        for (i, e) in self.entries.iter().enumerate() {
            let sel = self.selected == Some(i);
            let modified = e.modified.map(|m| m.with_timezone(&chrono::Local).format("%Y-%m-%d %H:%M").to_string()).unwrap_or_default();
            rows = rows.child(
                div()
                    .id(ElementId::Name(format!("rb-row-{i}").into()))
                    .flex()
                    .items_center()
                    .gap_3()
                    .px_3()
                    .h(px(30.0))
                    .flex_none()
                    .text_sm()
                    .cursor_pointer()
                    .when(sel, |d| d.bg(t.selection_bg()))
                    .when(!sel, |d| d.hover(move |s| s.bg(hover)))
                    .on_click(cx.listener(move |v, ev: &ClickEvent, _, cx| {
                        if v.selected != Some(i) {
                            v.confirm_delete = false;
                            v.naming = None;
                        }
                        v.selected = Some(i);
                        if ev.click_count() >= 2 {
                            v.enter(i, cx);
                        }
                        cx.notify();
                    }))
                    .child(div().w(px(18.0)).flex_none().child(icon(if e.is_dir { "folder" } else { "file" }, if e.is_dir { t.accent } else { t.text_muted }, 15.0)))
                    .child(div().flex_1().min_w_0().truncate().text_color(t.text).child(e.name.clone()))
                    .child(div().w(px(90.0)).flex_none().text_right().text_color(t.text_muted).child(e.size.map(human_size).unwrap_or_default()))
                    .child(div().w(px(150.0)).flex_none().text_color(t.text_muted).child(modified)),
            );
        }
        let empty = self.entries.is_empty();
        let empty_text = if self.busy { tr("Loading…") } else if self.error { tr("The folder can't be shown") } else { tr("This folder is empty") };
        div()
            .id("rb-list")
            .flex_1()
            .min_h_0()
            .mx_4()
            .mb_3()
            .flex()
            .flex_col()
            .rounded(px(t.radius + 2.0))
            .border_1()
            .border_color(t.border)
            .bg(t.surface)
            .overflow_hidden()
            .child(header)
            .child(
                crate::ui::scroll::scrolls("rb-bar", div()
                    .id("rb-rows")
                    .flex_1()
                    .min_h_0()
                    .when(empty, |d| d.flex().items_center().justify_center().child(muted(empty_text, t)))
                    .when(!empty, |d| d.child(rows))),
            )
    }

    fn naming_bar(&mut self, t: &Theme, cx: &mut Context<Self>) -> Option<gpui::Div> {
        let n = self.naming.as_ref()?;
        let (label, go, symbol) = if n.entry.is_some() { (tr("New Name"), tr("Rename"), "edit") } else { (tr("Name of the New Folder"), tr("Create"), "folder") };
        let field = line_input(&n.text, "", t);
        Some(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_3()
                .mx_4()
                .mb_3()
                .px_3()
                .py_2()
                .rounded(px(t.radius))
                .border_1()
                .border_color(with_alpha(t.accent, 0.5))
                .bg(with_alpha(t.accent, 0.08))
                .on_key_down(cx.listener(|v, ev: &gpui::KeyDownEvent, _, cx| match ev.keystroke.key.as_str() {
                    "enter" => {
                        cx.stop_propagation();
                        v.finish_naming(cx);
                    }
                    "escape" => {
                        cx.stop_propagation();
                        v.naming = None;
                        cx.notify();
                    }
                    _ => {}
                }))
                .child(icon(symbol, t.accent, 16.0))
                .child(div().text_sm().child(label))
                .child(div().flex_1().min_w(px(160.0)).child(field))
                .child(button("rb-name-yes", go, ButtonKind::Primary, t).on_click(cx.listener(|v, _, _, cx| v.finish_naming(cx))))
                .child(button("rb-name-no", tr("Cancel"), ButtonKind::Normal, t).on_click(cx.listener(|v, _, _, cx| {
                    v.naming = None;
                    cx.notify();
                }))),
        )
    }

    fn confirm_bar(&mut self, t: &Theme, cx: &mut Context<Self>) -> Option<gpui::Div> {
        if !self.confirm_delete {
            return None;
        }
        let name = self.selected_entry()?.name.clone();
        Some(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_3()
                .mx_4()
                .mb_3()
                .px_3()
                .py_2()
                .rounded(px(t.radius))
                .border_1()
                .border_color(with_alpha(t.danger, 0.5))
                .bg(with_alpha(t.danger, 0.08))
                .child(icon("trash", t.danger, 16.0))
                .child(div().flex_1().min_w(px(160.0)).text_sm().child(crate::ui::tools::breakable(&trf!("Delete \"{name}\" from the server? This cannot be undone.", name))))
                .child(button("rb-del-yes", tr("Delete"), ButtonKind::Danger, t).on_click(cx.listener(|v, _, _, cx| v.delete(cx))))
                .child(button("rb-del-no", tr("Cancel"), ButtonKind::Normal, t).on_click(cx.listener(|v, _, _, cx| {
                    v.confirm_delete = false;
                    cx.notify();
                }))),
        )
    }
}

impl Render for Browser {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let root = self.render_root(window, cx);
        crate::ui::csd::frame(root, window, cx)
    }
}

impl Browser {
    fn render_root(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement + gpui::Styled + use<> {
        let t = Theme::get(cx).clone();
        if self.dests.is_empty() {
            return window_root(&t).child(
                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap_3()
                    .p_6()
                    .child(icon("cloud", t.text_muted, 40.0))
                    .child(heading(tr("No browsable destination configured"), &t))
                    .child(div().max_w(px(460.0)).text_center().child(muted(
                        tr("Configure S3, FTP/SFTP, WebDAV, a shared or local web folder, Google Cloud Storage, Azure, B2, Dropbox, Google Drive or OneDrive under Destinations, then reopen this window."),
                        &t,
                    )))
                    .child(button("rb-reload", tr("Check Again"), ButtonKind::Normal, &t).on_click(cx.listener(|v, _, _, cx| {
                        v.load_destinations(cx);
                        if v.dest.is_some() {
                            v.refresh(cx);
                        }
                        cx.notify();
                    }))),
            );
        }
        let mut picker = div().flex().flex_wrap().items_center().gap_2().px_4().pt_3().pb_2();
        picker = picker.child(div().text_sm().text_color(t.text_muted).mr_1().child(tr("Destination")));
        let hover = t.surface_hover;
        for (id, name) in self.dests.clone() {
            let sel = self.dest.as_deref() == Some(id.as_str());
            let id2 = id.clone();
            picker = picker.child(
                div()
                    .id(ElementId::Name(format!("rb-dest-{id}").into()))
                    .px_3()
                    .py_1()
                    .rounded_full()
                    .border_1()
                    .text_sm()
                    .cursor_pointer()
                    .when(sel, |d| d.bg(t.accent).border_color(t.accent).text_color(t.accent_text))
                    .when(!sel, |d| d.border_color(t.border).bg(t.surface).hover(move |s| s.bg(hover)))
                    .on_click(cx.listener(move |v, _, _, cx| v.select_dest(id2.clone(), cx)))
                    .child(SharedString::from(name)),
            );
        }
        let progress = if self.busy { Some((self.done.load(Ordering::Relaxed), self.total.load(Ordering::Relaxed))) } else { None };
        let toolbar = self.toolbar(&t, cx);
        let crumbs = self.breadcrumb(&t, cx);
        let confirm = self.confirm_bar(&t, cx).or_else(|| self.naming_bar(&t, cx));
        let list = self.list_view(&t, cx);
        let status = status_line(&self.status, self.busy, self.error, progress, &t);
        let busy = self.busy;
        window_root(&t).child(picker).child(toolbar).child(crumbs).children(confirm).child(list).child(status.when(busy, |d| {
            d.child(div().flex_1()).child(button("rb-cancel", tr("Cancel"), ButtonKind::Ghost, &t).h(px(24.0)).on_click(cx.listener(|v, _, _, cx| {
                v.cancel.store(true, Ordering::Relaxed);
                cx.notify();
            })))
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uploads_the_prepared_files() {
        use captare_upload::mock::{Reply, serve};
        let (base, rx) = serve(1, |_| Reply { status: 201, headers: vec![], body: String::new() });
        let mut secrets = Secrets::default();
        secrets.set("webdav.password", "pw-test");
        let job = Job {
            registry: Arc::new(Registry::new(vec![])),
            id: "webdav".into(),
            options: toml::Table::from_iter([("url", base.as_str()), ("username", "bob"), ("path", "")].map(|(k, v)| (k.to_string(), v.into()))),
            secrets,
            settings: UploadSettings { random_file_name: false, ..UploadSettings::default() },
            cancel: Arc::default(),
            done: Arc::default(),
            total: Arc::default(),
        };
        let dir = tempfile::tempdir().unwrap();
        let photo = dir.path().join("photo.jpg");
        std::fs::write(&photo, crate::import::jpeg_with_gps()).unwrap();
        let (files, failed) = crate::import::resolve(vec![(photo.clone(), crate::import::scan(&photo))], true);
        assert!(failed.is_empty() && files[0].path != photo);
        let files: Vec<_> = files.into_iter().map(|f| (f, "photo.jpg".to_string())).collect();
        let (n, link, problems) = send_files(&job, None, &files).unwrap();
        assert_eq!(n, files.len());
        assert!(link.is_some_and(|l| l.ends_with("/photo.jpg")) && problems.is_empty());
        let sent = rx.recv().unwrap();
        assert!(sent.body.starts_with(b"\xff\xd8") && !sent.body.windows(6).any(|w| w == b"Exif\0\0"));
        assert!(!files[0].0.path.exists() && photo.exists());
    }
}
