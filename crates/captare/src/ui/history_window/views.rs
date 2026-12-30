//! The entry list, thumbnail grid, toolbar and statistics view.

use crate::ui::clicks::Click;
use super::*;

impl HistoryWindow {
    pub(super) fn toolbar(&self, t: &Theme, narrow: bool, cx: &mut Context<Self>) -> gpui::AnyElement {
        let ent = cx.entity();
        let stats = self.view == View::Stats;
        let search = search_input("history-search-field", &self.search, tr("Search names, links and tags (Ctrl+F)"), cx);
        let kinds: [(Option<EntryKind>, &'static str); 6] = [
            (None, tr("All")),
            (Some(EntryKind::Image), tr("Images")),
            (Some(EntryKind::Video), tr("Videos")),
            (Some(EntryKind::File), tr("Files")),
            (Some(EntryKind::Text), tr("Text")),
            (Some(EntryKind::Url), tr("URLs")),
        ];
        let ranges = [(Range::Any, tr("Any Time")), (Range::Today, tr("Today")), (Range::Week, tr("7 Days")), (Range::Month, tr("30 Days")), (Range::Year, tr("This Year")), (Range::Custom, tr("Dates…"))];
        let views = [(View::List, tr("List")), (View::Grid, tr("Grid")), (View::Stats, tr("Stats"))];
        let host_label = self.host.clone().unwrap_or_else(|| tr("All Hosts").into());
        let program_label = self.program.clone().unwrap_or_else(|| tr("All Programs").into());
        let fav = self.favorites_only;
        let hide = self.hide_missing;
        let dropdown_button = |id: &'static str, ic: &'static str, label: String, which: Dropdown, cx: &mut Context<Self>| {
            div()
                .id(id)
                .flex()
                .items_center()
                .gap_1()
                .h(px(30.0))
                .max_w(px(260.0))
                .px_3()
                .rounded(px(t.radius))
                .border_1()
                .border_color(t.border)
                .bg(t.surface)
                .text_sm()
                .cursor_pointer()
                .tooltip(text_tooltip(label.clone()))
                .child(icon(ic, t.text_muted, 14.0))
                .child(div().min_w_0().truncate().child(label))
                .child(icon("chevron-down", t.text_muted, 12.0))
                .on_click(cx.listener(move |hw, ev: &gpui::ClickEvent, _, cx| {
                    hw.dropdown = if hw.dropdown.is_some_and(|(d, _)| d == which) { None } else { Some((which, ev.position())) };
                    hw.menu.close();
                    cx.notify();
                }))
        };
        let mut row2 = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .child(segmented(
                "hw-kind",
                &kinds,
                &self.kind,
                {
                    let ent = ent.clone();
                    move |k, cx| {
                        ent.update(cx, |hw, cx| {
                            hw.kind = k;
                            hw.reload(cx);
                        })
                    }
                },
                t,
            ))
            .child(segmented(
                "hw-range",
                &ranges,
                &self.range,
                {
                    let ent = ent.clone();
                    move |r, cx| {
                        ent.update(cx, |hw, cx| {
                            hw.range = r;
                            hw.reload(cx);
                        })
                    }
                },
                t,
            ))
            .when(self.range == Range::Custom, |d| d.child(self.date_fields(t, cx)))
            .child(dropdown_button("hw-host", "cloud", host_label, Dropdown::Host, cx))
            .when(!self.programs.is_empty() || self.program.is_some(), |d| d.child(dropdown_button("hw-program", "window", program_label, Dropdown::Program, cx)))
            .child(dropdown_button("hw-sort", "sort", sort_label(self.sort).to_string(), Dropdown::Sort, cx))
            .child(tool_button("star", tr("Favorites Only"), fav, t).on_click(cx.listener(move |hw, _, _, cx| {
                hw.favorites_only = !fav;
                hw.reload(cx);
            })))
            .child(tool_button("alert", tr("Hide Entries Whose File Is Missing"), hide, t).on_click(cx.listener(move |hw, _, _, cx| {
                hw.hide_missing = !hide;
                hw.reload(cx);
            })));
        if self.view == View::List {
            row2 = row2.child(dropdown_button("hw-cols", "grid", tr("Columns").to_string(), Dropdown::Columns, cx));
        }
        if self.view == View::Grid {
            row2 = row2.child(segmented(
                "hw-thumb",
                &[(140u32, tr("Small")), (200, tr("Medium")), (280, tr("Large"))],
                &self.thumb,
                {
                    let ent = ent.clone();
                    move |v, cx| {
                        ent.update(cx, |hw, cx| {
                            hw.thumb = v;
                            cx.notify();
                        })
                    }
                },
                t,
            ));
        }
        let n = self.entries.len();
        let count = if self.has_more { trn!("{n}+ entry", "{n}+ entries", n) } else { trn!("{n} entry", "{n} entries", n) };
        div()
            .flex()
            .flex_col()
            .gap_2()
            .px_4()
            .py_3()
            .bg(t.bg_alt)
            .border_b_1()
            .border_color(t.border)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    // Statistics cover the whole history: no search or filters there.
                    .child(if stats { div().flex_1().child(muted(tr("Statistics for the whole history"), t)) } else { div().flex_1().min_w(px(160.0)).flex().items_center().gap_1().child(div().flex_1().min_w_0().child(search)).child(search_help("hw-search-help", self.search.read(cx).as_str(), t)) })
                    .child(segmented(
                        "hw-view",
                        &views,
                        &self.view,
                        {
                            let ent = ent.clone();
                            move |v, cx| {
                                ent.update(cx, |hw, cx| {
                                    hw.view = v;
                                    if v == View::Stats {
                                        hw.load_stats(cx);
                                    }
                                    cx.notify();
                                })
                            }
                        },
                        t,
                    ))
                    .child(icon_button("rotate-right", tr("Scan Captare Folders, Archives & Backups"), t).on_click(cx.listener(|hw, _, _, cx| hw.scan_all_sources(cx))))
                    .child(icon_button("folder", tr("Import Pictures and Videos from a Folder…"), t).on_click(|_, _, cx| crate::found_files::import(cx)))
                    .child(icon_button("history", tr("Refresh"), t).on_click(cx.listener(|hw, _, _, cx| hw.reload(cx))))
                    .when(!narrow && !stats, |d| d.child(div().text_xs().text_color(t.text_muted).child(count.clone()))),
            )
            .when(!stats, |d| d.child(row2))
            .into_any_element()
    }

    /// From / To fields of the custom date range; a field turns red while its date is
    /// not valid.
    fn date_fields(&self, t: &Theme, cx: &mut Context<Self>) -> gpui::Div {
        let field = |id: &'static str, state: &Entity<EditableTextState>, placeholder: &'static str, cx: &mut Context<Self>| {
            let text = state.read(cx).as_str().trim().to_string();
            let bad = !text.is_empty() && super::parse_date(&text).is_none();
            text_input(id)
                .state(state.downgrade())
                .placeholder(placeholder)
                .placeholder_color(t.text_muted)
                .caret_color(hsla(t.accent))
                .w(px(108.0))
                .whitespace_nowrap()
                .overflow_x_scroll()
                .px_2()
                .py(px(5.0))
                .rounded(px(t.radius))
                .border_1()
                .border_color(if bad { t.danger } else { t.border })
                .bg(t.surface)
                .text_sm()
                .text_color(t.text)
        };
        div()
            .flex()
            .items_center()
            .gap_1()
            .child(field("hw-from", &self.from_date.clone(), tr("From"), cx))
            .child(div().text_sm().text_color(t.text_muted).child("-"))
            .child(field("hw-to", &self.to_date.clone(), tr("To"), cx))
    }

    pub(super) fn list(&self, t: &Theme, width: f32, cx: &mut Context<Self>) -> gpui::AnyElement {
        // Each optional column shows when switched on and there is room for it.
        let on = |c: &str| !self.hidden_columns.iter().any(|h| h == c);
        let shown = Shown {
            window: on("window") && width >= 1350.0,
            program: on("program") && width >= 1000.0,
            url: on("url") && width >= 1150.0,
            host: on("host") && width >= 900.0,
            size: on("size") && width >= 780.0,
        };
        let sort = self.sort;
        // Column headers sort the list (Date toggles newest/oldest first).
        let header_cell = |id: &'static str, w: Option<f32>, label: String, by: Option<HistorySort>, cx: &mut Context<Self>| {
            let active = match by {
                Some(HistorySort::Newest) => matches!(sort, HistorySort::Newest | HistorySort::Oldest),
                Some(b) => b == sort,
                None => false,
            };
            let arrow = active.then(|| icon(if sort == HistorySort::Oldest || sort == HistorySort::Name { "chevron-up" } else { "chevron-down" }, t.accent, 12.0));
            let d = div()
                .id(id)
                .flex()
                .items_center()
                .gap_1()
                .text_xs()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(if active { t.text } else { t.text_muted })
                .child(div().min_w_0().truncate().child(label))
                .children(arrow)
                .when_some(by, |d, by| {
                    d.cursor_pointer().on_click(cx.listener(move |hw, _, _, cx| {
                        hw.sort = match (by, hw.sort) {
                            (HistorySort::Newest, HistorySort::Newest) => HistorySort::Oldest,
                            (HistorySort::Newest, _) => HistorySort::Newest,
                            (b, _) => b,
                        };
                        hw.reload(cx);
                    }))
                });
            match w {
                Some(w) => d.w(px(w)).flex_none(),
                None => d.flex_1().min_w_0(),
            }
        };
        let mut header = div().flex().items_center().gap_3().px_3().h(px(30.0)).border_b_1().border_color(t.border);
        header = header
            .child(div().w(px(18.0)))
            .child(header_cell("hw-h-date", Some(124.0), tr("Date").to_uppercase(), Some(HistorySort::Newest), cx))
            .child(header_cell("hw-h-name", None, tr("Name").to_uppercase(), Some(HistorySort::Name), cx))
            .child(header_cell("hw-h-type", Some(56.0), tr("Type").to_uppercase(), None, cx));
        if shown.program {
            header = header.child(header_cell("hw-h-program", Some(100.0), tr("Program").to_uppercase(), None, cx));
        }
        if shown.window {
            header = header.child(header_cell("hw-h-window", None, tr("Window Title").to_uppercase(), None, cx));
        }
        if shown.host {
            header = header.child(header_cell("hw-h-host", Some(110.0), tr("Host").to_uppercase(), None, cx));
        }
        if shown.size {
            header = header.child(header_cell("hw-h-size", Some(72.0), tr("Size").to_uppercase(), Some(HistorySort::Size), cx));
        }
        if shown.url {
            header = header.child(header_cell("hw-h-url", None, tr("URL").to_uppercase(), None, cx));
        }
        if self.entries.is_empty() {
            return div().flex().flex_col().size_full().child(header).child(self.load_more(t, cx)).into_any_element();
        }
        // Only the visible rows are built; the last row holds "Load More".
        let n = self.entries.len() + usize::from(self.has_more);
        let rows = gpui::uniform_list(
            "hw-list",
            n,
            cx.processor(move |hw: &mut HistoryWindow, range: std::ops::Range<usize>, _window, cx| {
                let t = Theme::get(cx).clone();
                range
                    .map(|i| match hw.entries.get(i).cloned() {
                        Some(e) => hw.list_row(&e, &t, shown, cx).into_any_element(),
                        None => div().w_full().h(px(32.0)).flex().items_center().justify_center().child(hw.load_more_button(&t, cx).h(px(26.0))).into_any_element(),
                    })
                    .collect::<Vec<_>>()
            }),
        )
        .track_scroll(&self.list_scroll)
        .size_full();
        // A click below the rows clears the selection.
        let rows = div().id("hw-rows").flex_1().min_h_0().flex().flex_col().child(rows).child(bar("hw-list", &self.list_scroll.0.borrow().base_handle)).on_click(cx.listener(|hw, _, _, cx| hw.clear_selection(cx)));
        div().flex().flex_col().size_full().child(header).child(rows).into_any_element()
    }

    fn list_row(&self, e: &HistoryEntry, t: &Theme, shown: Shown, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        let id = e.id;
        let sel = self.is_marked(id);
        let hover = t.surface_hover;
        let cell = |w: Option<f32>, text: String, muted: bool| {
            let d = div().truncate().text_sm().text_color(if muted { t.text_muted } else { t.text }).child(text);
            match w {
                Some(w) => d.w(px(w)).flex_none(),
                None => d.flex_1().min_w_0(),
            }
        };
        let mut r = self
            .draggable(div().id(ElementId::Name(format!("hw-row-{id}").into())), id, cx)
            .w_full()
            .flex()
            .items_center()
            .gap_3()
            .px_3()
            .h(px(32.0))
            .cursor_pointer()
            .when(sel, |d| d.bg(t.selection_bg()))
            .when(!sel, |d| d.hover(move |s| s.bg(hover)))
            .on_click(cx.listener(move |hw, ev: &gpui::ClickEvent, window, cx| {
                cx.stop_propagation();
                hw.menu.close();
                hw.dropdown = None;
                hw.focus.focus(window, cx);
                match hw.clicks.classify(id, ev.click_count(), !ev.modifiers().modified(), std::time::Instant::now()) {
                    Click::Double => {
                        hw.select(id, cx);
                        hw.open_entry(id, window, cx);
                    }
                    Click::Slow => {
                        hw.select(id, cx);
                        hw.panel_hidden = !hw.panel_hidden;
                        cx.notify();
                    }
                    Click::Single => hw.click_entry(id, &ev.modifiers(), cx),
                }
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |hw, ev: &MouseDownEvent, _, cx| {
                    // Right click inside a multi-selection acts on all of it.
                    if !hw.is_marked(id) {
                        hw.select(id, cx);
                    }
                    hw.dropdown = None;
                    hw.open_menu(id, ev.position);
                    cx.notify();
                }),
            )
            .child(div().relative().w(px(18.0)).flex_none().child(icon(if e.favorite { "star" } else { kind_icon(e.kind) }, if e.favorite { t.warning } else { t.text_muted }, 14.0)).children(self.file_alert(e.id, 12.0, t).map(|a| crate::ui::main_window::alert_corner(a, 5.0, 13.0, t))))
            .child(cell(Some(124.0), e.created.format("%Y-%m-%d %H:%M").to_string(), true))
            .child(cell(None, e.file_name.clone(), false))
            .child(cell(Some(56.0), kind_label(e.kind).into(), true));
        if shown.program {
            r = r.child(cell(Some(100.0), e.program.clone().unwrap_or_default(), true));
        }
        if shown.window {
            r = r.child(cell(None, e.window_title.clone().unwrap_or_default(), true));
        }
        if shown.host {
            r = r.child(cell(Some(110.0), e.host.clone().unwrap_or_default(), true));
        }
        if shown.size {
            r = r.child(cell(Some(72.0), e.size.map(human_size).unwrap_or_default(), true));
        }
        if shown.url {
            r = r.child(cell(None, e.best_url().unwrap_or("").to_string(), true));
        }
        r
    }

    fn set_hover_anim(&mut self, id: i64, path: Option<std::path::PathBuf>, hovered: bool, cx: &mut Context<Self>) {
        if !hovered {
            if self.hover_anim.as_ref().is_some_and(|(cur, _, _)| *cur == id) {
                self.hover_anim = None;
                cx.notify();
            }
            return;
        }
        let Some(p) = path.filter(|p| crate::ui::player::maybe_animated(p) && p.exists()) else { return };
        if self.hover_anim.as_ref().is_some_and(|(cur, _, _)| *cur == id) {
            return;
        }
        let ent = crate::ui::player::Player::open(p, false, cx);
        let sub = cx.observe(&ent, |_, _, cx| cx.notify());
        self.hover_anim = Some((id, ent, sub));
        cx.notify();
    }

    fn hover_frame(&self, id: i64, cx: &App) -> Option<std::sync::Arc<gpui::RenderImage>> {
        self.hover_anim.as_ref().filter(|(cur, _, _)| *cur == id).and_then(|(_, p, _)| p.read(cx).picture())
    }

    pub(super) fn grid(&self, t: &Theme, cx: &mut Context<Self>) -> gpui::AnyElement {
        let w = self.thumb as f32;
        // Cards are direct children of the scrolled element so keyboard selection can
        // scroll them into view.
        let mut grid = div()
            .id("hw-grid")
            // A click between the cards clears the selection.
            .on_click(cx.listener(|hw, _, _, cx| hw.clear_selection(cx)))
            .size_full().overflow_y_scroll().track_scroll(&self.grid_scroll).flex().flex_wrap().content_start().gap_3().p_4();
        for e in &self.entries {
            let id = e.id;
            let sel = self.is_marked(id);
            let has_thumb = self.grid_images.contains_key(&id);
            let is_video = crate::ui::player::is_video_entry(e.kind, &e.file_name);
            let anim_path = e.file_path.clone().filter(|p| crate::ui::player::maybe_animated(p));
            let preview: gpui::AnyElement = match (self.hover_frame(id, cx), self.grid_images.get(&id)) {
                (Some(frame), _) => img(frame).max_w_full().max_h_full().into_any_element(),
                (None, Some(p)) => img(p.clone()).max_w_full().max_h_full().into_any_element(),
                (None, None) => text_thumb(e, w * 0.62, t).unwrap_or_else(|| icon(kind_icon(e.kind), t.text_muted, 32.0).into_any_element()),
            };
            grid = grid.child(
                self.draggable(div().id(ElementId::Name(format!("hw-card-{id}").into())), id, cx)
                    .w(px(w))
                    .flex()
                    .flex_col()
                    .rounded(px(t.radius + 4.0))
                    .overflow_hidden()
                    .bg(t.surface)
                    .border_2()
                    .border_color(if sel { t.accent } else { with_alpha(t.border, 0.5) })
                    .cursor_pointer()
                    .when_some(anim_path, |d, p| {
                        d.on_hover(cx.listener(move |hw, hovered: &bool, _, cx| {
                            hw.set_hover_anim(id, (*hovered).then(|| p.clone()), *hovered, cx);
                        }))
                    })
                    .on_click(cx.listener(move |hw, ev: &gpui::ClickEvent, window, cx| {
                        cx.stop_propagation();
                        hw.menu.close();
                        hw.dropdown = None;
                        hw.focus.focus(window, cx);
                        match hw.clicks.classify(id, ev.click_count(), !ev.modifiers().modified(), std::time::Instant::now()) {
                            Click::Double => {
                                hw.select(id, cx);
                                hw.open_entry(id, window, cx);
                            }
                            Click::Slow => {
                                hw.select(id, cx);
                                hw.panel_hidden = !hw.panel_hidden;
                                cx.notify();
                            }
                            Click::Single => hw.click_entry(id, &ev.modifiers(), cx),
                        }
                    }))
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |hw, ev: &MouseDownEvent, _, cx| {
                            // Right click inside a multi-selection acts on all of it.
                            if !hw.is_marked(id) {
                                hw.select(id, cx);
                            }
                            hw.dropdown = None;
                            hw.open_menu(id, ev.position);
                            cx.notify();
                        }),
                    )
                    .child(
                        div()
                            .relative()
                            .h(px(w * 0.62))
                            .w_full()
                            .flex()
                            .items_center()
                            .justify_center()
                            .bg(t.bg_alt)
                            .child(preview)
                            .when(has_thumb && is_video, |d| d.child(crate::ui::player::video_watermark(if w < 140.0 { 16.0 } else { 22.0 })))
                            .children(type_badge(&e.file_name, w < 140.0, cx))
                            .children(self.file_alert(id, 14.0, t).map(|a| crate::ui::main_window::alert_disc(a, 5.0, 20.0))),
                    )
                    .child(
                        div()
                            .px_2()
                            .py_1p5()
                            .flex()
                            .items_center()
                            .gap_1()
                            .child(div().flex_1().min_w_0().truncate().text_xs().child(e.file_name.clone()))
                            .when(e.favorite, |d| d.child(icon("star", t.warning, 12.0))),
                    )
                    .child(div().px_2().pb_1p5().text_xs().text_color(t.text_muted).truncate().child(format!(
                        "{}{}",
                        e.created.format("%Y-%m-%d %H:%M"),
                        e.host.as_ref().map(|h| format!(" · {h}")).unwrap_or_default()
                    ))),
            );
        }
        grid.child(div().w_full().child(self.load_more(t, cx))).child(bar("hw-grid", &self.grid_scroll)).into_any_element()
    }

    pub(super) fn load_more(&self, t: &Theme, cx: &mut Context<Self>) -> gpui::AnyElement {
        if let Some(err) = &self.error {
            return div().p_8().flex().justify_center().child(div().max_w(px(560.0)).text_sm().text_color(t.danger).child(trf!("Cannot read the history: {error}", error = err))).into_any_element();
        }
        if self.entries.is_empty() && !self.loading {
            let filtered = self.host.is_some() || self.program.is_some() || self.hide_missing || self.favorites_only || self.range != Range::Any || self.kind.is_some() || !self.search.read(cx).as_str().trim().is_empty();
            let msg = match search_problem(self.search.read(cx).as_str()) {
                Some(p) => p,
                None if filtered => tr("No entries match the search or filters.").into(),
                None => tr("No history yet - captures and uploads appear here.").into(),
            };
            return div().p_8().flex().justify_center().child(muted(msg, t)).into_any_element();
        }
        if !self.has_more {
            return div().into_any_element();
        }
        div().p_3().flex().justify_center().child(self.load_more_button(t, cx)).into_any_element()
    }

    fn load_more_button(&self, t: &Theme, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        button("hw-more", if self.loading { tr("Loading…") } else { tr("Load More") }, ButtonKind::Normal, t).on_click(cx.listener(|hw, _, _, cx| {
            cx.stop_propagation();
            if !hw.loading {
                hw.fetch(hw.read, PAGE, PAGE / 2, cx);
            }
        }))
    }

    pub(super) fn stats_view(&self, t: &Theme, cx: &mut Context<Self>) -> gpui::AnyElement {
        let st = match &self.stats {
            None => return div().p_6().child(muted(tr("Loading statistics…"), t)).into_any_element(),
            Some(Err(e)) => {
                return div()
                    .p_6()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .items_start()
                    .child(div().text_sm().text_color(t.danger).child(trf!("Cannot read the history statistics: {error}", error = e)))
                    .child(button("hw-stats-retry", tr("Try Again"), ButtonKind::Normal, t).on_click(cx.listener(|hw, _, _, cx| hw.load_stats(cx))))
                    .into_any_element();
            }
            Some(Ok(st)) => st,
        };
        let bar_row = |section: &str, label: String, n: u64, max: u64| {
            let frac = if max == 0 { 0.0 } else { n as f32 / max as f32 };
            div()
                .flex()
                .items_center()
                .gap_3()
                .h(px(24.0))
                .child(div().id(ElementId::Name(format!("hw-bar-{section}-{label}").into())).w(px(140.0)).flex_none().truncate().text_sm().tooltip(text_tooltip(label.clone())).child(label))
                .child(div().flex_1().h(px(10.0)).rounded_full().bg(with_alpha(t.border, 0.4)).child(div().h_full().rounded_full().bg(t.accent).w(gpui::relative(frac.max(0.01)))))
                .child(div().w(px(48.0)).flex_none().text_right().text_sm().text_color(t.text_muted).child(n.to_string()))
        };
        let max_kind = st.by_kind.iter().map(|(_, n)| *n).max().unwrap_or(0);
        let max_host = st.by_host.iter().map(|(_, n)| *n).max().unwrap_or(0);
        let mut kinds = card(Some(tr("By Type")), t);
        if st.by_kind.is_empty() {
            kinds = kinds.child(muted(tr("No entries yet."), t));
        }
        for (k, n) in &st.by_kind {
            kinds = kinds.child(bar_row("kind", kind_label(*k).to_string(), *n, max_kind));
        }
        let mut hosts = card(Some(tr("By Host")), t);
        if st.by_host.is_empty() {
            hosts = hosts.child(muted(tr("No uploads yet."), t));
        }
        for (h, n) in st.by_host.iter().take(12) {
            hosts = hosts.child(bar_row("host", h.clone(), *n, max_host));
        }
        let max_ext = st.by_extension.iter().map(|(_, n)| *n).max().unwrap_or(0);
        let mut exts = card(Some(tr("By File Type")), t);
        if st.by_extension.is_empty() {
            exts = exts.child(muted(tr("No files yet."), t));
        }
        for (e, n) in st.by_extension.iter().take(12) {
            exts = exts.child(bar_row("ext", format!(".{e}"), *n, max_ext));
        }
        let mut programs = card(Some(tr("By Program")), t);
        if st.by_program.is_empty() {
            programs = programs.child(muted(tr("No captures of windows yet."), t));
        }
        let max_program = st.by_program.iter().map(|(_, n)| *n).max().unwrap_or(0);
        for (p, n) in st.by_program.iter().take(12) {
            programs = programs.child(bar_row("prog", p.clone(), *n, max_program));
        }
        // Last 30 days as a column chart.
        let today = Local::now().date_naive();
        let days: Vec<(chrono::NaiveDate, u64)> = (0..30)
            .rev()
            .map(|i| {
                let d = today - chrono::Duration::days(i);
                (d, st.by_day.iter().find(|(x, _)| *x == d).map(|(_, n)| *n).unwrap_or(0))
            })
            .collect();
        let max_day = days.iter().map(|(_, n)| *n).max().unwrap_or(0).max(1);
        let columns = |id: &str, bars: Vec<(String, u64)>, max: u64| {
            let mut chart = div().flex().items_end().gap(px(3.0)).h(px(120.0)).w_full();
            for (i, (tip, n)) in bars.into_iter().enumerate() {
                let h = (n as f32 / max as f32 * 110.0).max(if n > 0 { 4.0 } else { 1.0 });
                chart = chart.child(
                    div()
                        .id(ElementId::Name(format!("{id}-{i}").into()))
                        .flex_1()
                        .h(px(h))
                        .rounded_t(px(2.0))
                        .bg(if n > 0 { t.accent } else { with_alpha(t.border, 0.5) })
                        .tooltip(text_tooltip(format!("{tip} · {n}"))),
                );
            }
            chart
        };
        let day_name = |d: chrono::NaiveDate| d.format("%a %b %d").to_string();
        let chart = columns("hw-day", days.iter().map(|(d, n)| (day_name(*d), *n)).collect(), max_day);
        let ends = |a: String, b: String| div().flex().justify_between().text_xs().text_color(t.text_muted).child(a).child(b);
        let hours = columns("hw-hour", st.by_hour.iter().enumerate().map(|(h, n)| (format!("{h:02}:00"), *n)).collect(), st.by_hour.iter().copied().max().unwrap_or(0).max(1));
        let mut weekdays = card(Some(tr("By Weekday")), t);
        let max_weekday = st.by_weekday.iter().copied().max().unwrap_or(0);
        for (d, n) in picture::weekdays(today).into_iter().zip(st.by_weekday) {
            weekdays = weekdays.child(bar_row("day", d.format("%A").to_string(), n, max_weekday));
        }
        // The last 12 months, a column per week.
        let weeks = picture::weeks(&st.by_day, today);
        let most = picture::most(&weeks);
        let mut year = div().flex().gap(px(2.0)).w_full();
        for (w, week) in weeks.iter().enumerate() {
            let mut col = div().flex().flex_col().flex_1().gap(px(2.0));
            for (i, day) in week.iter().enumerate() {
                let cell = div().id(ElementId::Name(format!("hw-year-{w}-{i}").into())).w_full().h(px(12.0)).rounded(px(2.0));
                col = col.child(match day {
                    Some((d, n)) => cell.bg(if *n > 0 { with_alpha(t.accent, picture::strength(*n, most)) } else { with_alpha(t.border, 0.4) }).tooltip(text_tooltip(format!("{} · {n}", day_name(*d)))),
                    None => cell,
                });
            }
            year = year.child(col);
        }
        let (streak, longest) = st.streaks(today);
        let summary = card(None, t).child(
            div()
                .flex()
                .flex_wrap()
                .gap_8()
                .child(stat_block(st.total.to_string(), tr("Entries"), t))
                .child(stat_block(human_size(st.total_size), tr("Total Size"), t))
                .child(stat_block(st.by_host.len().to_string(), tr("Hosts"), t))
                .child(stat_block(days.iter().map(|(_, n)| n).sum::<u64>().to_string(), tr("Last 30 Days"), t))
                .child(stat_block(streak.to_string(), tr("Days in a Row"), t))
                .child(stat_block(longest.to_string(), tr("Most Days in a Row"), t))
                .child(div().flex_1())
                .child(button("hw-stats-picture", tr("Open as Picture"), ButtonKind::Normal, t).on_click(cx.listener(|hw, _, _, cx| hw.stats_picture(cx)))),
        );
        div()
            .id("hw-stats")
            .size_full()
            .p_4()
            .flex()
            .flex_col()
            .gap_3()
            .child(summary)
            .children(self.archive_stats.as_ref().map(|a| {
                card(Some(tr("Archives")), t).child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_8()
                        .child(stat_block(a.archives.to_string(), tr("Archives"), t))
                        .child(stat_block(a.files.to_string(), tr("Files in Archives"), t))
                        .child(stat_block(human_size(a.bytes), tr("Before Packing"), t))
                        .child(stat_block(human_size(a.packed), tr("Archive Size"), t))
                        .child(stat_block(a.encrypted.to_string(), tr("Encrypted"), t))
                        .child(stat_block(a.on_destinations.to_string(), tr("On Destinations"), t))
                        .when(a.missing > 0, |d| d.child(stat_block(a.missing.to_string(), tr("Moved or Deleted"), t))),
                )
            }))
            .child(
                card(Some(tr("Last 12 Months")), t).child(year).child(ends(weeks.first().and_then(|w| w[0]).map(|(d, _)| d.format("%b %Y").to_string()).unwrap_or_default(), tr("Today").into())),
            )
            .child(card(Some(tr("Last 30 Days")), t).child(chart).child(ends(days.first().map(|(d, _)| d.format("%b %d").to_string()).unwrap_or_default(), tr("Today").into())))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_3()
                    .items_start()
                    .child(div().flex_1().min_w(px(280.0)).child(card(Some(tr("By Hour")), t).child(hours).child(ends("00:00".into(), "23:00".into()))))
                    .child(div().flex_1().min_w(px(280.0)).child(weekdays))
                    .child(div().flex_1().min_w(px(280.0)).child(programs)),
            )
            .child(div().flex().flex_wrap().gap_3().items_start().child(div().flex_1().min_w(px(280.0)).child(kinds)).child(div().flex_1().min_w(px(280.0)).child(hosts)).child(div().flex_1().min_w(px(280.0)).child(exts)))
            .map(|d| scrolls("hw-stats", d))
            .into_any_element()
    }
}

fn stat_block(value: String, label: &'static str, t: &Theme) -> gpui::Div {
    div().flex().flex_col().child(div().text_xl().font_weight(gpui::FontWeight::SEMIBOLD).child(value)).child(div().text_xs().text_color(t.text_muted).child(label))
}
