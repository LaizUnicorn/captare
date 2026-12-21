//! Cards and rows of the Settings page that know their own words, so the search box can
//! show only the settings that match. `card`, `row` and `segmented` stand in for the
//! widgets of the same names.

use captare_core::search::Search;
use gpui::{AnyElement, App, Div, IntoElement, SharedString, Stateful, div, prelude::*, px};

use crate::theme::Theme;
use crate::ui::motion::Fold;
use crate::ui::widgets;

/// What a setting is changed with. Controls that list their choices can be found by them
/// ("MP4", "Dark").
pub trait Control: IntoElement {
    fn words(&self) -> String {
        String::new()
    }
}

impl Control for Div {}
impl Control for Stateful<Div> {}

pub struct Choices {
    words: String,
    el: Div,
}

impl IntoElement for Choices {
    type Element = <Div as IntoElement>::Element;
    fn into_element(self) -> Self::Element {
        self.el.into_element()
    }
}

impl Control for Choices {
    fn words(&self) -> String {
        self.words.clone()
    }
}

pub fn segmented<T: Clone + PartialEq + 'static>(id: &str, options: &[(T, &'static str)], selected: &T, on_select: impl Fn(T, &mut App) + 'static + Clone, t: &Theme) -> Choices {
    let words = options.iter().map(|(_, l)| *l).collect::<Vec<_>>().join(" ");
    Choices { words, el: widgets::segmented(id, options, selected, on_select, t) }
}

/// A choice that has only one option: its name, not a switch.
pub fn only_choice(label: &'static str, t: &Theme) -> Choices {
    Choices { words: label.to_string(), el: widgets::muted(label, t) }
}

pub struct SettingRow {
    title: String,
    words: String,
    el: AnyElement,
}

pub fn row(title: impl Into<SharedString>, desc: Option<&str>, control: impl Control, t: &Theme) -> SettingRow {
    let title = title.into();
    let words = format!("{title}\n{}\n{}", desc.unwrap_or(""), control.words());
    SettingRow { title: title.to_string(), words, el: widgets::row(title, desc, control, t).into_any_element() }
}

/// [`row`] whose label is `title` drawn as `label` (the same text, styled).
pub fn styled_row(title: String, label: gpui::StyledText, desc: Option<&str>, control: impl Control, t: &Theme) -> SettingRow {
    let words = format!("{title}\n{}\n{}", desc.unwrap_or(""), control.words());
    SettingRow { title, words, el: widgets::row_with(label, desc, control, t).into_any_element() }
}

/// Anything that isn't a [`row`] but is a setting of its own, found by `words`.
pub fn block(words: impl Into<String>, el: impl IntoElement) -> SettingRow {
    SettingRow { title: String::new(), words: words.into(), el: el.into_any_element() }
}

pub enum Part {
    Row(SettingRow),
    /// A hint or warning: belongs to the setting above it.
    Note(AnyElement),
    /// Settings that depend on the one above them.
    Group { rows: Rows, fold: Fold, indent: bool },
}

impl From<SettingRow> for Part {
    fn from(r: SettingRow) -> Self {
        Part::Row(r)
    }
}

impl From<Div> for Part {
    fn from(d: Div) -> Self {
        Part::Note(d.into_any_element())
    }
}

/// A card of settings, or the rows of a group inside one.
#[derive(Default)]
pub struct Rows {
    title: Option<String>,
    parts: Vec<Part>,
}

impl gpui::prelude::FluentBuilder for Rows {}

pub fn card(title: Option<&str>, _: &Theme) -> Rows {
    Rows { title: title.map(Into::into), parts: Vec::new() }
}

impl Rows {
    pub fn title(&self) -> Option<&str> {
        self.title.as_deref()
    }

    /// Leave the card's title out when it is `title`.
    pub fn drop_title(&mut self, title: &str) {
        self.title.take_if(|t| t == title);
    }

    pub fn child(mut self, p: impl Into<Part>) -> Self {
        self.parts.push(p.into());
        self
    }

    pub fn children(mut self, p: impl IntoIterator<Item = impl Into<Part>>) -> Self {
        self.parts.extend(p.into_iter().map(Into::into));
        self
    }

    /// Settings shown only while the one above is on; they fold open and shut.
    pub fn group(mut self, fold: Fold, indent: bool, rows: impl FnOnce(Rows) -> Rows) -> Self {
        if fold.visible() {
            self.parts.push(Part::Group { rows: rows(Rows::default()), fold, indent });
        }
        self
    }

    fn any(&self, q: &Query, context: &str) -> bool {
        let context = format!("{context}\n{}", self.title.as_deref().unwrap_or(""));
        let mut above = "";
        self.parts.iter().any(|p| match p {
            Part::Row(r) => {
                above = &r.title;
                q.matches(&format!("{context}\n{}", r.words))
            }
            Part::Note(_) => false,
            Part::Group { rows, .. } => rows.any(q, &format!("{context}\n{above}")),
        })
    }

    /// The whole card.
    fn all(self, d: Div, t: &Theme) -> Div {
        self.parts.into_iter().fold(d, |d, p| match p {
            Part::Row(r) => d.child(r.el),
            Part::Note(n) => d.child(n),
            Part::Group { rows, fold, indent } => {
                let inner = rows.all(div().flex().flex_col().when(indent, |d| d.pl_4().border_l_2().border_color(t.border).mb_2()), t);
                // 4 px: the card's spacing between rows.
                d.child(fold.wrap(4.0, inner))
            }
        })
    }

    /// The elements that match, groups flattened.
    fn found(self, q: &Query, context: &str, out: &mut Vec<AnyElement>) {
        let context = format!("{context}\n{}", self.title.as_deref().unwrap_or(""));
        let (mut above, mut shown) = (String::new(), false);
        for p in self.parts {
            match p {
                Part::Row(r) => {
                    shown = q.matches(&format!("{context}\n{}", r.words));
                    above = r.title;
                    if shown {
                        out.push(r.el);
                    }
                }
                Part::Note(n) if shown => out.push(n),
                Part::Note(_) => {}
                Part::Group { rows, .. } => rows.found(q, &format!("{context}\n{above}"), out),
            }
        }
    }
}

/// The cards to draw for `search`: all of them when it is empty, else only the matching
/// settings (an empty list when there are none).
pub fn render(cards: Vec<Rows>, search: &str, t: &Theme) -> Vec<Div> {
    let mut q = Query::new(search);
    if q.is_empty() {
        return cards.into_iter().map(|c| { let d = widgets::card(c.title.as_deref(), t); c.all(d, t) }).collect();
    }
    q.anywhere = !cards.iter().any(|c| c.any(&q, ""));
    cards
        .into_iter()
        .filter_map(|c| {
            let title = c.title.clone();
            let mut found = Vec::new();
            c.found(&q, "", &mut found);
            (!found.is_empty()).then(|| widgets::card(title.as_deref(), t).min_w(px(0.0)).children(found))
        })
        .collect()
}

/// What was typed in the search box.
pub struct Query {
    search: Search,
    /// Also match inside words. Off at first, so "mic" finds Microphone and not
    /// "Automatic"; used when nothing starts with the words typed (and needed for
    /// languages that join words or write without spaces).
    pub anywhere: bool,
}

impl Query {
    pub fn new(s: &str) -> Self {
        Self { search: Search::new(s), anywhere: false }
    }

    pub fn is_empty(&self) -> bool {
        self.search.is_empty()
    }

    /// Every word typed is in `text`, or the pattern fits it.
    pub fn matches(&self, text: &str) -> bool {
        self.search.text(text, self.anywhere)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(title: &str, words: &str) -> SettingRow {
        SettingRow { title: title.into(), words: format!("{title} {words}"), el: div().into_any_element() }
    }

    fn count(search: &str, cards: Vec<Rows>) -> usize {
        let mut q = Query::new(search);
        q.anywhere = !cards.iter().any(|c| c.any(&q, ""));
        let mut out = Vec::new();
        cards.into_iter().for_each(|c| c.found(&q, "", &mut out));
        out.len()
    }

    fn cards() -> Vec<Rows> {
        let rec = Rows { title: Some("Screen Recording".into()), parts: vec![r("Video Format", "MP4 WebM").into(), r("Microphone", "").into(), Part::Note(div().into_any_element())] };
        let general = Rows { title: Some("General".into()), parts: vec![r("Global Shortcuts", "Automatic Off").into(), r("Theme", "System Light Dark").into()] };
        vec![general, rec]
    }

    #[test]
    fn only_matching_settings_are_shown() {
        // With the note under it, but not "Automatic".
        assert_eq!(count("mic", cards()), 2);
        assert_eq!(count("MP4", cards()), 1);
        assert_eq!(count("dark", cards()), 1);
        // The card's title counts, and every word has to match.
        assert_eq!(count("recording format", cards()), 1);
        assert_eq!(count("general mp4", cards()), 0);
        // Patterns: the note under Microphone comes with it.
        assert_eq!((count("m*p4", cards()), count("/^micro/", cards()), count("/^(theme|video)/", cards()), count("/(/", cards())), (1, 2, 2, 0));
        assert_eq!(count("nothing like this", cards()), 0);
    }

    #[test]
    fn inside_words_when_nothing_starts_with_it() {
        assert_eq!(count("cuts", cards()), 1);
        let q = Query { search: Search::new("上传"), anywhere: true };
        assert!(q.matches("失败的上传"));
        assert!(Query::new("  ").is_empty());
    }
}
