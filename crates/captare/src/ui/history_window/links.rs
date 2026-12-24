//! Editing an entry's links by hand: type, destination, link, short, thumbnail and
//! deletion links.

use super::*;

pub(super) struct LinksForm {
    entry: HistoryEntry,
    kind: EntryKind,
    /// Host, URL, short, thumbnail and deletion link.
    fields: [Entity<EditableTextState>; 5],
}

const LABELS: [&str; 5] = [n_("Host"), n_("URL"), n_("Short"), n_("Thumbnail"), n_("Deletion")];

fn values(e: &HistoryEntry) -> [&Option<String>; 5] {
    [&e.host, &e.url, &e.short_url, &e.thumbnail_url, &e.deletion_url]
}

/// Whether `typed` can be a link: nothing, what it was, or a web address (nothing else is
/// ever opened).
fn is_link(typed: &str, was: Option<&str>) -> bool {
    typed.is_empty() || Some(typed) == was || (crate::pipeline::url_like(typed) && captare_capture::portal::is_safe_uri(typed))
}

impl LinksForm {
    pub(super) fn new(e: &HistoryEntry, cx: &mut Context<HistoryWindow>) -> LinksForm {
        let fields = values(e).map(|v| {
            let s = StringStorage::from(v.clone().unwrap_or_default());
            cx.new(|cx| EditableTextState::new(s, cx))
        });
        LinksForm { entry: e.clone(), kind: e.kind, fields }
    }

    pub(super) fn focus(&self, window: &mut Window, cx: &mut App) {
        let f = self.fields[1].read(cx).focus_handle(cx);
        f.focus(window, cx);
    }

    pub(super) fn is_focused(&self, window: &Window, cx: &App) -> bool {
        self.fields.iter().any(|f| f.read(cx).focus_handle(cx).is_focused(window))
    }

    fn typed(&self, cx: &App) -> [String; 5] {
        self.fields.each_ref().map(|f| f.read(cx).as_str().trim().to_string())
    }
}

impl HistoryWindow {
    pub(super) fn save_links(&mut self, cx: &mut Context<Self>) {
        let Some(form) = &self.links else { return };
        let typed = form.typed(cx);
        if !(1..5).all(|i| is_link(&typed[i], values(&form.entry)[i].as_deref())) {
            return cx.notify();
        }
        let id = form.entry.id;
        let Some(e) = self.entries.iter_mut().find(|e| e.id == id) else { return };
        e.kind = form.kind;
        let [host, url, short, thumbnail, deletion] = typed.map(|s| (!s.is_empty()).then_some(s));
        (e.host, e.url, e.short_url, e.thumbnail_url, e.deletion_url) = (host, url, short, thumbnail, deletion);
        let e = e.clone();
        log::info!("history: links of entry {id} changed by hand");
        self.with_history(cx, move |h| h.set_links(&e).map_err(Into::into));
        self.stop_editing();
        cx.notify();
    }

    pub(super) fn links_form(&self, t: &Theme, cx: &mut Context<Self>) -> Option<gpui::Div> {
        let form = self.links.as_ref()?;
        let typed = form.typed(cx);
        let ent = cx.entity();
        let kinds = [EntryKind::Image, EntryKind::Video, EntryKind::File, EntryKind::Text, EntryKind::Url].map(|k| (k, kind_label(k)));
        let pick = move |k, cx: &mut App| {
            ent.update(cx, |hw, cx| {
                if let Some(l) = &mut hw.links {
                    l.kind = k;
                }
                cx.notify();
            })
        };
        let mut out = div().flex().flex_col().gap_1().p_2().rounded(px(t.radius)).border_1().border_color(t.border).child(segmented("hw-links-kind", &kinds, &form.kind, pick, t));
        let mut fine = true;
        for (i, label) in LABELS.into_iter().enumerate() {
            let ok = i == 0 || is_link(&typed[i], values(&form.entry)[i].as_deref());
            fine &= ok;
            let input = text_input(ElementId::Name(format!("hw-links-{i}").into()))
                .state(form.fields[i].downgrade())
                .placeholder(if i == 0 { "" } else { "https://" })
                .placeholder_color(t.text_muted)
                .caret_color(hsla(t.accent))
                .w_full()
                .min_w_0()
                .whitespace_nowrap()
                .overflow_x_scroll()
                .px_2()
                .py(px(4.0))
                .rounded(px(t.radius))
                .border_1()
                .border_color(if ok { t.border } else { t.danger })
                .bg(t.surface)
                .text_xs()
                .text_color(t.text);
            out = out.child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(div().w(px(64.0)).flex_none().text_xs().text_color(t.text_muted).child(tr(label)))
                    .child(div().flex_1().min_w_0().child(soft_edges(ElementId::Name(format!("hw-links-edges-{i}").into()), &form.fields[i], input, t.surface))),
            );
        }
        if !fine {
            out = out.child(div().text_xs().text_color(t.danger).child(tr("Links start with https:// or http://")));
        }
        Some(
            out.child(
                div()
                    .flex()
                    .gap_2()
                    .child(button("hw-links-save", tr("Save"), ButtonKind::Primary, t).when(!fine, |b| b.opacity(0.4)).on_click(cx.listener(|hw, _, _, cx| hw.save_links(cx))))
                    .child(button("hw-links-cancel", tr("Cancel"), ButtonKind::Normal, t).on_click(cx.listener(|hw, _, _, cx| {
                        hw.stop_editing();
                        cx.notify();
                    }))),
            ),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_web_addresses_can_be_typed() {
        for ok in ["", "https://h.example/a", "http://h.example"] {
            assert!(is_link(ok, None), "{ok}");
        }
        for bad in ["file:///etc/passwd", "javascript:alert(1)", "h.example/a", "https://a b", "mailto:a@h.example"] {
            assert!(!is_link(bad, None), "{bad}");
        }
        // What was there before may stay.
        assert!(is_link("sftp://h.example/a", Some("sftp://h.example/a")));
    }
}
