//! The preview pane and the context / host filter menus.

use super::*;

impl HistoryWindow {
    pub(super) fn preview(&mut self, e: &HistoryEntry, t: &Theme, window: &mut Window, cx: &mut Context<Self>) -> gpui::AnyElement {
        let id = e.id;
        let on_disk = self.on_disk.get(e).clone();
        let live_file = on_disk.file.clone();
        let resolved = self.resolved_paths.get(&e.id).cloned().filter(|p| p.exists());
        let file = live_file.clone().or(resolved.clone());
        let stored_src = self.source_info.get(&e.id).cloned();
        let is_loading_src = self.source_loading.contains(&e.id);
        let src_err = self.source_errors.get(&e.id).cloned();
        let stored_kind = stored_src.as_ref().map(|s| s.stored_kind()).or_else(|| crate::history_sources::stored_kind(id, cx));
        // Animated images play at once, a video when its picture is clicked.
        let playable = file.clone().filter(|f| crate::ui::player::plays(f));
        let video = playable.as_ref().is_some_and(|f| crate::headless::is_video(f));
        if self.player.as_ref().is_some_and(|p| Some(p.read(cx).path()) != playable.as_deref()) {
            self.player = None;
        }
        if self.player.is_none() && !video {
            self.player = playable.clone().map(|f| crate::ui::player::Player::open(f, false, cx));
        }
        let player = self.player.clone();
        let (picture, moves, playing, failed) = match &player {
            Some(p) => {
                let p = p.read(cx);
                (p.picture(), p.has_controls(), p.is_playing(), p.error().map(str::to_string))
            }
            None => (None, false, false, None),
        };
        let thumb = on_disk.thumb.or_else(|| self.source_thumbs.get(&e.id).cloned().filter(|p| p.exists()));
        let image: gpui::AnyElement = if let Some(p) = picture {
            img(p).size_full().object_fit(gpui::ObjectFit::Contain).into_any_element()
        } else if let Some(thumb) = thumb {
            img(thumb).max_w_full().max_h(px(200.0)).into_any_element()
        } else if let (EntryKind::Image, Some(p)) = (e.kind, file.clone())
            && (on_disk.small || resolved.is_some())
        {
            img(p).max_w_full().max_h(px(200.0)).into_any_element()
        } else if video && player.is_none() {
            // Only the play button over it.
            div().into_any_element()
        } else if let Some(text) = text_thumb(e, 200.0, t) {
            div().w_full().h(px(200.0)).child(text).into_any_element()
        } else {
            icon(kind_icon(e.kind), t.text_muted, 40.0).into_any_element()
        };
        let meta_row = |k: &'static str, v: String| {
            div()
                .flex()
                .gap_2()
                .text_xs()
                .child(div().w(px(64.0)).flex_none().text_color(t.text_muted).child(tr(k)))
                .child(div().id(ElementId::Name(format!("hw-meta-{k}").into())).flex_1().min_w_0().truncate().tooltip(text_tooltip(v.clone())).child(v))
        };
        let url_row = |k: &'static str, v: &Option<String>, what: Copy, cx: &mut Context<Self>| {
            v.as_ref().map(|u| {
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(div().w(px(64.0)).flex_none().text_xs().text_color(t.text_muted).child(tr(k)))
                    .child(div().id(ElementId::Name(format!("hw-url-{k}").into())).flex_1().min_w_0().truncate().text_xs().tooltip(text_tooltip(u.clone())).child(u.clone()))
                    .child(icon_button("copy", tr("Copy"), t).id(ElementId::Name(format!("hw-copy-{k}").into())).size(px(24.0)).on_click(cx.listener(move |hw, _, w, cx| hw.run(id, Action::Copy(what), w, cx))))
            })
        };
        let act = |icon_name: &'static str, tip: &'static str, a: Action, cx: &mut Context<Self>| {
            icon_button(icon_name, tip, t).on_click(cx.listener(move |hw, _, w, cx| hw.run(id, a, w, cx)))
        };
        let is_image = e.kind == EntryKind::Image;
        let has_url = e.best_url().is_some();
        let mut actions = div().flex().flex_wrap().gap_0p5();
        if let Some(f) = file.clone().filter(|_| moves || video) {
            actions = actions.child(icon_button("fullscreen", tr("Play in a Larger Window"), t).on_click(cx.listener(move |hw, _, _, cx| {
                // One of them is enough to hear.
                hw.player = None;
                crate::ui::tools_more::open_file(crate::ui::tools_more::MoreTool::VideoPlayer, Some(f.clone()), cx);
                cx.notify();
            })));
        }
        if file.is_some() {
            actions = actions.child(act("open", tr("Open File"), Action::OpenFile, cx));
            if live_file.is_some() || stored_src.as_ref().is_some_and(|s| !s.is_remote()) {
                actions = actions.child(act("folder", if live_file.is_some() { tr("Show in Folder") } else { tr("Show Archive/Backup in Folder") }, Action::Reveal, cx));
            }
            if is_image {
                actions = actions.child(act("edit", tr("Open in Editor"), Action::Edit, cx)).child(act("pin", tr("Pin to Screen"), Action::Pin, cx));
            }
            // Greyed out while "Disable Uploads" is on (a click says why).
            let off = AppState::config(cx).upload.off();
            actions = actions.child(act("upload", tr("Upload Again"), Action::Reupload, cx).when(off, |b| b.opacity(0.4)));
        } else if stored_kind.is_some() {
            actions = actions.child(act("open", tr("Load & Open"), Action::OpenFile, cx));
            if matches!(stored_kind, Some(crate::history_sources::StoredKind::Archive)) {
                actions = actions.child(icon_button("archive", tr("Open in Archive Window"), t).on_click(move |_, _, cx| crate::ui::archive_window::open_history_entry(id, cx)));
            }
        }
        if has_url {
            actions = actions.child(act("link", tr("Open URL"), Action::OpenUrl, cx));
        }
        actions = actions
            .child(
                tool_button("star", if e.favorite { tr("Remove from Favorites") } else { tr("Add to Favorites") }, e.favorite, t)
                    .on_click(cx.listener(move |hw, _, w, cx| hw.run(id, Action::ToggleFavorite, w, cx))),
            )
            .child(act("text", tr("Edit Tags"), Action::EditTags, cx));
        if live_file.is_some() {
            actions = actions.child(act("pen", tr("Rename File"), Action::Rename, cx));
        }
        actions = actions.child(act("close", tr("Remove from History (Delete)"), Action::Remove, cx));
        if live_file.is_some() {
            actions = actions.child(act("trash", tr("Delete File from Disk (Shift+Delete)"), Action::DeleteFile, cx));
        }

        // The content sits in an inner column so the scrolled panel never squeezes it.
        let mut panel = div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .id("hw-picture")
                    .relative()
                    .h(px(200.0))
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(t.radius))
                    .bg(t.surface)
                    .overflow_hidden()
                    .child(image)
                    .when(moves && !playing || video && player.is_none(), |d| d.child(crate::ui::player::play_badge(24.0)))
                    .when(moves || video, |d| {
                        d.cursor_pointer().on_click(cx.listener(move |hw, _, _, cx| {
                            match (&hw.player, &playable) {
                                (Some(p), _) => p.update(cx, |p, cx| p.toggle(cx)),
                                (None, Some(f)) => hw.player = Some(crate::ui::player::Player::open(f.clone(), false, cx)),
                                _ => {}
                            }
                            cx.notify();
                        }))
                    }),
            )
            .children(player.filter(|_| moves))
            .children(failed.map(|f| div().text_xs().text_color(t.danger).child(f)))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(div().id("hw-preview-name").flex_1().min_w_0().text_sm().font_weight(gpui::FontWeight::SEMIBOLD).truncate().tooltip(text_tooltip(e.file_name.clone())).child(e.file_name.clone()))
                    .child(icon_button("close", tr("Close (Esc)"), t).size(px(24.0)).on_click(cx.listener(|hw, _, _, cx| hw.clear_selection(cx)))),
            )
            .child(actions);
        if live_file.is_none()
            && let Some(sk) = stored_kind
        {
            let label = stored_src.as_ref().map(|s| s.label()).unwrap_or_default();
            panel = panel.child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_1()
                    .child(badge(sk.badge(), t.accent))
                    .when(!label.is_empty(), |d| d.child(div().text_xs().text_color(t.text_muted).truncate().child(label))),
            );
            if is_loading_src {
                panel = panel.child(div().text_xs().text_color(t.text_muted).child(tr("Loading from archive/backup…")));
            } else if let Some((_, locked, _, _)) = self.asking_unlock.as_ref().filter(|(_, _, aid, _)| *aid == id) {
                let mut box_el = div()
                    .p_2()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .rounded(px(t.radius))
                    .bg(with_alpha(t.accent, 0.1))
                    .border_1()
                    .border_color(with_alpha(t.accent, 0.4));
                match locked {
                    captare_tools::archive::Locked::Password => {
                        let pw_count = self.unlock_password.read(cx).as_str().chars().count().min(40);
                        box_el = box_el
                            .child(div().text_xs().child(tr("This archive/backup is locked with a password.")))
                            .child(
                                div()
                                    .relative()
                                    .w_full()
                                    .on_key_down(cx.listener(|hw, ev: &gpui::KeyDownEvent, _, cx| {
                                        if ev.keystroke.key == "enter" {
                                            cx.stop_propagation();
                                            hw.submit_unlock_password(cx);
                                        }
                                    }))
                                    .child(
                                        text_input("hw-unlock-pw")
                                            .state(self.unlock_password.downgrade())
                                            .placeholder(tr("Password"))
                                            .placeholder_color(t.text_muted)
                                            .caret_color(hsla(t.accent))
                                            .w_full()
                                            .px_2()
                                            .py(px(4.0))
                                            .rounded(px(t.radius))
                                            .border_1()
                                            .border_color(t.border)
                                            .bg(t.surface)
                                            .text_sm()
                                            .text_color(gpui::transparent_black()),
                                    )
                                    .child(
                                        div()
                                            .absolute()
                                            .top_0()
                                            .bottom_0()
                                            .left(px(9.0))
                                            .right(px(9.0))
                                            .overflow_hidden()
                                            .flex()
                                            .items_center()
                                            .text_sm()
                                            .text_color(t.text)
                                            .child("•".repeat(pw_count)),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .gap_2()
                                    .child(button("hw-unlock-go", tr("Unlock"), ButtonKind::Primary, t).on_click(cx.listener(|hw, _, _, cx| hw.submit_unlock_password(cx))))
                                    .child(button("hw-unlock-no", tr("Cancel"), ButtonKind::Normal, t).on_click(cx.listener(|hw, _, _, cx| {
                                        hw.unlock_password.update(cx, |s, cx| s.emplace("", cx));
                                        hw.asking_unlock = None;
                                        cx.notify();
                                    }))),
                            );
                    }
                    captare_tools::archive::Locked::Key => {
                        box_el = box_el
                            .child(div().text_xs().child(tr("This archive/backup is locked with a private key.")))
                            .child(
                                div()
                                    .flex()
                                    .gap_2()
                                    .child(button("hw-unlock-key", tr("Choose Key File…"), ButtonKind::Primary, t).on_click(cx.listener(|hw, _, _, cx| hw.choose_unlock_key(cx))))
                                    .child(button("hw-unlock-no", tr("Cancel"), ButtonKind::Normal, t).on_click(cx.listener(|hw, _, _, cx| {
                                        hw.asking_unlock = None;
                                        cx.notify();
                                    }))),
                            );
                    }
                    captare_tools::archive::Locked::No => {}
                }
                panel = panel.child(box_el);
            } else if resolved.is_none() && stored_src.as_ref().is_some_and(|s| s.is_remote()) {
                panel = panel.child(
                    button("hw-load-remote", tr("Load from Archive/Backup"), ButtonKind::Primary, t)
                        .on_click(cx.listener(move |hw, _, _, cx| hw.ensure_source(id, true, None, cx))),
                );
            }
            if let Some(err) = src_err
                && !self.asking_unlock.as_ref().is_some_and(|(_, _, aid, _)| *aid == id)
            {
                panel = panel.child(div().text_xs().text_color(t.danger).child(err));
            }
        }
        if self.confirm_delete {
            panel = panel.child(
                div()
                    .p_2()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .rounded(px(t.radius))
                    .bg(with_alpha(t.danger, 0.12))
                    .border_1()
                    .border_color(with_alpha(t.danger, 0.5))
                    .child(div().text_xs().child(format!("{} {}", tr("Delete the file from disk?"), crate::deleting::consequence(AppState::config(cx).general.delete_to_trash))))
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .child(button("hw-del-yes", tr("Delete File"), ButtonKind::Danger, t).on_click(cx.listener(move |hw, _, w, cx| hw.run(id, Action::DeleteFile, w, cx))))
                            .child(button("hw-del-no", tr("Cancel"), ButtonKind::Normal, t).on_click(cx.listener(|hw, _, _, cx| {
                                hw.confirm_delete = false;
                                cx.notify();
                            }))),
                    ),
            );
        }
        if self.editing_tags || self.renaming {
            let renaming = self.renaming;
            let input = text_input("hw-tags-field")
                .state(self.tags.downgrade())
                .placeholder(if renaming { tr("File name") } else { tr("Tags, separated by commas") })
                .placeholder_color(t.text_muted)
                .caret_color(hsla(t.accent))
                .w_full()
                .whitespace_nowrap()
                // Long text scrolls inside the field instead of running past it.
                .min_w_0()
                .overflow_x_scroll()
                .px_2()
                .py(px(5.0))
                .rounded(px(t.radius))
                .border_1()
                .border_color(t.accent)
                .bg(t.surface)
                .text_sm()
                .text_color(t.text);
            panel = panel.child(
                div()
                    .flex()
                    .gap_1()
                    .items_center()
                    .child(div().flex_1().min_w_0().child(soft_edges("hw-tags-edges", &self.tags, input, t.surface)))
                    .child(button("hw-tags-save", if renaming { tr("Rename") } else { tr("Save") }, ButtonKind::Primary, t).on_click(cx.listener(move |hw, _, _, cx| {
                        if renaming {
                            hw.save_rename(cx)
                        } else {
                            hw.save_tags(cx)
                        }
                    }))),
            );
        }
        let _ = window;
        panel = panel.children(self.links_form(t, cx));
        panel = panel
            .child(meta_row(n_("Date"), e.created.format("%Y-%m-%d %H:%M:%S").to_string()))
            .child(meta_row(n_("Type"), kind_label(e.kind).into()))
            .children(e.width.zip(e.height).map(|(w, h)| meta_row(n_("Size"), format!("{w} × {h}"))))
            .children(e.size.map(|s| meta_row(n_("File Size"), human_size(s))))
            .children(e.program.clone().map(|p| meta_row(n_("Program"), p)))
            .children(e.window_title.clone().map(|w| meta_row(n_("Window"), w)))
            .children(e.host.clone().map(|h| meta_row(n_("Host"), h)))
            .children(e.tags.clone().map(|tg| meta_row(n_("Tags"), tg)))
            .children(e.file_path.as_ref().map(|p| meta_row(n_("Path"), p.display().to_string())));
        let urls = [
            url_row(n_("URL"), &e.url, Copy::Url, cx),
            url_row(n_("Short"), &e.short_url, Copy::ShortUrl, cx),
            url_row(n_("Thumbnail"), &e.thumbnail_url, Copy::ThumbnailUrl, cx),
            url_row(n_("Deletion"), &e.deletion_url, Copy::DeletionUrl, cx),
        ];
        if urls.iter().any(|u| u.is_some()) {
            panel = panel.child(div().pt_1().text_xs().font_weight(gpui::FontWeight::SEMIBOLD).text_color(t.text_muted).child(tr("Links").to_uppercase()));
            for u in urls.into_iter().flatten() {
                panel = panel.child(u);
            }
        }
        div()
            .id("hw-preview")
            .w(px(300.0))
            .flex_none()
            .h_full()
            .p_3()
            .bg(t.bg_alt)
            .border_l_1()
            .border_color(t.border)
            .child(panel)
            .map(|d| scrolls("hw-preview", d))
            .into_any_element()
    }

    /// The actions for a multi-selection: (icon, label, action), `None` between groups.
    fn bulk_items(&self) -> Vec<Option<(&'static str, &'static str, Bulk)>> {
        let entries = self.marked_entries();
        let any_file = self.marked_files() > 0;
        let any_url = entries.iter().any(|e| e.best_url().is_some());
        let all_fav = entries.iter().all(|e| e.favorite);
        let mut items = Vec::new();
        if any_url {
            items.push(Some(("copy", tr("Copy URLs"), Bulk::CopyLinks)));
        }
        if entries.iter().any(|e| e.file_path.is_some()) {
            items.push(Some(("file", tr("Copy File Paths"), Bulk::CopyPaths)));
        }
        if any_file {
            items.push(Some(("upload", tr("Upload Again"), Bulk::Reupload)));
        }
        items.push(None);
        items.push(Some(("star", if all_fav { tr("Remove from Favorites") } else { tr("Add to Favorites") }, Bulk::Favorite(!all_fav))));
        items.push(Some(("close", tr("Remove from History"), Bulk::Remove)));
        if any_file {
            items.push(Some(("trash", tr("Delete Files from Disk…"), Bulk::DeleteFiles)));
        }
        items
    }

    /// The side panel when several entries are selected: their count, a few
    /// thumbnails, and the actions that apply to all of them.
    pub(super) fn bulk_panel(&self, t: &Theme, cx: &mut Context<Self>) -> gpui::AnyElement {
        let entries = self.marked_entries();
        let n = entries.len();
        let mut thumbs = div().flex().flex_wrap().gap_1();
        for e in entries.iter().take(9) {
            let cell = div().relative().size(px(84.0)).flex().items_center().justify_center().rounded(px(t.radius)).bg(t.surface).overflow_hidden();
            thumbs = thumbs.child(match self.grid_images.get(&e.id) {
                Some(p) => cell.child(img(p.clone()).max_w_full().max_h_full()),
                None => cell.child(icon(kind_icon(e.kind), t.text_muted, 24.0)),
            }.children(type_badge(&e.file_name, true, cx)));
        }
        let total: u64 = entries.iter().filter_map(|e| e.size).sum();
        let mut panel = div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(div().flex_1().min_w_0().text_sm().font_weight(gpui::FontWeight::SEMIBOLD).child(trn!("{n} item selected", "{n} items selected", n)))
                    .child(icon_button("close", tr("Clear Selection (Esc)"), t).size(px(24.0)).on_click(cx.listener(|hw, _, _, cx| hw.clear_selection(cx)))),
            )
            .when(total > 0, |d| d.child(div().text_xs().text_color(t.text_muted).child(human_size(total))))
            .child(thumbs)
            .when(n > 9, |d| d.child(div().text_xs().text_color(t.text_muted).child(trf!("and {count} more", count = n - 9))));
        let mut actions = div().flex().flex_col().gap_0p5().pt_1();
        let uploads_off = AppState::config(cx).upload.off();
        for (k, it) in self.bulk_items().into_iter().enumerate() {
            match it {
                None => actions = actions.child(div().h(px(1.0)).my_1().bg(t.border)),
                Some((ic, label, a)) => {
                    let hover = t.surface_hover;
                    actions = actions.child(
                        div()
                            .id(ElementId::Name(format!("hw-bulk-{k}").into()))
                            .flex()
                            .items_center()
                            .gap_2()
                            .px_2()
                            .h(px(30.0))
                            .rounded(px(t.radius))
                            .text_sm()
                            .cursor_pointer()
                            .hover(move |s| s.bg(hover))
                            .when(uploads_off && matches!(a, Bulk::Reupload), |d| d.opacity(0.4))
                            .child(icon(ic, t.text_muted, 16.0))
                            .child(div().flex_1().min_w_0().truncate().child(label))
                            .on_click(cx.listener(move |hw, _, _, cx| hw.run_bulk(a, cx))),
                    );
                }
            }
        }
        panel = panel.child(actions);
        if self.confirm_delete {
            // Only the files that are there: entries without one (links, archived files) stay.
            let n = self.marked_files();
            panel = panel.child(
                div()
                    .p_2()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .rounded(px(t.radius))
                    .bg(with_alpha(t.danger, 0.12))
                    .border_1()
                    .border_color(with_alpha(t.danger, 0.5))
                    .child(div().text_xs().child(format!("{} {}", trn!("Delete {n} file from disk?", "Delete {n} files from disk?", n), crate::deleting::consequence(AppState::config(cx).general.delete_to_trash))))
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .child(button("hw-bulk-del-yes", tr("Delete Files"), ButtonKind::Danger, t).on_click(cx.listener(|hw, _, _, cx| hw.run_bulk(Bulk::DeleteFiles, cx))))
                            .child(button("hw-bulk-del-no", tr("Cancel"), ButtonKind::Normal, t).on_click(cx.listener(|hw, _, _, cx| {
                                hw.confirm_delete = false;
                                cx.notify();
                            }))),
                    ),
            );
        }
        panel = panel.child(div().pt_2().text_xs().text_color(t.text_muted).child(tr("Ctrl+click adds or removes an item, Shift+click selects a range, Ctrl+A selects all.")));
        div()
            .id("hw-preview")
            .w(px(300.0))
            .flex_none()
            .h_full()
            .p_3()
            .bg(t.bg_alt)
            .border_l_1()
            .border_color(t.border)
            .child(panel)
            .map(|d| scrolls("hw-preview", d))
            .into_any_element()
    }

    /// The right-click menu of entry `id`, or of every selected one when it is among them.
    pub(super) fn context_menu(&self, id: i64, cx: &mut Context<Self>) -> Option<Vec<MenuItem>> {
        let ent = cx.entity();
        if self.marked.len() > 1 && self.is_marked(id) {
            let entries = self.marked_entries();
            let item = |label: &str, ic: &'static str, b: Bulk| {
                let ent = ent.clone();
                MenuItem::action(label.to_string(), move |_, cx| ent.update(cx, |hw, cx| hw.run_bulk(b, cx))).icon(ic)
            };
            let all_fav = entries.iter().all(|e| e.favorite);
            let manage = vec![item(if all_fav { tr("Remove from Favorites") } else { tr("Add to Favorites") }, "star", Bulk::Favorite(!all_fav))];
            let mut delete = vec![item(tr("Remove from History"), "close", Bulk::Remove).shortcut(Some("Del"))];
            if self.marked_files() > 0 {
                delete.push(item(tr("Delete Files from Disk…"), "trash", Bulk::DeleteFiles).shortcut(Some("Shift+Del")).danger(true));
            }
            return Some(crate::ui::entry_menu::items(entries, manage, delete, cx));
        }
        let e = self.entries.iter().find(|e| e.id == id)?.clone();
        let has_file = e.file_path.as_ref().is_some_and(|p| p.exists());
        let item = |label: &str, ic: &'static str, a: Action| {
            let ent = ent.clone();
            MenuItem::action(label.to_string(), move |window, cx| ent.update(cx, |hw, cx| hw.run(id, a, window, cx))).icon(ic)
        };
        let mut manage = vec![
            item(if e.favorite { tr("Remove from Favorites") } else { tr("Add to Favorites") }, "star", Action::ToggleFavorite),
            item(tr("Edit Tags…"), "text", Action::EditTags),
            item(tr("Edit Links…"), "link", Action::EditLinks),
        ];
        if has_file {
            manage.push(item(tr("Rename File…"), "pen", Action::Rename));
        }
        let mut delete = vec![item(tr("Remove from History"), "close", Action::Remove).shortcut(Some("Del"))];
        if has_file {
            delete.push(item(tr("Delete File from Disk…"), "trash", Action::DeleteFile).shortcut(Some("Shift+Del")).danger(true));
        }
        Some(crate::ui::entry_menu::items(vec![e], manage, delete, cx))
    }

    pub(super) fn dropdown_el(&self, which: Dropdown, at: Point<Pixels>, t: &Theme, window: &Window, cx: &mut Context<Self>) -> gpui::AnyElement {
        let mut menu = div()
            .id("hw-dropdown")
            .w(px(240.0))
            .max_h(px(320.0))
            .p_1()
            .flex()
            .flex_col()
            .rounded_lg()
            .bg(t.bg)
            .border_1()
            .border_color(t.border)
            .shadow_lg()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());
        let item = |n: usize, label: String, sel: bool, cx: &mut Context<Self>, f: Box<dyn Fn(&mut HistoryWindow)>| {
            let hover = t.surface_hover;
            div()
                .id(ElementId::Name(format!("hw-dd-{n}").into()))
                .px_2()
                .h(px(28.0))
                .flex()
                .flex_none()
                .items_center()
                .gap_2()
                .rounded_md()
                .text_sm()
                .cursor_pointer()
                .when(sel, |d| d.bg(t.selection_bg()))
                .hover(move |s| s.bg(hover))
                .child(div().w(px(14.0)).flex_none().when(sel, |d| d.child(icon("check", t.accent, 14.0))))
                .child(div().flex_1().min_w_0().truncate().child(label))
                .on_click(cx.listener(move |hw, _, _, cx| {
                    f(hw);
                    hw.dropdown = None;
                    // Showing or hiding a column changes no results: keep the place.
                    if which == Dropdown::Columns {
                        cx.notify();
                    } else {
                        hw.reload(cx);
                    }
                }))
        };
        let mut rows = 0usize;
        match which {
            Dropdown::Host => {
                let mut opts: Vec<Option<String>> = vec![None];
                opts.extend(self.hosts.iter().cloned().map(Some));
                rows = opts.len();
                for (n, h) in opts.into_iter().enumerate() {
                    let sel = self.host == h;
                    let label = h.clone().unwrap_or_else(|| tr("All Hosts").into());
                    menu = menu.child(item(n, label, sel, cx, Box::new(move |hw| hw.host = h.clone())));
                }
            }
            Dropdown::Program => {
                let mut opts: Vec<Option<String>> = vec![None];
                opts.extend(self.programs.iter().cloned().map(Some));
                rows = opts.len();
                for (n, p) in opts.into_iter().enumerate() {
                    let sel = self.program == p;
                    let label = p.clone().unwrap_or_else(|| tr("All Programs").into());
                    menu = menu.child(item(n, label, sel, cx, Box::new(move |hw| hw.program = p.clone())));
                }
            }
            Dropdown::Columns => {
                for (n, (key, label)) in super::COLUMNS.into_iter().enumerate() {
                    rows += 1;
                    let shown = !self.hidden_columns.iter().any(|h| h == key);
                    menu = menu.child(item(
                        n,
                        tr(label).to_string(),
                        shown,
                        cx,
                        Box::new(move |hw| {
                            if shown {
                                hw.hidden_columns.push(key.to_string());
                            } else {
                                hw.hidden_columns.retain(|h| h != key);
                            }
                        }),
                    ));
                }
            }
            Dropdown::Sort => {
                for (n, s) in [HistorySort::Newest, HistorySort::Oldest, HistorySort::Name, HistorySort::Size].into_iter().enumerate() {
                    rows += 1;
                    menu = menu.child(item(n, sort_label(s).to_string(), self.sort == s, cx, Box::new(move |hw| hw.sort = s)));
                }
            }
        }
        // Below the click, kept inside the window.
        let vs = window.viewport_size();
        let h = (rows as f32 * 28.0 + 10.0).min(320.0);
        let x = (f32::from(at.x) - 20.0).min(f32::from(vs.width) - 248.0).max(4.0);
        let y = (f32::from(at.y) + 18.0).min(f32::from(vs.height) - h - 4.0).max(4.0);
        div().absolute().left(px(x)).top(px(y)).child(crate::ui::scroll::scrolls("hw-dropdown-bar", menu)).into_any_element()
    }
}
