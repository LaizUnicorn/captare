//! Flyout menus of the sidebar and the history context menu.

use super::*;

impl MainWindow {
    /// The Tools flyout: the groups side by side.
    pub(super) fn tools_menu(&self, cx: &App) -> Vec<MenuItem> {
        use crate::menu_model::{menu_item, tool_groups, tools};
        let mut cols = vec![Vec::new(), Vec::new(), Vec::new()];
        for (g, col) in tool_groups().iter().zip([0, 0, 1, 2, 2]) {
            cols[col].push(MenuItem::header(g.name));
            cols[col].extend(tools(g, cx).into_iter().map(menu_item));
        }
        vec![MenuItem::Columns(cols)]
    }

    /// ShareX-style history context menu. Entries whose data is missing are omitted.
    /// The entries the menu of card `id` is for: every selected one when it is among them.
    pub(super) fn menu_entries(&mut self, id: i64, cx: &App) -> Vec<HistoryEntry> {
        let ids = if self.marked.contains(&id) { self.marked.iter().copied().collect() } else { [id].into() };
        self.entries_of(&ids, cx)
    }

    pub(super) fn history_menu(&mut self, id: i64, cx: &mut Context<Self>) -> Option<Vec<MenuItem>> {
        let entries = self.menu_entries(id, cx);
        if entries.is_empty() {
            return None;
        }
        let ids: Vec<i64> = entries.iter().map(|e| e.id).collect();
        let files: Vec<(i64, Option<PathBuf>)> = entries.iter().map(|e| (e.id, e.file_path.clone().filter(|p| p.exists()))).collect();

        let fav = !entries.iter().all(|e| e.favorite);
        let ids2 = ids.clone();
        let favorite = MenuItem::action(if fav { tr("Add to Favorites") } else { tr("Remove from Favorites") }, move |_, cx| {
            let (hist, ids) = (AppState::get(cx).history.clone(), ids2.clone());
            cx.spawn(async move |cx| {
                cx.background_spawn(async move {
                    if let Ok(h) = hist.lock()
                        && let Err(e) = ids.iter().try_for_each(|id| h.set_favorite(*id, fav))
                    {
                        log::error!("history: {e:#}");
                    }
                })
                .await;
                cx.update(refresh_history);
            })
            .detach();
        })
        .icon("star");

        let mut delete = vec![
            MenuItem::action(tr("Remove from History"), move |_, cx| delete_entries(ids.iter().map(|id| (*id, None)).collect(), cx)).icon("close").shortcut(Some("Del")),
        ];
        if files.iter().any(|(_, f)| f.is_some()) {
            let confirm = self.delete_confirm;
            let ent = cx.entity();
            delete.push(
                MenuItem::action(if confirm { tr("Click Again to Confirm") } else { tr("Delete File and Remove from History") }, move |_, cx| {
                    if confirm {
                        delete_entries(files.clone(), cx);
                    } else {
                        ent.update(cx, |mw, _| mw.delete_confirm = true);
                    }
                })
                .icon("trash")
                .shortcut(Some("Shift+Del"))
                .danger(true)
                .keep_open(!confirm),
            );
        }
        Some(crate::ui::entry_menu::items(entries, vec![favorite], delete, cx))
    }

    /// The keys of the history menu, on the entry whose menu or preview is open, else on
    /// the selected ones. True when `k` was one of them.
    pub(super) fn history_key(&mut self, ev: &gpui::KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.page != Page::History {
            return false;
        }
        let k = &ev.keystroke;
        let previewed = self.preview.and_then(|i| self.history.ids().get(i)).copied();
        let entries = match (self.menu.open.clone(), previewed) {
            (Some(MenuKey::History(id)), _) => self.menu_entries(id, cx),
            (Some(_), _) => return false,
            (None, Some(id)) => self.entries_of(&[id].into(), cx),
            (None, None) => self.entries_of(&self.marked.iter().copied().collect(), cx),
        };
        if entries.is_empty() {
            return false;
        }
        let m = &k.modifiers;
        let done = if k.key == "delete" && !m.control && !m.alt && !m.platform && previewed.is_none() {
            if ev.is_held {
                // One question, and one answer, for each press.
            } else if m.shift {
                ask_delete_files(entries, window, cx);
            } else {
                delete_entries(entries.iter().map(|e| (e.id, None)).collect(), cx);
            }
            true
        } else {
            crate::ui::entry_menu::Key::of(k).is_some_and(|key| crate::ui::entry_menu::run(key, &entries, cx))
        };
        if done {
            self.menu.close();
            cx.notify();
        }
        done
    }

    /// Ctrl+click adds or removes a card, Shift+click selects up to it from the last one.
    pub(super) fn mark(&mut self, id: i64, shift: bool, window: &mut Window, cx: &mut Context<Self>) {
        let pos = |id: i64| self.history.position(id);
        if shift && let (Some(a), Some(b)) = (self.marked.last().copied().and_then(pos), pos(id)) {
            // The card clicked first stays last, so another Shift+click starts there again.
            let ids = self.history.ids();
            let anchor = ids[a];
            self.marked = ids[a.min(b)..=a.max(b)].iter().copied().filter(|x| *x != anchor).chain([anchor]).collect();
        } else if let Some(i) = self.marked.iter().position(|x| *x == id) {
            self.marked.remove(i);
        } else {
            self.marked.push(id);
        }
        self.focus.focus(window, cx);
        cx.notify();
    }
}

/// Shift+Delete: ask, then delete the files and their entries.
fn ask_delete_files(entries: Vec<HistoryEntry>, window: &mut Window, cx: &mut App) {
    let files: Vec<(i64, Option<PathBuf>)> = entries.iter().map(|e| (e.id, e.file_path.clone())).collect();
    let names = entries.iter().take(10).map(|e| e.file_name.clone()).collect::<Vec<_>>().join("\n");
    let names = if entries.len() > 10 { format!("{names}\n…") } else { names };
    let names = format!("{names}\n\n{}", crate::deleting::consequence(AppState::config(cx).general.delete_to_trash));
    let question = trn!("Delete {n} file from disk?", "Delete {n} files from disk?", entries.len());
    let answer = window.prompt(gpui::PromptLevel::Warning, &question, Some(&names), &[tr("Delete"), tr("Cancel")], cx);
    cx.spawn(async move |cx| {
        if answer.await.ok() == Some(0) {
            cx.update(|cx| delete_entries(files, cx));
        }
    })
    .detach();
}
