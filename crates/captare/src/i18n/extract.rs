//! Test-time string extractor: builds `assets/i18n/template.toml` from the `tr("…")`,
//! `trf!("…")`, `trn!("…", "…")` and `n_("…")` calls in the app's sources, plus the
//! labels the lower crates provide (enumerated here, since they stay English there).

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use super::{CATEGORY_NAMES, Entry, LANGUAGES, Plural, embedded, parse, placeholders};

/// Regenerate the template instead of failing when it is out of date.
pub const UPDATE_ENV: &str = "CAPTARE_UPDATE_I18N";

#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    pub key: String,
    /// English plural form (`trn!`).
    pub plural: Option<String>,
    /// Where the string is used (source files, or a description).
    pub places: Vec<String>,
    /// `// TRANSLATORS:` notes.
    pub notes: Vec<String>,
}

fn crate_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// `path` relative to the repository (`crates/captare/src/app.rs`), so the catalogs
/// never record where the repository happens to be checked out.
fn repo_relative(path: &Path) -> String {
    let lexical = |p: &Path| {
        let mut out = PathBuf::new();
        for c in p.components() {
            match c {
                std::path::Component::ParentDir => {
                    out.pop();
                }
                std::path::Component::CurDir => {}
                c => out.push(c),
            }
        }
        out
    };
    let root = lexical(&crate_dir().join("../.."));
    let p = lexical(path);
    let rel = p.strip_prefix(&root).map(Path::to_path_buf).unwrap_or_else(|_| p.file_name().map(PathBuf::from).unwrap_or_default());
    rel.to_string_lossy().replace('\\', "/")
}

pub fn template_path() -> PathBuf {
    crate_dir().join("../../assets/i18n/template.toml")
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            rust_files(&p, out);
        } else if p.extension().is_some_and(|x| x == "rs") {
            out.push(p);
        }
    }
}

/// A call found in a source file.
#[derive(Debug, PartialEq)]
pub struct Call {
    pub key: String,
    pub plural: Option<String>,
    pub note: Option<String>,
    pub line: usize,
}

/// Scan Rust source for marked strings. Comments, other strings and char literals are
/// skipped; calls with a non-literal argument (`tr(x.label())`) are ignored.
pub fn scan(src: &str) -> Result<Vec<Call>, String> {
    let c: Vec<char> = src.chars().collect();
    let mut i = 0;
    let mut line = 1;
    let mut notes: HashMap<usize, String> = HashMap::new();
    let mut calls = Vec::new();
    let mut prev_sig = ' ';
    while i < c.len() {
        let ch = c[i];
        if ch == '\n' {
            line += 1;
            i += 1;
            continue;
        }
        if ch.is_whitespace() {
            i += 1;
            continue;
        }
        if ch == '/' && c.get(i + 1) == Some(&'/') {
            let start = i;
            while i < c.len() && c[i] != '\n' {
                i += 1;
            }
            let text: String = c[start..i].iter().collect();
            if let Some(n) = text.split_once("TRANSLATORS:").map(|(_, n)| n.trim().to_string()) {
                notes.insert(line, n);
            }
            continue;
        }
        if ch == '/' && c.get(i + 1) == Some(&'*') {
            i += 2;
            while i < c.len() && !(c[i] == '*' && c.get(i + 1) == Some(&'/')) {
                if c[i] == '\n' {
                    line += 1;
                }
                i += 1;
            }
            i += 2;
            continue;
        }
        if let Some((_, end, lines)) = string_literal(&c, i)? {
            line += lines;
            i = end;
            prev_sig = '"';
            continue;
        }
        if ch == '\'' {
            // Char literal or lifetime.
            if c.get(i + 1) == Some(&'\\') {
                i += 2;
                while i < c.len() && c[i] != '\'' {
                    i += 1;
                }
                i += 1;
            } else if c.get(i + 2) == Some(&'\'') {
                i += 3;
            } else {
                i += 1;
            }
            prev_sig = '\'';
            continue;
        }
        if ch.is_alphabetic() || ch == '_' {
            let start = i;
            while i < c.len() && (c[i].is_alphanumeric() || c[i] == '_') {
                i += 1;
            }
            let ident: String = c[start..i].iter().collect();
            let call_line = line;
            if prev_sig != '.' && matches!(ident.as_str(), "tr" | "trf" | "trn" | "n_") {
                let mut j = skip_ws(&c, i, &mut line);
                if ident.starts_with("tr") && ident != "tr" {
                    if c.get(j) != Some(&'!') {
                        prev_sig = 'a';
                        continue;
                    }
                    j = skip_ws(&c, j + 1, &mut line);
                }
                if c.get(j) == Some(&'(') {
                    j = skip_ws(&c, j + 1, &mut line);
                    if let Some((key, end, lines)) = string_literal(&c, j)? {
                        line += lines;
                        let mut plural = None;
                        let mut k = end;
                        if ident == "trn" {
                            k = skip_ws(&c, k, &mut line);
                            if c.get(k) != Some(&',') {
                                return Err(format!("line {call_line}: trn! needs two string literals"));
                            }
                            k = skip_ws(&c, k + 1, &mut line);
                            let (p, e2, l2) = string_literal(&c, k)?.ok_or_else(|| format!("line {call_line}: trn! needs two string literals"))?;
                            line += l2;
                            plural = Some(p);
                            k = e2;
                        }
                        let note = notes.get(&(call_line - 1)).cloned();
                        calls.push(Call { key, plural, note, line: call_line });
                        i = k;
                        prev_sig = '"';
                        continue;
                    }
                }
            }
            prev_sig = 'a';
            continue;
        }
        prev_sig = ch;
        i += 1;
    }
    Ok(calls)
}

fn skip_ws(c: &[char], mut i: usize, line: &mut usize) -> usize {
    while i < c.len() && c[i].is_whitespace() {
        if c[i] == '\n' {
            *line += 1;
        }
        i += 1;
    }
    i
}

/// A (raw) string literal at `i`: its value, the index after it, and newlines inside.
fn string_literal(c: &[char], i: usize) -> Result<Option<(String, usize, usize)>, String> {
    let mut j = i;
    if c.get(j) == Some(&'b') {
        j += 1;
    }
    if c.get(j) == Some(&'r') && matches!(c.get(j + 1), Some('"') | Some('#')) {
        // Raw string.
        let mut k = j + 1;
        let mut hashes = 0;
        while c.get(k) == Some(&'#') {
            hashes += 1;
            k += 1;
        }
        if c.get(k) != Some(&'"') {
            return Ok(None);
        }
        k += 1;
        let start = k;
        loop {
            if k >= c.len() {
                return Err("unterminated raw string".into());
            }
            if c[k] == '"' && (0..hashes).all(|h| c.get(k + 1 + h) == Some(&'#')) {
                let s: String = c[start..k].iter().collect();
                let lines = s.matches('\n').count();
                return Ok(Some((s, k + 1 + hashes, lines)));
            }
            k += 1;
        }
    }
    if c.get(j) != Some(&'"') {
        return Ok(None);
    }
    let mut k = j + 1;
    let mut s = String::new();
    let mut lines = 0;
    loop {
        let Some(&ch) = c.get(k) else { return Err("unterminated string".into()) };
        match ch {
            '"' => return Ok(Some((s, k + 1, lines))),
            '\\' => {
                let e = *c.get(k + 1).ok_or("bad escape")?;
                k += 2;
                match e {
                    'n' => s.push('\n'),
                    't' => s.push('\t'),
                    'r' => s.push('\r'),
                    '0' => s.push('\0'),
                    '\\' | '"' | '\'' => s.push(e),
                    'u' => {
                        let close = (k..c.len()).find(|&x| c[x] == '}').ok_or("bad \\u escape")?;
                        let hex: String = c[k + 1..close].iter().collect();
                        s.push(u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32).ok_or("bad \\u escape")?);
                        k = close + 1;
                    }
                    'x' => {
                        let hex: String = c[k..k + 2].iter().collect();
                        s.push(u8::from_str_radix(&hex, 16).map_err(|e| e.to_string())? as char);
                        k += 2;
                    }
                    '\n' => {
                        lines += 1;
                        while k < c.len() && c[k].is_whitespace() {
                            if c[k] == '\n' {
                                lines += 1;
                            }
                            k += 1;
                        }
                    }
                    other => return Err(format!("unknown escape \\{other}")),
                }
            }
            '\n' => {
                lines += 1;
                s.push(ch);
                k += 1;
            }
            _ => {
                s.push(ch);
                k += 1;
            }
        }
    }
}

/// Labels defined in the lower crates and translated where the app shows them.
pub fn external() -> Vec<Item> {
    use captare_core::config::ImportMetadata;
    use captare_core::effects::{ImageEffect, ParamKind};
    use captare_core::{AfterCaptureTask, AfterUploadTask, CaptureKind, HotkeyAction};
    use captare_tools::video::ConvertPreset::{self, Gif, Mp4H264, Mp4H265, WebmAv1, WebmVp9};
    let mut v: Vec<(String, &'static str)> = Vec::new();
    let mut add = |keys: Vec<String>, place: &'static str| v.extend(keys.into_iter().map(|k| (k, place)));
    let mut actions = HotkeyAction::all();
    actions.extend([HotkeyAction::Capture(CaptureKind::Monitor(0)), HotkeyAction::RunWorkflow(String::new())]);
    add(actions.iter().map(|a| a.label_parts().0.to_string()).collect(), "captare-core: HotkeyAction (tray, hotkeys, menus)");
    add(AfterCaptureTask::all().iter().map(|t| t.label().to_string()).collect(), "captare-core: AfterCaptureTask (after-capture tasks)");
    add(AfterUploadTask::all().iter().map(|t| t.label().to_string()).collect(), "captare-core: AfterUploadTask (after-upload tasks)");
    add(ImportMetadata::ALL.iter().map(|t| t.label().to_string()).collect(), "captare-core: ImportMetadata (Settings)");
    let effects = ImageEffect::catalog();
    add(ImageEffect::catalog_by_category().into_iter().map(|(c, _)| c.to_string()).collect(), "captare-core: image effect categories (Image Effects)");
    add(effects.iter().map(|e| e.name().to_string()).collect(), "captare-core: ImageEffect::name (Image Effects)");
    // Color matrix terms ("R←G") read the same in every language, so they get no entry.
    add(effects.iter().flat_map(|e| e.params()).map(|p| p.label.to_string()).filter(|l| !l.contains('←')).collect(), "captare-core: image effect parameter (Image Effects)");
    let choices = effects.iter().flat_map(|e| e.params()).filter_map(|p| match p.kind {
        ParamKind::Choice(options) => Some(options),
        _ => None,
    });
    add(choices.flatten().map(|o| crate::ui::effects::pretty(o)).collect(), "captare-core: image effect option (Image Effects)");
    add(captare_tools::monitor_test::Kind::ALL.iter().map(|k| k.label().to_string()).collect(), "captare-tools: monitor test pattern (Monitor Test)");
    add(captare_tools::monitor_test::PALETTE.iter().map(|(name, _)| name.to_string()).collect(), "captare-tools: monitor test color (Monitor Test)");
    // Nor do codec names.
    let presets = ConvertPreset::all().iter().filter(|p| !matches!(p, Mp4H264 | Mp4H265 | WebmVp9 | WebmAv1 | Gif));
    add(presets.map(|p| p.name().to_string()).collect(), "captare-tools: video converter preset (Video Converter)");
    let fields: Vec<captare_upload::SettingField> = captare_upload::builtin::all().iter().flat_map(|u| u.fields()).collect();
    add(fields.iter().map(|f| f.label.to_string()).collect(), "captare-upload: uploader setting (Destination Settings)");
    add(fields.iter().map(|f| f.help.to_string()).filter(|h| !h.is_empty() && !h.starts_with("http")).collect(), "captare-upload: uploader setting help (Destination Settings)");
    v.into_iter().map(|(key, place)| Item { key, plural: None, places: vec![place.to_string()], notes: Vec::new() }).collect()
}

/// Every marked string, in source order (files sorted), then the external labels.
pub fn collect() -> Result<Vec<Item>, String> {
    let src = crate_dir().join("src");
    let mut files = Vec::new();
    rust_files(&src, &mut files);
    files.sort();
    let mut items: Vec<Item> = Vec::new();
    let mut index: HashMap<String, usize> = HashMap::new();
    let mut add = |items: &mut Vec<Item>, key: String, plural: Option<String>, place: String, note: Option<String>, at: &str| -> Result<(), String> {
        if key.trim().is_empty() {
            return Err(format!("{at}: empty string marked for translation"));
        }
        if let Some(p) = &plural
            && !(placeholders(&key).contains(&"n") && placeholders(p).contains(&"n"))
        {
            return Err(format!("{at}: both plural forms of {key:?} must contain {{n}}"));
        }
        match index.get(&key) {
            Some(&i) => {
                let it = &mut items[i];
                if it.plural != plural {
                    return Err(format!("{at}: {key:?} is used both with plural {:?} and {plural:?}", it.plural));
                }
                if !it.places.contains(&place) {
                    it.places.push(place);
                }
                if let Some(n) = note
                    && !it.notes.contains(&n)
                {
                    it.notes.push(n);
                }
            }
            None => {
                index.insert(key.clone(), items.len());
                items.push(Item { key, plural, places: vec![place], notes: note.into_iter().collect() });
            }
        }
        Ok(())
    };
    for f in &files {
        let rel = repo_relative(f);
        let rel = rel.trim_start_matches("./").to_string();
        // The i18n module's own examples and tests are no UI strings.
        if rel.contains("/src/i18n") {
            continue;
        }
        let text = std::fs::read_to_string(f).map_err(|e| format!("{rel}: {e}"))?;
        for call in scan(&text).map_err(|e| format!("{rel}: {e}"))? {
            let at = format!("{rel}:{}", call.line);
            add(&mut items, call.key, call.plural, rel.clone(), call.note, &at)?;
        }
    }
    for it in external() {
        let at = it.places[0].clone();
        add(&mut items, it.key, None, it.places[0].clone(), None, &at)?;
    }
    Ok(items)
}

fn quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            c if c.is_control() => out.push_str(&format!("\\u{:04X}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

pub const HEADER: &str = "\
# Captare user-interface strings: the English template.
#
# GENERATED from the sources; do not edit. Regenerate with scripts/update-i18n.sh.
#
# To translate, copy this file to <code>.toml (es, pt-BR, fr, de, it, nl, pl, ru, uk,
# tr, zh-CN, ja, ko) and replace each value (right of `=`) with its translation. Never
# change the keys (left of `=`): the English text is the key. An empty value \"\" means
# \"not translated yet\" and shows the English text. Comments say where each string
# appears.
#
# - Keep {placeholders} exactly (you may move them): {n} is a number, {name} a name…
# - Plurals are tables of CLDR forms: `one`/`other` for most languages; `one`, `few`,
#   `many` for pl, ru, uk; only `other` for tr, zh-CN, ja, ko.
# - Keep brand and service names (Captare, Imgur, KWin, GNOME…), file name
#   tokens (%y, $hex…), keyboard keys and units as they are. Keep a trailing … and
#   the shortcut hints.
# - Check: cargo test -p captare i18n
";

pub fn render(items: &[Item]) -> String {
    let mut out = String::from(HEADER);
    for it in items {
        out.push('\n');
        out.push_str(&format!("# {}\n", it.places.join(", ")));
        for n in &it.notes {
            out.push_str(&format!("# Note: {n}\n"));
        }
        match &it.plural {
            None => out.push_str(&format!("{} = {}\n", quote(&it.key), quote(&it.key))),
            Some(p) => out.push_str(&format!("{} = {{ one = {}, other = {} }}\n", quote(&it.key), quote(&it.key), quote(p))),
        }
    }
    out
}

/// Problems with one catalog, against the template entries.
pub fn check_catalog(code: &str, text: &str, template: &HashMap<String, Entry>) -> Vec<String> {
    let Some(lang) = LANGUAGES.iter().find(|l| l.code == code) else {
        return vec![format!("{code}.toml: not a language listed in i18n::LANGUAGES")];
    };
    let entries = match parse(text) {
        Ok(e) => e,
        Err(e) => return vec![format!("{code}.toml: {e}")],
    };
    let mut errors = Vec::new();
    for (key, entry) in entries {
        let Some(english) = template.get(&key) else {
            errors.push(format!("{code}.toml: {key:?} is not in the template (stale or misspelled key)"));
            continue;
        };
        match (english, &entry) {
            (Entry::Text(_), Entry::Text(t)) => {
                if !t.is_empty() && placeholders(t) != placeholders(&key) {
                    errors.push(format!("{code}.toml: {key:?}: placeholders {:?} must be {:?}", placeholders(t), placeholders(&key)));
                }
            }
            (Entry::Forms(en), Entry::Forms(forms)) => {
                let want = placeholders(en[Plural::Other as usize].as_deref().unwrap_or(&key));
                if forms.iter().all(|f| f.as_deref().is_none_or(str::is_empty)) {
                    continue;
                }
                for (i, f) in forms.iter().enumerate() {
                    let required = lang.rule.required().iter().any(|p| *p as usize == i);
                    let allowed = required || i == Plural::Other as usize;
                    match f {
                        Some(_) if !allowed => {
                            errors.push(format!("{code}.toml: {key:?}: {code} has no plural form {:?} (use {:?})", CATEGORY_NAMES[i], lang.rule.required().iter().map(|p| CATEGORY_NAMES[*p as usize]).collect::<Vec<_>>()))
                        }
                        None if required => errors.push(format!("{code}.toml: {key:?}: plural form {:?} is missing", CATEGORY_NAMES[i])),
                        Some(t) if !t.is_empty() && placeholders(t) != want => errors.push(format!("{code}.toml: {key:?} ({}): placeholders {:?} must be {:?}", CATEGORY_NAMES[i], placeholders(t), want)),
                        _ => {}
                    }
                }
            }
            (Entry::Text(_), Entry::Forms(_)) => errors.push(format!("{code}.toml: {key:?} is a plain string, not plural forms")),
            (Entry::Forms(_), Entry::Text(_)) => errors.push(format!("{code}.toml: {key:?} needs plural forms ({{ one = …, other = … }})")),
        }
    }
    errors
}

pub fn template_entries() -> HashMap<String, Entry> {
    parse(embedded::TEMPLATE).expect("template.toml parses").into_iter().collect()
}

#[cfg(test)]
mod tests {
    #[test]
    fn places_are_repo_relative() {
        let root = super::crate_dir();
        assert_eq!(super::repo_relative(&root.join("src/app.rs")), "crates/captare/src/app.rs");
        assert_eq!(super::repo_relative(&root.join("../captare-core/src/task.rs")), "crates/captare-core/src/task.rs");
        // No catalog records where the repository is checked out.
        let dir = super::template_path().parent().unwrap().to_path_buf();
        for e in std::fs::read_dir(&dir).unwrap().flatten() {
            let text = std::fs::read_to_string(e.path()).unwrap();
            for (n, line) in text.lines().enumerate() {
                assert!(!(line.starts_with("# /") || line.contains("/home/") || line.contains("/Users/")), "{}:{}: absolute path in a comment", e.path().display(), n + 1);
            }
        }
    }

    use super::*;

    #[test]
    fn scanner_finds_marked_strings() {
        let src = r##"
            // tr("in a comment")
            let a = tr("Plain");
            let s = "tr(\"in a string\")";
            let c = '"'; let l: &'static str = x.tr("method");
            // TRANSLATORS: shown on the button
            let b = crate::i18n::tr(
                "Multi \"line\"\n");
            trf!("Size {w}", w);
            trn!("{n} file",
                 "{n} files", n);
            let r = tr(r#"raw "x""#);
            n_("Marked");
            tr(dynamic);
        "##;
        let calls = scan(src).unwrap();
        let keys: Vec<&str> = calls.iter().map(|c| c.key.as_str()).collect();
        assert_eq!(keys, ["Plain", "Multi \"line\"\n", "Size {w}", "{n} file", "raw \"x\"", "Marked"]);
        assert_eq!(calls[1].note.as_deref(), Some("shown on the button"));
        assert_eq!(calls[3].plural.as_deref(), Some("{n} files"));
        assert_eq!(calls[2].line, 9);
    }

    /// `assets/i18n/template.toml` must list exactly the strings in the sources.
    /// Regenerate: scripts/update-i18n.sh (= CAPTARE_UPDATE_I18N=1 cargo test -p captare i18n).
    #[test]
    fn template_is_up_to_date() {
        let items = collect().unwrap_or_else(|e| panic!("{e}"));
        let text = render(&items);
        let path = template_path();
        // A checkout with CRLF line endings (Git on Windows) has the same content.
        let current = std::fs::read_to_string(&path).unwrap_or_default().replace("\r\n", "\n");
        if current != text {
            if std::env::var_os(UPDATE_ENV).is_some() {
                std::fs::write(&path, &text).expect("write template");
            } else {
                panic!("assets/i18n/template.toml is out of date: run scripts/update-i18n.sh");
            }
        }
        // The rendered template parses back to the same keys.
        let parsed = parse(&text).unwrap();
        assert_eq!(parsed.len(), items.len());
    }

    #[test]
    fn catalogs_match_the_template() {
        let template = template_entries();
        let mut errors = Vec::new();
        for (code, text) in embedded::CATALOGS {
            errors.extend(check_catalog(code, text, &template));
        }
        assert!(errors.is_empty(), "translation problems:\n{}", errors.join("\n"));
    }

    #[test]
    fn every_language_has_a_catalog() {
        for l in LANGUAGES.iter().filter(|l| l.code != "en") {
            assert!(embedded::CATALOGS.iter().any(|(c, _)| *c == l.code), "assets/i18n/{}.toml is missing", l.code);
        }
    }

    #[test]
    fn checker_catches_bad_translations() {
        let template = parse("\"Hi {name}\" = \"Hi {name}\"\n\"{n} file\" = { one = \"{n} file\", other = \"{n} files\" }\n").unwrap().into_iter().collect();
        let check = |code: &str, text: &str| check_catalog(code, text, &template);
        assert!(check("de", "\"Hi {name}\" = \"Hallo {name}\"\n\"{n} file\" = { one = \"{n} Datei\", other = \"{n} Dateien\" }").is_empty());
        assert!(check("de", "\"Hi {name}\" = \"\"").is_empty());
        assert_eq!(check("de", "\"Hi {nom}\" = \"x\"").len(), 1);
        assert_eq!(check("de", "\"Hi {name}\" = \"Hallo {nme}\"").len(), 1);
        assert_eq!(check("de", "\"{n} file\" = \"{n} Datei\"").len(), 1);
        assert_eq!(check("de", "\"{n} file\" = { one = \"{n} Datei\" }").len(), 1);
        assert_eq!(check("ru", "\"{n} file\" = { one = \"{n} файл\", few = \"{n} файла\", many = \"{n} файлов\" }").len(), 0);
        assert_eq!(check("ru", "\"{n} file\" = { one = \"{n} файл\", other = \"{n} файла\" }").len(), 2);
        assert_eq!(check("ja", "\"{n} file\" = { other = \"{n} 個\" }").len(), 0);
        assert_eq!(check("ja", "\"{n} file\" = { one = \"{n} 個\", other = \"{n} 個\" }").len(), 1);
        assert_eq!(check("xx", "").len(), 1);
    }

    #[test]
    fn pseudo_catalog_covers_the_template() {
        let cat = super::super::pseudo_catalog();
        assert_eq!(cat.map.len(), template_entries().len());
    }
}
