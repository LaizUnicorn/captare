//! The changelog (CHANGELOG.md): built in for the About page, and read from GitHub for the
//! update window, which shows every version newer than the running one.
//!
//! The format: `## VERSION - DATE`, `### KIND` (Added, Improved, Fixed…) and `- ` items, which
//! may go on in indented lines. Versions that don't start with a digit (Unreleased) are
//! left out.

use captare_core::version::is_newer;

/// The changelog on GitHub.
pub const URL: &str = "https://github.com/LaizUnicorn/captare/blob/main/CHANGELOG.md";

/// One version's changes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Version {
    pub version: String,
    /// `YYYY-MM-DD`, empty when unknown.
    pub date: String,
    pub groups: Vec<Group>,
}

/// Changes of one kind.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Group {
    /// As written (English); empty for items without a heading.
    pub kind: String,
    pub items: Vec<String>,
}

/// Every released version in the built-in changelog, newest first.
pub fn built_in() -> &'static [Version] {
    static V: std::sync::OnceLock<Vec<Version>> = std::sync::OnceLock::new();
    V.get_or_init(|| parse(include_str!("../../../CHANGELOG.md")))
}

pub fn parse(text: &str) -> Vec<Version> {
    let mut out: Vec<Version> = Vec::new();
    // Lines before the first version, and those of an unreleased one, are skipped.
    let mut section: Option<(Version, String)> = None;
    let finish = |section: Option<(Version, String)>, out: &mut Vec<Version>| {
        if let Some((mut v, body)) = section {
            v.groups = groups(&body);
            out.push(v);
        }
    };
    for line in text.lines() {
        if let Some(head) = line.strip_prefix("## ") {
            finish(section.take(), &mut out);
            let (version, date) = head.split_once(" - ").unwrap_or((head, ""));
            let version = version.trim().trim_start_matches(['v', 'V']);
            if version.starts_with(|c: char| c.is_ascii_digit()) {
                section = Some((Version { version: version.to_string(), date: date.trim().to_string(), groups: Vec::new() }, String::new()));
            }
        } else if let Some((_, body)) = &mut section {
            body.push_str(line);
            body.push('\n');
        }
    }
    finish(section, &mut out);
    out
}

/// The versions in `all` after `current`, up to and including `latest`.
pub fn between(all: Vec<Version>, current: &str, latest: &str) -> Vec<Version> {
    all.into_iter().filter(|v| is_newer(&v.version, current) && !is_newer(&v.version, latest) && !v.groups.is_empty()).collect()
}

/// A release page's notes as that version's changes (`None` when they say nothing).
pub fn from_notes(version: &str, notes: &str) -> Option<Version> {
    let groups = groups(notes);
    (!groups.is_empty()).then(|| Version { version: version.to_string(), date: String::new(), groups })
}

/// Headings, items and paragraphs of a Markdown text, as plain text. Groups without items
/// and GitHub's "Full Changelog" link are left out.
fn groups(text: &str) -> Vec<Group> {
    let mut out: Vec<Group> = vec![Group::default()];
    // Whether an indented or plain line carries on with the item before it.
    let mut open = false;
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() {
            open = false;
        } else if line.starts_with('#') {
            out.push(Group { kind: plain(line.trim_start_matches('#')), items: Vec::new() });
            open = false;
        } else {
            let bullet = line.strip_prefix("- ").or_else(|| line.strip_prefix("* "));
            let words = plain(bullet.unwrap_or(line));
            if words.is_empty() || words.to_ascii_lowercase().starts_with("full changelog") {
                open = false;
                continue;
            }
            let items = &mut out.last_mut().expect("starts with one group").items;
            match items.last_mut() {
                Some(last) if open && bullet.is_none() => {
                    last.push(' ');
                    last.push_str(&words);
                }
                _ => items.push(words),
            }
            open = true;
        }
    }
    out.retain(|g| !g.items.is_empty());
    out
}

/// One line without Markdown marks; links become their text, and the "by @name in URL" of
/// GitHub's own notes goes.
fn plain(line: &str) -> String {
    let mut l = line.trim().replace("**", "").replace("__", "").replace('`', "");
    while let Some(open) = l.find('[') {
        let Some(mid) = l[open..].find("](").map(|i| open + i) else { break };
        let Some(close) = l[mid..].find(')').map(|i| mid + i) else { break };
        l = format!("{}{}{}", &l[..open], &l[open + 1..mid], &l[close + 1..]);
    }
    if let Some(i) = l.rfind(" by @")
        && l[i..].contains(" in https://")
    {
        l.truncate(i);
    }
    l.trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "# Changelog\n\nIntro\n\n## Unreleased\n\n### New\n- Later\n\n## 0.3.0 - 2027-01-02\n\n### New\n- **One** that goes\n  on\n- `Two`\n\n### Fixed\n- A [link](https://x/1)\n\n## 0.2.0\r\n### New\r\n- Old\r\n\n## 0.1.0 - 2026-12-03\n- First\n";

    #[test]
    fn versions_groups_and_items() {
        let v = parse(SAMPLE);
        assert_eq!(v.iter().map(|v| (v.version.as_str(), v.date.as_str())).collect::<Vec<_>>(), [("0.3.0", "2027-01-02"), ("0.2.0", ""), ("0.1.0", "2026-12-03")]);
        assert_eq!(v[0].groups, [Group { kind: "New".into(), items: vec!["One that goes on".into(), "Two".into()] }, Group { kind: "Fixed".into(), items: vec!["A link".into()] }]);
        assert_eq!(v[2].groups, [Group { kind: String::new(), items: vec!["First".into()] }]);
    }

    #[test]
    fn an_update_shows_only_the_versions_it_brings() {
        let shown = |from, to| between(parse(SAMPLE), from, to).into_iter().map(|v| v.version).collect::<Vec<_>>();
        assert_eq!(shown("0.1.0", "0.3.0"), ["0.3.0", "0.2.0"]);
        assert_eq!(shown("0.1.0", "0.2.0"), ["0.2.0"]);
        assert!(shown("0.3.0", "0.3.0").is_empty());
    }

    #[test]
    fn githubs_own_notes() {
        let notes = "## What's Changed\r\n* Search in Settings by @someone in https://github.com/a/b/pull/5\r\n\r\n\r\n**Full Changelog**: https://github.com/a/b/compare/v1...v2";
        let v = from_notes("0.1.6", notes).unwrap();
        assert_eq!(v.groups, [Group { kind: "What's Changed".into(), items: vec!["Search in Settings".into()] }]);
        assert!(from_notes("1", "**Full Changelog**: https://x").is_none());
    }

    /// CI takes a release's notes from this version's section.
    #[test]
    fn this_version_is_in_the_changelog() {
        let all = built_in();
        assert_eq!(all[0].version, env!("CARGO_PKG_VERSION"), "CHANGELOG.md needs a section for this version, at the top");
        for v in all {
            assert!(chrono::NaiveDate::parse_from_str(&v.date, "%Y-%m-%d").is_ok(), "{}: bad date {:?}", v.version, v.date);
            assert!(!v.groups.is_empty(), "{} has no changes", v.version);
            for g in &v.groups {
                assert!(crate::ui::changelog::known(&g.kind), "{}: unknown heading {:?}", v.version, g.kind);
            }
        }
    }

    /// The updater compares a release's tag with the version built in, and the installers
    /// replace an older package by theirs: one forgotten file offers the same update forever.
    #[test]
    fn every_package_has_this_version() {
        let v = env!("CARGO_PKG_VERSION");
        for (file, text, line) in [
            ("captare.spec", include_str!("../../../packaging/rpm/captare.spec"), format!("Version:        {v}")),
            ("PKGBUILD", include_str!("../../../packaging/arch/PKGBUILD"), format!("pkgver={v}")),
            ("local/PKGBUILD", include_str!("../../../packaging/arch/local/PKGBUILD"), format!("pkgver={v}")),
            ("captare.iss", include_str!("../../../packaging/windows/captare.iss"), format!("#define AppVersion \"{v}\"")),
        ] {
            assert!(text.lines().any(|l| l.trim_end() == line), "{file} has no line {line:?}");
        }
    }

    /// A moved tag must not change what a signed release is built with.
    #[test]
    fn ci_actions_are_pinned_to_a_commit() {
        let ci = [
            include_str!("../../../.github/workflows/ci.yml"),
            include_str!("../../../.github/workflows/release.yml"),
            include_str!("../../../.github/workflows/macos.yml"),
            include_str!("../../../.github/workflows/fuzz.yml"),
            include_str!("../../../.github/actions/rust-cache/action.yml"),
            include_str!("../../../.github/actions/test-samples/action.yml"),
        ]
        .join("\n");
        // A workflow or action of this repository ("./…") comes from the same commit.
        let uses: Vec<&str> = ci.lines().filter_map(|l| l.trim().trim_start_matches("- ").strip_prefix("uses: ")).filter(|u| !u.starts_with("./")).collect();
        assert!(uses.len() > 10);
        for u in uses {
            let commit = u.split_once('@').map(|(_, r)| r.split(' ').next().unwrap_or("")).unwrap_or("");
            assert!(commit.len() == 40 && commit.chars().all(|c| c.is_ascii_hexdigit()), "not pinned to a commit: {u}");
        }
        assert!(!ci.contains("download/continuous/"), "a build tool without a fixed version");
    }
}
