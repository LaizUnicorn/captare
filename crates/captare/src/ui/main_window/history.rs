//! The history page: thumbnail grid, cards and the full-size preview (lightbox).

use super::*;

/// Smallest history card width; cards grow to fill the row.
const CARD_MIN_W: f32 = 188.0;
const CARD_GAP: f32 = 16.0;
/// Horizontal padding of the page (`p_6` on both sides) plus room for the scrollbar.
const HISTORY_PAGE_PAD: f32 = 48.0 + 12.0;
/// Height of a card's name line below the thumbnail (`gap_1` + `text_sm` line).
const CARD_LABEL_H: f32 = 4.0 + 20.0;

/// A file that is only on a destination, being loaded for the preview.
pub(super) enum Linked {
    Loading,
    Ready(std::path::PathBuf),
    Failed(String),
}

/// The largest file loaded from a link.
const MAX_LINKED: u64 = 2 << 30;

/// Download `url` into the private folder that is emptied at every start.
fn fetch_link(id: i64, url: &str, name: &str, settings: &captare_core::config::UploadSettings) -> anyhow::Result<std::path::PathBuf> {
    use captare_upload::http::{Http, Monitor, Request};
    let dir = crate::archiving::scratch_dir().join("links").join(id.to_string());
    captare_core::fsutil::ensure_private_dir(&dir)?;
    let path = dir.join(captare_core::fsutil::sanitize_file_name(name));
    if path.is_file() {
        return Ok(path);
    }
    let mon = Monitor { progress: &|_, _| {}, cancel: &Default::default() };
    Http::new(settings)?.download(Request::get(url), &mon, &path, MAX_LINKED)?;
    if is_web_page(&path)? {
        let _ = std::fs::remove_file(&path);
        anyhow::bail!(tr("the link leads to a web page, not to the file itself"));
    }
    Ok(path)
}

fn is_web_page(path: &std::path::Path) -> std::io::Result<bool> {
    use std::io::Read as _;
    let mut start = Vec::new();
    std::fs::File::open(path)?.take(512).read_to_end(&mut start)?;
    let start = String::from_utf8_lossy(&start).trim_start_matches('\u{feff}').trim_start().to_ascii_lowercase();
    Ok(start.starts_with("<!doctype html") || start.starts_with("<html") || start.starts_with("<head"))
}

/// Columns and card width that fill `avail` logical pixels.
fn grid_columns(avail: f32) -> (usize, f32) {
    let avail = avail.max(CARD_MIN_W);
    let cols = (((avail + CARD_GAP) / (CARD_MIN_W + CARD_GAP)).floor() as usize).max(1);
    (cols, (avail - CARD_GAP * (cols - 1) as f32) / cols as f32)
}

impl MainWindow {
    /// Minimal history card: thumbnail (click to preview) and file name. Every action is
    /// in the right-click menu (also reachable from the "⋯" button shown on hover).
    pub(super) fn history_card(&self, e: &HistoryEntry, i: usize, thumb_h: f32, t: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let id = e.id;
        let thumb = self.thumbs.get(&id).cloned();
        let kind_icon = match e.kind {
            EntryKind::Image => "image",
            EntryKind::Video => "video",
            EntryKind::Text => "text",
            EntryKind::Url => "link",
            EntryKind::File => "file",
        };
        let menu_open = self.menu.open == Some(MenuKey::History(id));
        let marked = self.marked.contains(&id);
        let group: SharedString = format!("hcard-{id}").into();
        let accent = t.accent;
        div()
            .id(ElementId::Name(format!("hist-{id}").into()))
            .group(group.clone())
            .min_w_0()
            .flex()
            .flex_col()
            .gap_1()
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |mw, ev: &gpui::MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    mw.open_history_menu(id, ev.position, window, cx);
                }),
            )
            .child(
                div()
                    .id(ElementId::Name(format!("hist-thumb-{id}").into()))
                    .relative()
                    .h(px(thumb_h))
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(t.radius + 2.0))
                    .overflow_hidden()
                    .bg(t.bg_alt)
                    .border_1()
                    .border_color(if menu_open || marked { accent } else { with_alpha(t.border, 0.6) })
                    .when(marked, |d| d.border_2())
                    // Highlight while the pointer is anywhere on the card, the "⋯" button included.
                    .group_hover(group.clone(), move |s| s.border_color(accent))
                    .cursor_pointer()
                    .on_click(cx.listener(move |mw, ev: &gpui::ClickEvent, window, cx| {
                        let m = ev.modifiers();
                        if m.control || m.platform || m.shift {
                            mw.mark(id, m.shift, window, cx);
                        } else {
                            mw.marked.clear();
                            mw.open_preview(i, window, cx);
                        }
                    }))
                    .child(match thumb {
                        Some(thumb) => img(thumb).max_w_full().max_h_full().into_any_element(),
                        None => icon(kind_icon, t.text_muted, 32.0).into_any_element(),
                    })
                    .when(e.favorite, |d| {
                        // On a dark disc so it stays visible on any thumbnail.
                        d.child(
                            div()
                                .absolute()
                                .top(px(5.0))
                                .left(px(5.0))
                                .size(px(22.0))
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded_full()
                                .bg(with_alpha(gpui::rgb(0x000000), 0.55))
                                .child(icon("star", t.warning, 14.0)),
                        )
                    })
                    .child(
                        div()
                            .id(ElementId::Name(format!("hist-more-{id}").into()))
                            .absolute()
                            .top(px(4.0))
                            .right(px(4.0))
                            .size(px(26.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(t.radius))
                            .bg(with_alpha(t.bg, 0.92))
                            .border_1()
                            .border_color(t.border)
                            .opacity(if menu_open { 1.0 } else { 0.0 })
                            .group_hover(group, |s| s.opacity(1.0))
                            .cursor_pointer()
                            .tooltip(tooltip_text(tr("More Actions")))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |mw, ev: &gpui::MouseDownEvent, window, cx| {
                                    cx.stop_propagation();
                                    mw.open_history_menu(id, ev.position, window, cx);
                                }),
                            )
                            .child(icon("more", t.text, 16.0)),
                    ),
            )
            .child(
                div()
                    .id(ElementId::Name(format!("hist-name-{id}").into()))
                    .px_1()
                    .text_sm()
                    .truncate()
                    .text_color(if menu_open || marked { t.accent } else { t.text })
                    .tooltip(text_tooltip(e.file_name.clone()))
                    .child(e.file_name.clone()),
            )
    }

    pub(super) fn page_history(&mut self, t: &Theme, window: &mut Window, cx: &mut Context<Self>) -> gpui::Div {
        let (search_state, search_el) = text_field(ElementId::Name("history-search".into()), String::new(), tr("Search file names, links and tags"), window, cx);
        let search = search_state.read(cx).as_str().to_string();
        let typed = search.clone();
        thread_local! { static LAST: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) }; }
        let changed = LAST.with(|l| {
            let mut l = l.borrow_mut();
            let changed = *l != search;
            if changed {
                l.clone_from(&search);
            }
            changed
        });
        if self.history_dirty || changed {
            if changed {
                self.history_scroll.scroll_to_item(0, gpui::ScrollStrategy::Top);
            }
            self.load_history(cx, search);
        }
        let ent = cx.entity();
        let kinds: [(Option<EntryKind>, &str); 6] = [
            (None, tr("All")),
            (Some(EntryKind::Image), tr("Images")),
            (Some(EntryKind::Video), tr("Videos")),
            (Some(EntryKind::File), tr("Files")),
            (Some(EntryKind::Text), tr("Text")),
            (Some(EntryKind::Url), tr("URLs")),
        ];
        // Fill the page width: as many columns as fit at the minimum card width, each
        // stretched to share the leftover space; thumbnails keep a 3:2 shape. Only the
        // visible rows are built (uniform list), so long histories stay fast.
        let (cols, card_w) = grid_columns(f32::from(window.viewport_size().width) - SIDEBAR_W - HISTORY_PAGE_PAD);
        let thumb_h = (card_w * 0.66).round();
        let rows = self.history.len().div_ceil(cols);
        let grid = gpui::uniform_list(
            "history-grid",
            rows,
            cx.processor(move |mw: &mut MainWindow, range: std::ops::Range<usize>, _window, cx| {
                let t = Theme::get(cx).clone();
                range
                    .map(|r| {
                        let mut row = div().w_full().pr(px(12.0)).flex().gap(px(CARD_GAP)).pb(px(CARD_GAP)).h(px(thumb_h + CARD_LABEL_H + CARD_GAP));
                        for c in 0..cols {
                            let i = r * cols + c;
                            row = row.child(match mw.history.get(i).cloned() {
                                Some(e) => div().flex_1().min_w_0().child(mw.history_card(&e, i, thumb_h, &t, cx)),
                                None => div().flex_1().min_w_0(),
                            });
                        }
                        row
                    })
                    .collect::<Vec<_>>()
            }),
        )
        .track_scroll(&self.history_scroll)
        .flex_1()
        .min_h_0();
        let filtered = !self.history_search.trim().is_empty() || self.history_kind.is_some();
        let empty = (self.history.is_empty() && !self.history_loading).then(|| match &self.history_error {
            Some(err) => div().py_12().flex().justify_center().child(div().max_w(px(560.0)).text_sm().text_color(t.danger).child(trf!("Cannot read the history: {error}", error = err))),
            None => div().py_12().flex().justify_center().child(muted(
                match search_problem(&self.history_search) {
                    Some(p) => p,
                    None if filtered => tr("No entries match the search or filter.").into(),
                    None => tr("Nothing here yet - your captures and uploads will appear here.").into(),
                },
                t,
            )),
        });
        let nothing_to_clear = self.history.is_empty() && !filtered && !self.history_loading;
        let count = (!self.history.is_empty()).then(|| {
            let n = self.history.len();
            muted(trn!("{n} entry", "{n} entries", n), t)
        });
        div()
            .size_full()
            .p_6()
            .when(crate::ui::csd::client(window).is_some(), |d| d.pt(px(PAGE_TOP)))
            .pr(px(12.0))
            .flex()
            .flex_col()
            .gap_3()
            .child(div().flex().items_center().gap_3().pr(px(12.0)).child(heading(tr("Home"), t)).children(count).child(div().flex_1()).child(
                button("clear-history", tr("Clear History"), ButtonKind::Danger, t).when(nothing_to_clear, |b| b.opacity(0.5)).on_click(cx.listener(|_, _, _, cx| {
                    let hist = AppState::get(cx).history.clone();
                    cx.spawn(async move |mw, cx| {
                        let h2 = hist.clone();
                        let n = cx
                            .background_spawn(async move { h2.lock().ok().and_then(|h| h.count().inspect_err(|e| log::error!("cannot count the history: {e:#}")).ok()).unwrap_or(0) })
                            .await;
                        if n == 0 {
                            log::info!("clear history: nothing to clear");
                            return;
                        }
                        let answer = crate::ui::confirm::ask(
                            crate::ui::confirm::Confirm {
                                title: tr("Clear History").into(),
                                heading: tr("Clear the entire history?").into(),
                                message: trn!(
                                    "This removes {n} entry from the history list, along with its thumbnail and links. Files on disk and uploaded files are not deleted. This cannot be undone.",
                                    "This removes all {n} entries from the history list, along with their thumbnails and links. Files on disk and uploaded files are not deleted. This cannot be undone.",
                                    n
                                ),
                                details: Vec::new(),
                                changes: Vec::new(),
                                confirm: tr("Clear History").into(),
                                cancel: tr("Cancel").into(),
                                danger: true,
                                checkbox: None,
                            },
                            cx,
                        )
                        .await;
                        if !answer.confirmed {
                            return;
                        }
                        // Entries and thumbnails only: files on disk stay.
                        let r = cx
                            .background_spawn(async move {
                                hist.lock().map_err(|_| anyhow::anyhow!("the history database is unavailable"))?.clear()?;
                                crate::pipeline::remove_all_thumbnails();
                                anyhow::Ok(())
                            })
                            .await;
                        let _ = mw.update(cx, |mw, cx| {
                            if let Err(e) = r {
                                crate::pipeline::error(tr("Cannot clear the history"), &e, cx);
                                mw.notice = Some((Page::History, trf!("Cannot clear the history: {error}", error = format!("{e:#}")), true));
                            } else {
                                log::info!("history cleared ({n} entries)");
                            }
                            mw.close_preview();
                            mw.history.clear();
                            refresh_history(cx);
                        });
                    })
                    .detach();
                })),
            ))
            .child(div().flex().flex_wrap().gap_3().items_center().pr(px(12.0)).child(div().flex_1().min_w(px(220.0)).flex().items_center().gap_1().child(div().flex_1().min_w_0().child(search_el)).child(search_help("history-search-help", &typed, t))).child(segmented(
                "hkind",
                &kinds,
                &self.history_kind,
                move |k, cx| {
                    ent.update(cx, |mw, cx| {
                        mw.history_kind = k;
                        mw.history_dirty = true;
                        mw.history_scroll.scroll_to_item(0, gpui::ScrollStrategy::Top);
                        cx.notify();
                    })
                },
                t,
            )))
            .children(self.notice_el(t, cx).map(|n| n.mr(px(12.0)).mb_0()))
            .children(empty)
            .child(grid)
            .child(crate::ui::scroll::bar("history-grid", &self.history_scroll.0.borrow().base_handle))
    }

    pub(super) fn step_preview(&mut self, d: i64) {
        if let Some(i) = self.preview {
            let n = self.history.len() as i64;
            if n > 0 {
                self.preview = Some(((i as i64 + d).rem_euclid(n)) as usize);
                self.view.reset();
            }
        }
    }

    /// The player of the previewed `file`, opened when another one was shown before.
    fn player_for(&mut self, file: Option<&std::path::Path>, cx: &mut Context<Self>) -> Option<gpui::Entity<crate::ui::player::Player>> {
        if self.player.as_ref().map(|p| p.read(cx).path().to_path_buf()).as_deref() != file {
            self.player = file.map(|f| crate::ui::player::Player::open(f.to_path_buf(), true, cx));
        }
        self.player.clone()
    }

    /// For a picture or video that is no longer on this computer: a button that gets it from
    /// its archive or its link (only on request: nothing is contacted by just looking).
    fn only_linked(&mut self, e: &HistoryEntry, here: bool, t: &Theme, cx: &mut Context<Self>) -> Option<gpui::Div> {
        if here || !matches!(e.kind, EntryKind::Image | EntryKind::Video) {
            return None;
        }
        let id = e.id;
        let at = || div().absolute().bottom(px(16.0)).left_0().right_0().flex().flex_col().items_center().gap_2().text_sm().text_color(gpui::rgb(0xeeeeee));
        if crate::ui::archive_window::is_archived(id, cx) {
            return Some(at().child(button("lb-archived", tr("Open from Archive"), ButtonKind::Primary, t).on_click(cx.listener(move |mw, _, _, cx| {
                cx.stop_propagation();
                mw.close_preview();
                crate::ui::archive_window::open_history_entry(id, cx);
                cx.notify();
            }))));
        }
        let url = e.url.clone().filter(|u| u.starts_with("https://") || u.starts_with("http://"))?;
        let name = e.file_name.clone();
        let load = button("lb-load", tr("Load from Link"), ButtonKind::Primary, t).on_click(cx.listener(move |mw, _, _, cx| {
            cx.stop_propagation();
            mw.load_link(id, url.clone(), name.clone(), cx);
        }));
        Some(match self.linked.get(&id) {
            Some(Linked::Loading) => at().child(tr("Loading…")),
            Some(Linked::Failed(err)) => at().child(div().max_w(px(640.0)).px_3().py_2().rounded(px(6.0)).bg(with_alpha(gpui::rgb(0x000000), 0.8)).text_color(gpui::rgb(0xffb4b4)).child(err.clone())).child(load),
            _ => at().child(load),
        })
    }

    fn load_link(&mut self, id: i64, url: String, name: String, cx: &mut Context<Self>) {
        self.linked.insert(id, Linked::Loading);
        let settings = AppState::config(cx).upload.clone();
        cx.spawn(async move |this, cx| {
            let got = cx.background_spawn(async move { fetch_link(id, &url, &name, &settings) }).await;
            let _ = this.update(cx, |mw, cx| {
                let state = match got {
                    Ok(p) => Linked::Ready(p),
                    Err(e) => {
                        crate::trail::error("cannot load a file from its link", &e);
                        Linked::Failed(trf!("Cannot load it: {error}", error = format!("{e:#}")))
                    }
                };
                mw.linked.insert(id, state);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Full-window preview of a history entry, with previous/next arrows (ShareX style).
    pub(super) fn lightbox(&mut self, i: usize, e: HistoryEntry, sf: f32, t: &Theme, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let n = self.history.len();
        let file = e.file_path.clone().filter(|p| p.exists());
        let linked = match self.linked.get(&e.id) {
            Some(Linked::Ready(p)) => Some(p.clone()),
            _ => None,
        };
        // What is shown: the file, or what its link gave when it is only on a destination.
        let source = file.clone().or(linked);
        let thumb = Some(crate::pipeline::thumbnail_path(e.id)).filter(|t| t.exists());
        let player = self.player_for(source.as_deref().filter(|p| crate::ui::player::plays(p)), cx);
        let (picture, size, still, moves, playing, failed) = match &player {
            Some(p) => {
                let p = p.read(cx);
                (p.picture(), p.size(), p.is_still(), p.has_controls(), p.is_playing(), p.error().map(str::to_string))
            }
            None => (None, None, true, false, false, None),
        };
        let image_path = match (e.kind, &source) {
            _ if picture.is_some() => source.clone(),
            // Almost every PNG is a still: no need to wait for the answer.
            (EntryKind::Image, Some(f)) if still || f.extension().is_some_and(|x| x.eq_ignore_ascii_case("png")) => Some(f.clone()),
            _ => thumb,
        };
        // A thumbnail stands in at the full size, so nothing jumps when the playing starts.
        let size = size.filter(|_| image_path.is_some());
        let arrow = |id: &'static str, ic: &'static str, d: i64, cx: &mut Context<Self>| {
            div()
                .id(id)
                .size(px(52.0))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .rounded_full()
                .bg(with_alpha(gpui::rgb(0x000000), 0.45))
                .hover(|s| s.bg(with_alpha(gpui::rgb(0x000000), 0.7)))
                .cursor_pointer()
                .child(icon(ic, gpui::rgb(0xffffff), 28.0))
                .on_click(cx.listener(move |mw, _, _, cx| {
                    mw.step_preview(d);
                    cx.stop_propagation();
                    cx.notify();
                }))
        };
        let zoomable = image_path.is_some();
        let center: gpui::AnyElement = match image_path {
            Some(p) => self.zoomable_image(p, picture, size, sf, cx),
            None => div()
                .flex()
                .flex_col()
                .items_center()
                .gap_2()
                .child(icon(
                    match e.kind {
                        EntryKind::Video => "video",
                        EntryKind::Text => "text",
                        EntryKind::Url => "link",
                        _ => "file",
                    },
                    gpui::rgb(0xdddddd),
                    64.0,
                ))
                .child(div().max_w(px(640.0)).px_4().text_center().text_color(gpui::rgb(0xdddddd)).child(e.file_name.clone()))
                .into_any_element(),
        };
        let zoom_controls = self.zoom_controls(cx);
        let only_linked = self.only_linked(&e, source.is_some(), t, cx);
        let f_open = file.clone();
        let f_edit = file.clone().filter(|_| e.kind == EntryKind::Image);
        let url = e.best_url().map(str::to_string);
        let url2 = url.clone();
        let no_file = file.is_none();
        let meta = [
            Some(e.created.format("%Y-%m-%d %H:%M").to_string()),
            e.width.zip(e.height).map(|(w, h)| format!("{w} × {h}")),
            e.size.map(human_size),
            Some(trf!("{index} of {count}", index = i + 1, count = n)),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join("  ·  ");
        div()
            .id("lightbox")
            .size_full()
            .flex()
            .flex_col()
            .bg(with_alpha(gpui::rgb(0x000000), 0.88))
            .cursor_pointer()
            // Clicking anywhere in the preview (except the controls) closes it; when
            // zoomed in, clicks on the image (and drags) don't.
            .on_click(cx.listener(|mw, ev: &gpui::ClickEvent, _, cx| {
                let dragged = std::mem::take(&mut mw.view.dragged);
                if !dragged
                    && mw.view.hits_image(ev.position())
                    && let Some(p) = mw.player.clone().filter(|p| p.read(cx).has_controls())
                {
                    return p.update(cx, |p, cx| p.toggle(cx));
                }
                if dragged || (mw.view.is_zoomed_in() && mw.view.hits_image(ev.position())) {
                    return;
                }
                mw.close_preview();
                cx.notify();
            }))
            .child(
                // The image uses the whole area (zoomed images pan under the arrows);
                // the fitted size keeps clear of them (see `zoom::FIT_MARGIN`).
                div()
                    .flex_1()
                    .min_h_0()
                    .relative()
                    .child(div().absolute().inset_0().flex().items_center().justify_center().child(center))
                    .when(moves && !playing, |d| d.child(crate::ui::player::play_badge(40.0)))
                    .children(failed.map(|f| {
                        div().absolute().bottom(px(12.0)).left_0().right_0().flex().justify_center().child(div().max_w(px(640.0)).px_3().py_2().rounded(px(6.0)).bg(with_alpha(gpui::rgb(0x000000), 0.8)).text_sm().text_color(gpui::rgb(0xffb4b4)).child(f))
                    }))
                    .children(only_linked)
                    .child(div().absolute().left(px(16.0)).top_0().bottom_0().flex().items_center().child(arrow("lb-prev", "chevron-left", -1, cx)))
                    .child(div().absolute().right(px(16.0)).top_0().bottom_0().flex().items_center().child(arrow("lb-next", "chevron-right", 1, cx))),
            )
            .children(player.filter(|_| moves).map(|p| div().id("lb-player").px_4().pt_2().bg(with_alpha(gpui::rgb(0x000000), 0.5)).cursor_default().on_click(|_, _, cx| cx.stop_propagation()).child(p)))
            .child(
                div()
                    .id("lb-bar")
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_3()
                    .px_4()
                    .py_2()
                    .bg(with_alpha(gpui::rgb(0x000000), 0.5))
                    .text_color(gpui::rgb(0xeeeeee))
                    .on_click(|_, _, cx| cx.stop_propagation())
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .child(div().id("lb-name").truncate().text_sm().tooltip(text_tooltip(e.file_name.clone())).child(e.file_name.clone()))
                            .child(div().text_xs().text_color(gpui::rgb(0xaaaaaa)).child(meta)),
                    )
                    .when(zoomable, |d| d.child(zoom_controls))
                    .when_some(f_open, |d, f| {
                        d.child(button("lb-open", tr("Open"), ButtonKind::Normal, t).on_click(move |_, _, cx| AppState::get(cx).commands.send(Command::OpenPath { path: f.clone() })))
                    })
                    .when_some(f_edit, |d, f| {
                        d.child(
                            button("lb-edit", tr("Annotate"), ButtonKind::Normal, t).on_click(move |_, _, cx| AppState::get(cx).commands.send(Command::EditImage { path: f.clone() })),
                        )
                    })
                    .when_some(url.filter(|_| no_file), |d, u| {
                        d.child(button("lb-open-url", tr("Open Link"), ButtonKind::Normal, t).on_click(move |_, _, cx| AppState::get(cx).commands.send(Command::OpenUrl { url: u.clone() })))
                    })
                    .when_some(url2, |d, u| {
                        d.child(
                            button("lb-copy", tr("Copy Link"), ButtonKind::Normal, t).on_click(move |_, _, cx| AppState::get(cx).commands.send(Command::CopyText { text: u.clone() })),
                        )
                    })
                    .child(button("lb-close", tr("Close"), ButtonKind::Primary, t).on_click(cx.listener(|mw, _, _, cx| {
                        mw.close_preview();
                        cx.notify();
                    }))),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn web_pages_are_not_taken_for_the_file() {
        let t = tempfile::tempdir().unwrap();
        let is = |b: &[u8]| {
            let p = t.path().join("f");
            std::fs::write(&p, b).unwrap();
            is_web_page(&p).unwrap()
        };
        assert!(is(b"\n <!DOCTYPE html><html>") && is("\u{feff}<html lang=en>".as_bytes()));
        assert!(!is(b"GIF89a") && !is(b"<svg xmlns=...>") && !is(b""));
    }

    #[test]
    fn grid_fills_the_width() {
        let (cols, w) = grid_columns(900.0);
        assert_eq!(cols, 4);
        assert!(w >= CARD_MIN_W);
        assert!((w * 4.0 + CARD_GAP * 3.0 - 900.0).abs() < 0.01);
        // Narrower than one card: a single card of the minimum width.
        assert_eq!(grid_columns(50.0), (1, CARD_MIN_W));
    }
}
