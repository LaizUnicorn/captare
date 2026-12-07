//! The preview pane and the context / host filter menus.

use super::*;

impl HistoryWindow {
    pub(super) fn preview(&self, e: &HistoryEntry, t: &Theme, window: &mut Window, cx: &mut Context<Self>) -> gpui::AnyElement {
        let id = e.id;
        let file = e.file_path.clone().filter(|p| p.exists());
        let thumb = crate::pipeline::thumbnail_path(id);
        let image: gpui::AnyElement = if thumb.exists() {
            img(thumb).max_w_full().max_h(px(200.0)).into_any_element()
        } else if e.kind == EntryKind::Image && file.as_ref().is_some_and(small_file) {
            img(file.clone().unwrap()).max_w_full().max_h(px(200.0)).into_any_element()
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
        if file.is_some() {
            actions = actions.child(act("open", tr("Open File"), Action::OpenFile, cx)).child(act("folder", tr("Show in Folder"), Action::Reveal, cx));
            if is_image {
                actions = actions.child(act("edit", tr("Open in Editor"), Action::Edit, cx)).child(act("pin", tr("Pin to Screen"), Action::Pin, cx));
            }
            actions = actions.child(act("upload", tr("Upload Again"), Action::Reupload, cx));
        } else if crate::ui::archive_window::is_archived(id, cx) {
            actions = actions.child(act("archive", tr("Open from Archive"), Action::OpenFile, cx));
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
        if file.is_some() {
            actions = actions.child(act("pen", tr("Rename File"), Action::Rename, cx));
        }
        actions = actions.child(act("close", tr("Remove from History (Delete)"), Action::Remove, cx));
        if file.is_some() {
            actions = actions.child(act("trash", tr("Delete File from Disk (Shift+Delete)"), Action::DeleteFile, cx));
        }

        // The content sits in an inner column so the scrolled panel never squeezes it.
        let mut panel = div()
            .flex()
            .flex_col()
            .gap_2()
            .child(div().h(px(200.0)).w_full().flex().items_center().justify_center().rounded(px(t.radius)).bg(t.surface).overflow_hidden().child(image))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(div().id("hw-preview-name").flex_1().min_w_0().text_sm().font_weight(gpui::FontWeight::SEMIBOLD).truncate().tooltip(text_tooltip(e.file_name.clone())).child(e.file_name.clone()))
                    .child(icon_button("close", tr("Close (Esc)"), t).size(px(24.0)).on_click(cx.listener(|hw, _, _, cx| hw.clear_selection(cx)))),
            )
            .child(actions);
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
                    .child(div().text_xs().child(tr("Delete the file from disk? This cannot be undone.")))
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
                    .child(div().flex_1().min_w_0().child(soft_edges("hw-tags-edges", input, t.surface)))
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
        panel = panel
            .child(meta_row(n_("Date"), e.created.format("%Y-%m-%d %H:%M:%S").to_string()))
            .child(meta_row(n_("Type"), kind_label(e.kind).into()))
            .children(e.width.zip(e.height).map(|(w, h)| meta_row(n_("Size"), format!("{w} × {h}"))))
            .children(e.size.map(|s| meta_row(n_("File Size"), human_size(s))))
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
        let any_file = entries.iter().any(|e| e.file_path.as_ref().is_some_and(|p| p.exists()));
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
            let cell = div().size(px(84.0)).flex().items_center().justify_center().rounded(px(t.radius)).bg(t.surface).overflow_hidden();
            thumbs = thumbs.child(match self.grid_images.get(&e.id) {
                Some(p) => cell.child(img(p.clone()).max_w_full().max_h_full()),
                None => cell.child(icon(kind_icon(e.kind), t.text_muted, 24.0)),
            });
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
                            .child(icon(ic, t.text_muted, 16.0))
                            .child(div().flex_1().min_w_0().truncate().child(label))
                            .on_click(cx.listener(move |hw, _, _, cx| hw.run_bulk(a, cx))),
                    );
                }
            }
        }
        panel = panel.child(actions);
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
                    .child(div().text_xs().child(trn!("Delete {n} file from disk? This cannot be undone.", "Delete {n} files from disk? This cannot be undone.", n)))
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

    pub(super) fn context_menu(&self, id: i64, at: Point<Pixels>, t: &Theme, window: &Window, cx: &mut Context<Self>) -> gpui::AnyElement {
        if self.marked.len() > 1 && self.is_marked(id) {
            return self.bulk_menu(at, t, window, cx);
        }
        let Some(e) = self.entries.iter().find(|e| e.id == id) else {
            return div().into_any_element();
        };
        let has_file = e.file_path.as_ref().is_some_and(|p| p.exists());
        let has_url = e.best_url().is_some();
        let is_image = e.kind == EntryKind::Image;
        let mut items: Vec<Option<(&'static str, &'static str, Action)>> = Vec::new();
        if !has_file && crate::ui::archive_window::is_archived(id, cx) {
            items.push(Some(("archive", tr("Open from Archive"), Action::OpenFile)));
        }
        if has_file {
            items.push(Some(("open", tr("Open File"), Action::OpenFile)));
            items.push(Some(("folder", tr("Show in Folder"), Action::Reveal)));
            if is_image {
                items.push(Some(("edit", tr("Open in Editor"), Action::Edit)));
                items.push(Some(("pin", tr("Pin to Screen"), Action::Pin)));
            }
            items.push(Some(("upload", tr("Upload Again"), Action::Reupload)));
        }
        if has_url {
            items.push(Some(("link", tr("Open URL"), Action::OpenUrl)));
        }
        if !items.is_empty() {
            items.push(None);
        }
        if has_url {
            items.push(Some(("copy", tr("Copy URL"), Action::Copy(Copy::Url))));
            if e.short_url.is_some() {
                items.push(Some(("copy", tr("Copy Short URL"), Action::Copy(Copy::ShortUrl))));
            }
            if e.thumbnail_url.is_some() {
                items.push(Some(("copy", tr("Copy Thumbnail URL"), Action::Copy(Copy::ThumbnailUrl))));
            }
            if e.deletion_url.is_some() {
                items.push(Some(("copy", tr("Copy Deletion URL"), Action::Copy(Copy::DeletionUrl))));
            }
            items.push(Some(("text", if is_image { tr("Copy Markdown Image") } else { tr("Copy Markdown Link") }, Action::Copy(Copy::Markdown))));
            items.push(Some(("text", if is_image { tr("Copy HTML Image") } else { tr("Copy HTML Link") }, Action::Copy(Copy::Html))));
            items.push(Some(("text", if is_image { tr("Copy BBCode Image") } else { tr("Copy BBCode Link") }, Action::Copy(Copy::BbCode))));
            if e.thumbnail_url.is_some() {
                items.push(Some(("text", tr("Copy Markdown Linked Thumbnail"), Action::Copy(Copy::LinkedThumbnail(0)))));
                items.push(Some(("text", tr("Copy HTML Linked Thumbnail"), Action::Copy(Copy::LinkedThumbnail(1)))));
                items.push(Some(("text", tr("Copy BBCode Linked Thumbnail"), Action::Copy(Copy::LinkedThumbnail(2)))));
            }
        }
        if e.file_path.is_some() {
            items.push(Some(("file", tr("Copy File Path"), Action::Copy(Copy::FilePath))));
            items.push(Some(("file", tr("Copy File URI"), Action::Copy(Copy::FileUri))));
        }
        items.push(Some(("file", tr("Copy File Name"), Action::Copy(Copy::FileName))));
        let custom_at = items.len();
        items.push(None);
        items.push(Some(("star", if e.favorite { tr("Remove from Favorites") } else { tr("Add to Favorites") }, Action::ToggleFavorite)));
        items.push(Some(("text", tr("Edit Tags…"), Action::EditTags)));
        if has_file {
            items.push(Some(("pen", tr("Rename File…"), Action::Rename)));
        }
        if e.deletion_url.is_some() {
            items.push(Some(("close", tr("Open Deletion URL"), Action::OpenDeletionUrl)));
        }
        items.push(Some(("close", tr("Remove from History"), Action::Remove)));
        if has_file {
            items.push(Some(("trash", tr("Delete File from Disk…"), Action::DeleteFile)));
        }
        // The user's own formats, after "Copy File Name" (their names are theirs, not
        // translated).
        let mut items: Vec<Option<(&'static str, gpui::SharedString, Action)>> = items.into_iter().map(|i| i.map(|(a, b, c)| (a, b.into(), c))).collect();
        let own: Vec<_> = AppState::config(cx)
            .upload
            .copy_formats
            .iter()
            .enumerate()
            .take(32)
            .map(|(i, f)| {
                let name = if f.name.trim().is_empty() { f.format.clone() } else { f.name.clone() };
                Some(("text", gpui::SharedString::from(trf!("Copy {name}", name = name)), Action::Copy(Copy::Custom(i as u8))))
            })
            .collect();
        items.splice(custom_at..custom_at, own);
        let mut menu = div()
            .id("hw-menu")
            .w(px(240.0))
            .p_1()
            .flex()
            .flex_col()
            .rounded_lg()
            .bg(t.bg)
            .border_1()
            .border_color(t.border)
            .shadow_lg()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());
        let rows = items.iter().filter(|i| i.is_some()).count() as f32;
        for (n, it) in items.into_iter().enumerate() {
            match it {
                None => menu = menu.child(div().h(px(1.0)).my_1().bg(t.border)),
                Some((ic, label, a)) => {
                    let hover = t.surface_hover;
                    menu = menu.child(
                        div()
                            .id(ElementId::Name(format!("hw-mi-{n}").into()))
                            .flex()
                            .flex_none()
                            .items_center()
                            .gap_2()
                            .px_2()
                            .h(px(28.0))
                            .rounded_md()
                            .text_sm()
                            .cursor_pointer()
                            .hover(move |s| s.bg(hover))
                            .child(icon(ic, t.text_muted, 14.0))
                            .child(div().flex_1().min_w_0().truncate().child(label))
                            .on_click(cx.listener(move |hw, _, w, cx| hw.run(id, a, w, cx))),
                    );
                }
            }
        }
        // Keep the menu inside the window.
        let vs = window.viewport_size();
        let est_h = rows * 28.0 + 24.0;
        let x = f32::from(at.x).min(f32::from(vs.width) - 248.0).max(4.0);
        let y = f32::from(at.y).min(f32::from(vs.height) - est_h - 4.0).max(4.0);
        // More entries than fit (many copy formats, a low window): it scrolls.
        let menu = scrolls("hw-menu", menu.max_h(vs.height - px(8.0)));
        div().absolute().left(px(x)).top(px(y)).child(menu).into_any_element()
    }

    /// The right-click menu for a multi-selection.
    fn bulk_menu(&self, at: Point<Pixels>, t: &Theme, window: &Window, cx: &mut Context<Self>) -> gpui::AnyElement {
        let items = self.bulk_items();
        let mut menu = div()
            .id("hw-menu")
            .w(px(240.0))
            .p_1()
            .flex()
            .flex_col()
            .rounded_lg()
            .bg(t.bg)
            .border_1()
            .border_color(t.border)
            .shadow_lg()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(div().px_2().h(px(24.0)).flex().items_center().text_xs().text_color(t.text_muted).child(trn!("{n} item selected", "{n} items selected", self.marked.len())));
        let rows = items.iter().filter(|i| i.is_some()).count() as f32 + 1.0;
        for (k, it) in items.into_iter().enumerate() {
            match it {
                None => menu = menu.child(div().h(px(1.0)).my_1().bg(t.border)),
                Some((ic, label, a)) => {
                    let hover = t.surface_hover;
                    menu = menu.child(
                        div()
                            .id(ElementId::Name(format!("hw-bmi-{k}").into()))
                            .flex()
                            .items_center()
                            .gap_2()
                            .px_2()
                            .h(px(28.0))
                            .rounded_md()
                            .text_sm()
                            .cursor_pointer()
                            .hover(move |s| s.bg(hover))
                            .child(icon(ic, t.text_muted, 14.0))
                            .child(div().flex_1().min_w_0().truncate().child(label))
                            .on_click(cx.listener(move |hw, _, _, cx| hw.run_bulk(a, cx))),
                    );
                }
            }
        }
        let vs = window.viewport_size();
        let est_h = rows * 28.0 + 24.0;
        let x = f32::from(at.x).min(f32::from(vs.width) - 248.0).max(4.0);
        let y = f32::from(at.y).min(f32::from(vs.height) - est_h - 4.0).max(4.0);
        div().absolute().left(px(x)).top(px(y)).child(scrolls("hw-menu", menu.max_h(vs.height - px(8.0)))).into_any_element()
    }

    /// The host or sort drop-down, under the point where its button was clicked.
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
                    hw.reload(cx);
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
