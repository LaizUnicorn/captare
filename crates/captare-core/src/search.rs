//! What every search box (and `captare history search`) understands:
//!
//! * text: found anywhere, upper or lower case
//! * wildcards, once there is a `*` or `?`: `*` is any text, `?` one character, `[a-c]` one of
//!   these (`[!a-c]`: none of these) and `{png,jpg}` one of several. `[*]` is a star itself.
//! * `/…/`: a regular expression
//!
//! The regular expressions are Rust's: searching takes time in proportion to the text, whatever
//! was typed.

use regex::{Regex, RegexBuilder};

#[derive(Debug, Clone)]
pub struct Search {
    /// As typed, lower case.
    plain: String,
    kind: Kind,
}

#[derive(Debug, Clone)]
enum Kind {
    /// The whole pattern for names, and the words of it for longer texts.
    Text { name: Option<Regex>, words: Vec<Word> },
    Regex(Regex),
    /// Finds nothing; what is wrong with it.
    Invalid(String),
}

#[derive(Debug, Clone)]
struct Word {
    plain: String,
    /// With wildcards: at the start of a word, and anywhere.
    glob: Option<(Regex, Regex)>,
}

fn build(pattern: &str) -> Result<Regex, String> {
    RegexBuilder::new(pattern).case_insensitive(true).dot_matches_new_line(true).multi_line(true).build().map_err(|e| {
        // Syntax errors come with a drawing of the pattern; the reason is the last line.
        let text = e.to_string();
        let last = text.lines().last().unwrap_or_default().trim();
        last.strip_prefix("error: ").unwrap_or(last).to_string()
    })
}

fn has_wildcards(s: &str) -> bool {
    s.contains(['*', '?'])
}

/// The regular expression for a text with wildcards.
fn glob(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(c) = rest.chars().next() {
        rest = &rest[c.len_utf8()..];
        match c {
            '*' => out.push_str(".*"),
            '?' => out.push('.'),
            '[' => {
                let (not, body) = match rest.strip_prefix(['!', '^']) {
                    Some(b) => (true, b),
                    None => (false, rest),
                };
                // A "]" right at the start is one of the characters.
                let first = body.chars().next().map_or(0, char::len_utf8);
                match body[first..].find(']').map(|i| i + first).filter(|_| first > 0) {
                    Some(end) => {
                        out.push_str(if not { "[^" } else { "[" });
                        let chars: Vec<char> = body[..end].chars().collect();
                        for (i, &c) in chars.iter().enumerate() {
                            let range = c == '-' && i > 0 && i + 1 < chars.len();
                            if c.is_ascii_punctuation() && !range {
                                out.push('\\');
                            }
                            out.push(c);
                        }
                        out.push(']');
                        rest = &body[end + 1..];
                    }
                    None => out.push_str("\\["),
                }
            }
            '{' => match rest.find('}').filter(|&end| rest[..end].contains(',')) {
                Some(end) => {
                    let any: Vec<String> = rest[..end].split(',').map(glob).collect();
                    out.push_str(&format!("(?:{})", any.join("|")));
                    rest = &rest[end + 1..];
                }
                None => out.push_str("\\{"),
            },
            c => out.push_str(&regex::escape(c.encode_utf8(&mut [0; 4]))),
        }
    }
    out
}

impl Search {
    pub fn new(typed: &str) -> Search {
        let s = typed.trim();
        let kind = match s.strip_prefix('/').and_then(|r| r.strip_suffix('/')).filter(|r| !r.is_empty()) {
            Some(r) => build(r).map(Kind::Regex),
            None => Self::text_kind(s),
        };
        // What kind of search, never what was typed.
        match &kind {
            Ok(Kind::Regex(_)) => log::trace!("search: a regular expression"),
            Ok(Kind::Text { name: Some(_), .. }) => log::trace!("search: wildcards"),
            Ok(_) => {}
            Err(e) => log::trace!("search: the pattern has a mistake: {e}"),
        }
        Search { plain: s.to_lowercase(), kind: kind.unwrap_or_else(Kind::Invalid) }
    }

    fn text_kind(s: &str) -> Result<Kind, String> {
        let name = if has_wildcards(s) { Some(build(&format!(r"\A(?:{})\z", glob(s)))?) } else { None };
        let words = s
            .split_whitespace()
            .map(|w| {
                let glob = if has_wildcards(w) {
                    let g = glob(w);
                    Some((build(&format!(r"(?:\A|[^\p{{Alphabetic}}\p{{N}}])(?:{g})"))?, build(&g)?))
                } else {
                    None
                };
                Ok(Word { plain: w.to_lowercase(), glob })
            })
            .collect::<Result<_, String>>()?;
        Ok(Kind::Text { name, words })
    }

    pub fn is_empty(&self) -> bool {
        self.plain.is_empty()
    }

    /// Why this can't be searched for: a mistake in the pattern.
    pub fn problem(&self) -> Option<&str> {
        match &self.kind {
            Kind::Invalid(e) => Some(e),
            _ => None,
        }
    }

    /// Plain text only, which a database can look for by itself.
    pub fn is_plain(&self) -> bool {
        matches!(self.kind, Kind::Text { name: None, .. })
    }

    /// Whether a file name, path or link fits. Wildcards stand for the whole of it or of its
    /// last part (`*.png`), and the text as typed is found too (`?id=5` in a link).
    pub fn name(&self, s: &str) -> bool {
        let fits = |r: &Regex| r.is_match(s) || s.rsplit(['/', '\\']).next().is_some_and(|last| last.len() < s.len() && r.is_match(last));
        match &self.kind {
            Kind::Text { name, .. } => name.as_ref().is_some_and(fits) || s.to_lowercase().contains(&self.plain),
            Kind::Regex(r) => fits(r),
            Kind::Invalid(_) => false,
        }
    }

    /// Whether one of these tags (separated by commas) fits.
    pub fn tags(&self, tags: &str) -> bool {
        self.name(tags) || tags.split(',').any(|t| self.name(t.trim()))
    }

    /// Whether a longer text has every word typed, or fits the regular expression (`^` and `$`
    /// are the ends of its lines). Without `anywhere`, words must start where one in the text
    /// does.
    pub fn text(&self, text: &str, anywhere: bool) -> bool {
        match &self.kind {
            Kind::Text { words, .. } => {
                let lower = text.to_lowercase();
                words.iter().all(|w| match &w.glob {
                    Some((start, any)) => if anywhere { any } else { start }.is_match(text),
                    None => lower.match_indices(w.plain.as_str()).any(|(i, _)| anywhere || lower[..i].chars().next_back().is_none_or(|c| !c.is_alphanumeric())),
                })
            }
            Kind::Regex(r) => r.is_match(text),
            Kind::Invalid(_) => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn name(p: &str, s: &str) -> bool {
        let q = Search::new(p);
        assert_eq!(q.problem(), None, "{p}");
        q.name(s)
    }

    #[test]
    fn plain_text_is_found_anywhere() {
        assert!(name("SHOT", "my_shot.png") && !name("shots", "my_shot.png"));
        // Without a wildcard nothing is special.
        assert!(name("[a].{b}", "x[A].{b}.png") && name("a.b", "a.b") && !name("a.b", "axb"));
        assert!(Search::new("  ").is_empty() && Search::new("a/b").is_plain() && Search::new("/a").is_plain() && Search::new("//").is_plain());
    }

    #[test]
    fn wildcards_stand_for_the_whole_name() {
        assert!(name("*.png", "a.PNG") && !name("*.png", "a.png.txt") && !name("shot*", "my_shot.png"));
        assert!(name("shot_??.png", "shot_12.png") && !name("shot_??.png", "shot_123.png"));
        assert!(name("*.{png,jp*g}", "a.jpeg") && !name("*.{png,jpg}", "a.gif"));
        assert!(name("[a-c]*", "bat") && !name("[!a-c]*", "bat") && name("[*]*", "*x") && !name("[*]*", "x"));
        assert!(name("a[*", "a[b") && name("a{*", "a{b") && name("[]]*", "]b") && name("*é", "café"));
        // The last part of a path or link, and the text itself.
        assert!(name("shot*", "2026-12/shot.png") && name("*.7z", r"C:\a\b.7z") && name("?id=5", "https://example.com/x?id=5&b"));
        // Dots and brackets in names are only themselves.
        assert!(!name("*.png", "apng") && name("(1)*", "(1) a"));
    }

    #[test]
    fn regular_expressions() {
        assert!(name(r"/^shot_\d+\.png$/", "Shot_12.png") && !name(r"/^shot_\d+$/", "shot_12.png"));
        assert!(name("/^b/", "a/b") && name("/(?-i)A/", "A") && !name("/(?-i)A/", "a"));
        assert!(Search::new("/a(/").problem().is_some_and(|e| e.contains("unclosed group") && !e.contains('\n')));
        assert!(Search::new("[z-a]*").problem().is_some() && !Search::new("/a(/").name("a("));
    }

    #[test]
    fn tags_fit_one_by_one() {
        let q = Search::new("work*");
        assert!(q.tags("home, work trip") && !q.tags("homework"));
        assert!(Search::new("/^trip$/").tags("home, trip"));
    }

    #[test]
    fn longer_texts() {
        let t = |p: &str, anywhere| Search::new(p).text("Screen Recording\nMicrophone Automatic", anywhere);
        assert!(t("mic", false) && !t("matic", false) && t("matic", true) && t("auto screen", false) && !t("auto x", true));
        assert!(t("m?c", false) && t("rec*phone", false) && !t("?utomatics", true) && !t("cr*n", false) && t("cr*n", true));
        assert!(t("/^micro/", false) && t("/recording$/", false) && !t("/^auto/", false) && t("/screen.*phone/", false));
        assert!(Search::new("").text("x", false));
    }
}
