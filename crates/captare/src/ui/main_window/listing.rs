//! The entries Home lists: the ids of all of them, and the entries themselves only around the
//! rows on screen, so a history of a million entries takes megabytes, not gigabytes.

use super::*;
use std::collections::{HashMap, HashSet};
use std::ops::Range;

/// Entries kept loaded at least, besides those around the rows on screen.
const KEEP: usize = 2_000;
/// Loaded on each side of the rows on screen, at least.
const MARGIN: usize = 60;

#[derive(Default)]
pub(super) struct Listing {
    ids: Vec<i64>,
    loaded: HashMap<i64, HistoryEntry>,
    /// Asked for already: an entry removed meanwhile isn't asked for again and again.
    asked: HashSet<i64>,
    /// Entries are being read.
    reading: bool,
    /// The rows drawn last.
    drawn: Range<usize>,
}

impl Listing {
    pub(super) fn new(ids: Vec<i64>, entries: Vec<HistoryEntry>, drawn: Range<usize>) -> Listing {
        Listing { asked: entries.iter().map(|e| e.id).collect(), loaded: entries.into_iter().map(|e| (e.id, e)).collect(), ids, reading: false, drawn }
    }

    pub(super) fn len(&self) -> usize {
        self.ids.len()
    }

    pub(super) fn is_empty(&self) -> bool {
        self.ids.is_empty()
    }

    pub(super) fn ids(&self) -> &[i64] {
        &self.ids
    }

    pub(super) fn position(&self, id: i64) -> Option<usize> {
        self.ids.iter().position(|x| *x == id)
    }

    /// The entry at `i`, when it is loaded.
    pub(super) fn get(&self, i: usize) -> Option<&HistoryEntry> {
        self.loaded.get(self.ids.get(i)?)
    }

    /// The loaded entries in `range`.
    pub(super) fn in_range(&self, range: Range<usize>) -> impl Iterator<Item = &HistoryEntry> {
        self.ids.get(range).unwrap_or_default().iter().filter_map(|id| self.loaded.get(id))
    }

    pub(super) fn drawn(&self) -> Range<usize> {
        self.drawn.clone()
    }
}

/// `range` and as much again before and after it, within `len` entries.
pub(super) fn around(range: &Range<usize>, len: usize) -> Range<usize> {
    let margin = range.len().max(MARGIN);
    range.start.saturating_sub(margin).min(len)..(range.end + margin).min(len)
}

impl MainWindow {
    /// Scroll Home to its first entry (another search or filter was chosen).
    pub(super) fn home_to_top(&mut self) {
        self.history_scroll.scroll_to_item(0, gpui::ScrollStrategy::Top);
        self.history.drawn = 0..0;
    }

    /// The entries with these ids, in the order they are listed. Those not loaded are read now.
    pub(super) fn entries_of(&mut self, ids: &HashSet<i64>, cx: &App) -> Vec<HistoryEntry> {
        // One entry is the usual case: no need to go through the list.
        let ordered: Vec<i64> = if ids.len() < 2 { ids.iter().copied().collect() } else { self.history.ids.iter().copied().filter(|id| ids.contains(id)).collect() };
        let missing: Vec<i64> = ordered.iter().copied().filter(|id| !self.history.loaded.contains_key(id)).collect();
        if !missing.is_empty() {
            let read = AppState::get(cx).history.lock().map_err(|_| anyhow::anyhow!("the history database is unavailable")).and_then(|h| Ok(h.entries(&missing)?));
            match read {
                Ok(entries) => self.history.loaded.extend(entries.into_iter().map(|e| (e.id, e))),
                Err(e) => log::error!("history: {e:#}"),
            }
        }
        ordered.iter().filter_map(|id| self.history.loaded.get(id).cloned()).collect()
    }

    /// The previewed entry and its place in the list.
    pub(super) fn previewed(&mut self, cx: &App) -> Option<(usize, HistoryEntry)> {
        let i = self.preview?;
        let id = *self.history.ids.get(i)?;
        self.entries_of(&HashSet::from([id]), cx).pop().map(|e| (i, e))
    }

    /// Read the entries around the rows on screen (`range`) that aren't loaded, off the UI
    /// thread, and let go of those far away.
    pub(super) fn load_around(&mut self, range: Range<usize>, cx: &mut Context<Self>) {
        let len = self.history.len();
        let range = range.start.min(len)..range.end.min(len);
        let near = around(&range, len);
        self.history.drawn = range.clone();
        // Before the end of what is loaded is reached, not at every row.
        let half = near.start.midpoint(range.start)..range.end.midpoint(near.end).min(near.end);
        if len == 0 || self.history.reading || self.history.ids[half].iter().all(|id| self.history.asked.contains(id)) {
            return;
        }
        let missing: Vec<i64> = self.history.ids[near].iter().copied().filter(|id| !self.history.asked.contains(id)).collect();
        self.history.asked.extend(&missing);
        self.history.reading = true;
        let load = self.history_load;
        let hist = AppState::get(cx).history.clone();
        cx.spawn(async move |this, cx| {
            let read = cx
                .background_spawn(async move { anyhow::Ok(hist.lock().map_err(|_| anyhow::anyhow!("the history database is unavailable"))?.entries(&missing)?) })
                .await;
            let _ = this.update(cx, |mw, cx| {
                if mw.history_load != load {
                    return;
                }
                mw.history.reading = false;
                match read {
                    Ok(entries) => mw.history.loaded.extend(entries.into_iter().map(|e| (e.id, e))),
                    Err(e) => log::error!("history: {e:#}"),
                }
                mw.let_go();
                cx.notify();
            });
        })
        .detach();
    }

    /// Drop the entries (and what was looked up for them) that are far from the rows on
    /// screen, once there are many.
    fn let_go(&mut self) {
        let near = around(&around(&self.history.drawn, self.history.len()), self.history.len());
        if self.history.loaded.len() <= KEEP.max(near.len() * 2) {
            return;
        }
        let mut keep: HashSet<i64> = self.history.ids[near].iter().chain(&self.marked).copied().collect();
        keep.extend(self.preview.and_then(|i| self.history.ids.get(i)));
        self.history.loaded.retain(|id, _| keep.contains(id));
        self.history.asked.retain(|id| keep.contains(id));
        self.thumbs.retain(|id, _| keep.contains(id));
        self.thumbs_checked.retain(|id| keep.contains(id));
        self.file_states.retain(|id, _| keep.contains(id));
        self.stored_marks.retain(|id, _| keep.contains(id));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entries_are_loaded_around_the_rows_on_screen() {
        assert_eq!(around(&(0..20), 1_000_000), 0..80);
        assert_eq!(around(&(500_000..500_100), 1_000_000), 499_900..500_200);
        assert_eq!(around(&(990..1000), 1000), 930..1000);
        assert_eq!(around(&(0..120), 5), 0..5);
        assert_eq!(around(&(50..60), 0), 0..0);
        let entry = |id| HistoryEntry { id, ..HistoryEntry::new(EntryKind::Image, "a.png") };
        let l = Listing::new(vec![9, 7, 5], vec![entry(9), entry(5)], 0..3);
        assert_eq!((l.len(), l.position(5), l.get(0).map(|e| e.id), l.get(1).map(|e| e.id), l.get(3).map(|e| e.id)), (3, Some(2), Some(9), None, None));
        assert_eq!(l.in_range(0..3).map(|e| e.id).collect::<Vec<_>>(), [9, 5]);
        assert_eq!(l.in_range(0..9).count(), 0);
    }
}
