//! User-interface translations, gettext style: the English text is the key.
//!
//! - `tr("Capture Region")` → `&'static str` in the current language.
//! - `trf!("Monitor {n} ({w}×{h})", n = i + 1, w, h)` → `String`. Placeholders are
//!   named so translators can reorder them; `w` alone is short for `w = w`.
//! - `trn!("{n} entry", "{n} entries", count)` → `String` with the plural form for
//!   `count` (`{n}` is filled with it; more named arguments may follow).
//! - `n_("…")` only marks a string for the template (const tables); translate it with
//!   `tr()` where it is shown.
//!
//! A comment line `// TRANSLATORS: …` directly above a call is copied into the
//! template as a note for translators.
//!
//! Catalogs are `assets/i18n/<code>.toml`, embedded at build time; only the selected one
//! is parsed (once, then kept). Missing or empty entries fall back to English.
//! `assets/i18n/template.toml` lists every string and is generated from the sources:
//! `scripts/update-i18n.sh` (the tests fail while it is out of date).
//!
//! The CLI, logs and config keys stay English: only call these from the GUI.

use std::collections::HashMap;
use std::fmt::{Display, Write as _};
use std::sync::Mutex;
use std::sync::atomic::{AtomicPtr, Ordering};

mod embedded {
    include!(concat!(env!("OUT_DIR"), "/i18n.rs"));
}

/// Plural categories (CLDR names; integers only).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Plural {
    One = 0,
    Few = 1,
    Many = 2,
    Other = 3,
}

const CATEGORY_NAMES: [&str; 4] = ["one", "few", "many", "other"];

/// Plural rule of a language.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rule {
    /// one: 1 (English, German, Spanish, Italian, Dutch…).
    OneOther,
    /// one: 0 and 1 (French, Brazilian Portuguese).
    ZeroOneOther,
    /// one: 1, 21, 31…; few: 2-4, 22-24…; many: the rest (Russian, Ukrainian).
    EastSlavic,
    /// one: 1; few: 2-4, 22-24…; many: the rest (Polish).
    Polish,
    /// No plural forms (Chinese, Japanese, Korean, Turkish).
    Invariant,
}

impl Rule {
    pub fn category(self, n: u64) -> Plural {
        let (m10, m100) = (n % 10, n % 100);
        let few = (2..=4).contains(&m10) && !(12..=14).contains(&m100);
        match self {
            Rule::OneOther if n == 1 => Plural::One,
            Rule::ZeroOneOther if n <= 1 => Plural::One,
            Rule::OneOther | Rule::ZeroOneOther | Rule::Invariant => Plural::Other,
            Rule::EastSlavic if m10 == 1 && m100 != 11 => Plural::One,
            Rule::Polish if n == 1 => Plural::One,
            Rule::EastSlavic | Rule::Polish if few => Plural::Few,
            Rule::EastSlavic | Rule::Polish => Plural::Many,
        }
    }

    /// Forms a translation must provide (`other` is always allowed).
    #[cfg(test)]
    pub fn required(self) -> &'static [Plural] {
        match self {
            Rule::OneOther | Rule::ZeroOneOther => &[Plural::One, Plural::Other],
            Rule::EastSlavic | Rule::Polish => &[Plural::One, Plural::Few, Plural::Many],
            Rule::Invariant => &[Plural::Other],
        }
    }
}

pub struct Language {
    pub code: &'static str,
    /// The language's own name, shown in Settings.
    pub native: &'static str,
    pub rule: Rule,
}

/// Selectable languages, in the order shown in Settings.
pub const LANGUAGES: &[Language] = &[
    Language { code: "en", native: "English", rule: Rule::OneOther },
    Language { code: "es", native: "Español", rule: Rule::OneOther },
    Language { code: "pt-BR", native: "Português (Brasil)", rule: Rule::ZeroOneOther },
    Language { code: "fr", native: "Français", rule: Rule::ZeroOneOther },
    Language { code: "de", native: "Deutsch", rule: Rule::OneOther },
    Language { code: "it", native: "Italiano", rule: Rule::OneOther },
    Language { code: "nl", native: "Nederlands", rule: Rule::OneOther },
    Language { code: "pl", native: "Polski", rule: Rule::Polish },
    Language { code: "ru", native: "Русский", rule: Rule::EastSlavic },
    Language { code: "uk", native: "Українська", rule: Rule::EastSlavic },
    Language { code: "tr", native: "Türkçe", rule: Rule::Invariant },
    Language { code: "zh-CN", native: "简体中文", rule: Rule::Invariant },
    Language { code: "ja", native: "日本語", rule: Rule::Invariant },
    Language { code: "ko", native: "한국어", rule: Rule::Invariant },
];

/// Pseudo-language for testing: accented, ~35% longer English in brackets, so
/// untranslated (plain) and clipped (no closing bracket) strings stand out. Listed in
/// Settings only with `CAPTARE_TEST_PSEUDO_LANGUAGE` set (debug builds).
pub const PSEUDO: &str = "qps";
/// The `general.language` value that follows the desktop's language.
pub const SYSTEM: &str = "system";

pub fn language(code: &str) -> Option<&'static Language> {
    LANGUAGES.iter().find(|l| l.code == code)
}

enum Msg {
    Text(&'static str),
    Forms([Option<&'static str>; 4]),
}

struct Catalog {
    code: &'static str,
    rule: Rule,
    map: HashMap<&'static str, Msg>,
}

/// The active catalog; null = English (no lookups at all).
static CURRENT: AtomicPtr<Catalog> = AtomicPtr::new(std::ptr::null_mut());
/// Catalogs parsed so far (kept for the process lifetime; switching back is free).
static LOADED: Mutex<Vec<&'static Catalog>> = Mutex::new(Vec::new());

fn catalog() -> Option<&'static Catalog> {
    // SAFETY: only ever set to null or a leaked (never freed) `&'static Catalog`.
    unsafe { CURRENT.load(Ordering::Acquire).as_ref() }
}

/// Translate a static UI string.
#[inline]
pub fn tr(s: &'static str) -> &'static str {
    match catalog() {
        None => s,
        Some(c) => match c.map.get(s) {
            Some(Msg::Text(t)) => t,
            _ => s,
        },
    }
}

/// [`tr`] for a borrowed string (e.g. a label passed through a lower crate): the
/// translation, or `s` itself.
pub fn tr_str(s: &str) -> &str {
    match catalog().and_then(|c| c.map.get(s)) {
        Some(Msg::Text(t)) => t,
        _ => s,
    }
}

/// Mark a string for the template without translating it (for const tables; pass it
/// through [`tr`] where it is shown).
pub const fn n_(s: &'static str) -> &'static str {
    s
}

/// The plural form of `one`/`other` for `n` (with `{n}` still in it). Use [`trn!`].
pub fn plural(one: &'static str, other: &'static str, n: u64) -> &'static str {
    if let Some(c) = catalog()
        && let Some(Msg::Forms(forms)) = c.map.get(one)
    {
        let cat = c.rule.category(n);
        if let Some(f) = forms[cat as usize].or(forms[Plural::Other as usize]) {
            return f;
        }
    }
    if n == 1 { one } else { other }
}

/// Fill `{name}` placeholders. Unknown names are kept as they are.
pub fn format(template: &str, args: &[(&str, &dyn Display)]) -> String {
    let mut out = String::with_capacity(template.len() + 16);
    let mut rest = template;
    while let Some(start) = rest.find('{') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        match after.find('}').map(|end| (&after[..end], end)) {
            Some((name, end)) if is_placeholder(name) => {
                match args.iter().find(|(k, _)| *k == name) {
                    Some((_, v)) => {
                        let _ = write!(out, "{v}");
                    }
                    None => out.push_str(&rest[start..start + end + 2]),
                }
                rest = &after[end + 1..];
            }
            _ => {
                out.push('{');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

fn is_placeholder(name: &str) -> bool {
    !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// Placeholder names in a string, sorted and deduplicated.
#[cfg(test)]
pub fn placeholders(s: &str) -> Vec<&str> {
    let mut v = Vec::new();
    let mut rest = s;
    while let Some(start) = rest.find('{') {
        let after = &rest[start + 1..];
        match after.find('}') {
            Some(end) if is_placeholder(&after[..end]) => {
                v.push(&after[..end]);
                rest = &after[end + 1..];
            }
            _ => rest = after,
        }
    }
    v.sort_unstable();
    v.dedup();
    v
}

/// `trf!("Monitor {n} ({w}×{h})", n = i + 1, w, h)`: translate and fill named placeholders.
#[macro_export]
macro_rules! trf {
    ($s:literal $(, $k:ident $(= $v:expr)?)* $(,)?) => {
        $crate::i18n::format($crate::i18n::tr($s), &[$((stringify!($k), &$crate::__tr_arg!($k $(, $v)?) as &dyn ::std::fmt::Display)),*])
    };
}

/// `trn!("{n} file", "{n} files", count)`: the translated plural form for `count`, with
/// `{n}` (and any further named arguments) filled in.
#[macro_export]
macro_rules! trn {
    ($one:literal, $other:literal, $n:expr $(, $k:ident $(= $v:expr)?)* $(,)?) => {{
        let n = $n;
        $crate::i18n::format(
            $crate::i18n::plural($one, $other, n as u64),
            &[("n", &n as &dyn ::std::fmt::Display) $(, (stringify!($k), &$crate::__tr_arg!($k $(, $v)?) as &dyn ::std::fmt::Display))*],
        )
    }};
}

#[doc(hidden)]
#[macro_export]
macro_rules! __tr_arg {
    ($k:ident) => {
        $k
    };
    ($k:ident, $v:expr) => {
        $v
    };
}

// ---- Language selection

/// The language in use ("en", "de", …, or [`PSEUDO`]).
pub fn current() -> &'static str {
    catalog().map(|c| c.code).unwrap_or("en")
}

/// Switch to the language a `general.language` value names ([`SYSTEM`], a code, or an
/// unknown value = English). Returns the code now in use.
pub fn set_language(setting: &str) -> &'static str {
    let code = resolve(setting);
    let cat = if code == "en" { None } else { load(code) };
    CURRENT.store(cat.map_or(std::ptr::null_mut(), |c| c as *const Catalog as *mut Catalog), Ordering::Release);
    cat.map(|c| c.code).unwrap_or("en")
}

/// The code a `general.language` value stands for.
pub fn resolve(setting: &str) -> &'static str {
    let s = setting.trim();
    if s.is_empty() || s.eq_ignore_ascii_case(SYSTEM) {
        return system_language().unwrap_or("en");
    }
    if s.eq_ignore_ascii_case(PSEUDO) {
        return PSEUDO;
    }
    match_locale(s).unwrap_or("en")
}

/// Map a locale name (`de_DE.UTF-8`, `pt-BR`, `zh_CN`, `C`…) to a supported language.
pub fn match_locale(locale: &str) -> Option<&'static str> {
    let base = locale.split(['.', '@']).next().unwrap_or("").trim();
    if base.is_empty() {
        return None;
    }
    if base == "C" || base == "POSIX" {
        return Some("en");
    }
    let norm = base.replace('_', "-");
    if let Some(l) = LANGUAGES.iter().find(|l| l.code.eq_ignore_ascii_case(&norm)) {
        return Some(l.code);
    }
    let mut parts = norm.split('-');
    let lang = parts.next()?.to_ascii_lowercase();
    let rest: Vec<String> = parts.map(|p| p.to_ascii_lowercase()).collect();
    if lang == "zh" {
        // Only Simplified Chinese is available; Traditional stays with the fallback.
        let traditional = rest.iter().any(|p| matches!(p.as_str(), "hant" | "tw" | "hk" | "mo"));
        return (!traditional).then_some("zh-CN");
    }
    LANGUAGES.iter().find(|l| l.code.split('-').next().is_some_and(|c| c.eq_ignore_ascii_case(&lang))).map(|l| l.code)
}

/// The desktop's language, if it is one of ours.
pub fn system_language() -> Option<&'static str> {
    if let Some(l) = os_locale().as_deref().and_then(match_locale) {
        return Some(l);
    }
    env_language(|k| std::env::var(k).ok())
}

/// POSIX order: `LANGUAGE` (a priority list, ignored for the C locale), then `LC_ALL`,
/// `LC_MESSAGES`, `LANG`.
fn env_language(get: impl Fn(&str) -> Option<String>) -> Option<&'static str> {
    let locale = ["LC_ALL", "LC_MESSAGES", "LANG"].iter().find_map(|k| get(k).filter(|v| !v.trim().is_empty()));
    let is_c = locale.as_deref().is_none_or(|l| matches!(l.split('.').next(), Some("C" | "POSIX")));
    if !is_c
        && let Some(l) = get("LANGUAGE").and_then(|list| list.split(':').find_map(match_locale))
    {
        return Some(l);
    }
    locale.as_deref().and_then(match_locale)
}

#[cfg(windows)]
fn os_locale() -> Option<String> {
    use windows::Win32::Globalization::{GetUserDefaultUILanguage, LCIDToLocaleName};
    let mut buf = [0u16; 85];
    // SAFETY: plain Win32 calls with a valid, sized buffer.
    let n = unsafe { LCIDToLocaleName(GetUserDefaultUILanguage() as u32, Some(&mut buf), 0) };
    (n > 1).then(|| String::from_utf16_lossy(&buf[..n as usize - 1]))
}

#[cfg(target_os = "macos")]
fn os_locale() -> Option<String> {
    use core_foundation::array::{CFArray, CFArrayRef};
    use core_foundation::base::TCFType;
    use core_foundation::string::CFString;
    unsafe extern "C" {
        fn CFLocaleCopyPreferredLanguages() -> CFArrayRef;
    }
    // SAFETY: returns a new (+1) CFArray of CFStrings, released by the wrapper.
    let langs: CFArray<CFString> = unsafe { CFArray::wrap_under_create_rule(CFLocaleCopyPreferredLanguages()) };
    langs.get(0).map(|s| s.to_string())
}

#[cfg(not(any(windows, target_os = "macos")))]
fn os_locale() -> Option<String> {
    None
}

/// Fonts to prefer for a language's script. Han characters look different in Chinese,
/// Japanese and Korean fonts, and the system fallback picks by the desktop's locale,
/// not Captare's language; other scripts are left to the system fallback.
pub fn font_fallbacks(code: &str) -> Option<gpui::FontFallbacks> {
    #[cfg(target_os = "windows")]
    let fonts: &[&str] = match code {
        "ja" => &["Yu Gothic UI", "Meiryo UI"],
        "ko" => &["Malgun Gothic"],
        "zh-CN" => &["Microsoft YaHei UI"],
        // Left alone, Windows takes one font for a whole Chinese word and shows boxes for the
        // characters it lacks (the 简 of 简体中文, file names, window titles).
        _ => &["Yu Gothic UI", "Microsoft YaHei UI", "Malgun Gothic"],
    };
    #[cfg(target_os = "macos")]
    let fonts: &[&str] = match code {
        "ja" => &["Hiragino Sans"],
        "ko" => &["Apple SD Gothic Neo"],
        "zh-CN" => &["PingFang SC"],
        _ => return None,
    };
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    let fonts: &[&str] = match code {
        "ja" => &["Noto Sans CJK JP", "Noto Sans JP", "Source Han Sans JP", "Source Han Sans"],
        "ko" => &["Noto Sans CJK KR", "Noto Sans KR", "Source Han Sans KR", "NanumGothic"],
        "zh-CN" => &["Noto Sans CJK SC", "Noto Sans SC", "Source Han Sans SC", "Source Han Sans CN", "WenQuanYi Micro Hei"],
        _ => return None,
    };
    Some(gpui::FontFallbacks::from_fonts(fonts.iter().map(|f| f.to_string()).collect()))
}

// ---- Catalogs

fn load(code: &'static str) -> Option<&'static Catalog> {
    let mut loaded = LOADED.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(c) = loaded.iter().find(|c| c.code == code) {
        return Some(c);
    }
    let cat = if code == PSEUDO {
        pseudo_catalog()
    } else {
        let lang = language(code)?;
        let text = embedded::CATALOGS.iter().find(|(c, _)| *c == code)?.1;
        match parse(text) {
            Ok(entries) => Catalog { code, rule: lang.rule, map: entries.into_iter().filter_map(|(k, e)| Some((leak(k), e.into_msg()?))).collect() },
            Err(e) => {
                log::error!("translation {code} is invalid: {e}");
                return None;
            }
        }
    };
    let cat: &'static Catalog = Box::leak(Box::new(cat));
    loaded.push(cat);
    Some(cat)
}

fn leak(s: String) -> &'static str {
    Box::leak(s.into_boxed_str())
}

/// One catalog entry as written in the file.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Entry {
    Text(String),
    Forms([Option<String>; 4]),
}

impl Entry {
    /// Empty strings are "not translated yet".
    fn into_msg(self) -> Option<Msg> {
        match self {
            Entry::Text(t) if t.is_empty() => None,
            Entry::Text(t) => Some(Msg::Text(leak(t))),
            Entry::Forms(f) => {
                let f = f.map(|s| s.filter(|s| !s.is_empty()).map(leak));
                f.iter().any(Option::is_some).then_some(Msg::Forms(f))
            }
        }
    }
}

/// Parse a catalog (TOML: `"English" = "Translation"`, plurals as
/// `"{n} file" = { one = "…", other = "…" }`).
fn parse(text: &str) -> Result<Vec<(String, Entry)>, String> {
    let table: toml::Table = text.parse().map_err(|e: toml::de::Error| e.to_string())?;
    let mut out = Vec::with_capacity(table.len());
    for (key, value) in table {
        let entry = match value {
            toml::Value::String(s) => Entry::Text(s),
            toml::Value::Table(t) => {
                let mut forms: [Option<String>; 4] = Default::default();
                for (cat, v) in t {
                    let i = CATEGORY_NAMES.iter().position(|c| *c == cat).ok_or_else(|| format!("{key:?}: unknown plural form {cat:?}"))?;
                    forms[i] = Some(v.as_str().ok_or_else(|| format!("{key:?}: plural form {cat:?} is not a string"))?.to_string());
                }
                Entry::Forms(forms)
            }
            _ => return Err(format!("{key:?}: expected a string or a table of plural forms")),
        };
        out.push((key, entry));
    }
    Ok(out)
}

fn pseudo_catalog() -> Catalog {
    let entries = parse(embedded::TEMPLATE).unwrap_or_default();
    let map = entries
        .into_iter()
        .map(|(k, e)| {
            let msg = match e {
                Entry::Text(t) => Msg::Text(leak(pseudo(&t))),
                Entry::Forms(f) => Msg::Forms(f.map(|s| s.map(|s| leak(pseudo(&s))))),
            };
            (leak(k), msg)
        })
        .collect();
    Catalog { code: PSEUDO, rule: Rule::OneOther, map }
}

/// "Capture Region" → "[Ĉàptûré Régîôñ ~~~~~]"; placeholders stay intact.
pub fn pseudo(s: &str) -> String {
    const FROM: &str = "aceinosuyACEINOSUY";
    const TO: [char; 18] = ['à', 'ç', 'é', 'î', 'ñ', 'ô', 'š', 'û', 'ý', 'Å', 'Ĉ', 'É', 'Î', 'Ñ', 'Ô', 'Š', 'Û', 'Ý'];
    let mut out = String::with_capacity(s.len() * 2 + 8);
    out.push('[');
    let mut depth = 0;
    let mut letters = 0usize;
    for ch in s.chars() {
        match ch {
            '{' => depth += 1,
            '}' if depth > 0 => depth -= 1,
            _ => {}
        }
        if depth == 0 && ch != '}' {
            letters += 1;
            out.push(FROM.find(ch).map(|i| TO[i]).unwrap_or(ch));
        } else {
            out.push(ch);
        }
    }
    let pad = (letters * 35).div_ceil(100).max(1);
    out.push(' ');
    out.extend(std::iter::repeat_n('~', pad));
    out.push(']');
    out
}

// ---- Labels from the lower crates (they stay English there, e.g. for the CLI)

/// Translated [`captare_core::HotkeyAction`] label.
pub fn action_label(a: &captare_core::HotkeyAction) -> String {
    let (template, n, name) = a.label_parts();
    format(tr(template), &[("n", &n), ("name", &name)])
}

#[cfg(test)]
pub(crate) mod extract;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plural_rules() {
        let cats = |r: Rule, ns: &[u64]| ns.iter().map(|n| r.category(*n)).collect::<Vec<_>>();
        use Plural::*;
        assert_eq!(cats(Rule::OneOther, &[0, 1, 2, 21]), [Other, One, Other, Other]);
        assert_eq!(cats(Rule::ZeroOneOther, &[0, 1, 2]), [One, One, Other]);
        assert_eq!(cats(Rule::EastSlavic, &[1, 2, 5, 11, 12, 21, 22, 25, 111, 0]), [One, Few, Many, Many, Many, One, Few, Many, Many, Many]);
        assert_eq!(cats(Rule::Polish, &[1, 2, 5, 12, 21, 22, 0]), [One, Few, Many, Many, Many, Few, Many]);
        assert_eq!(cats(Rule::Invariant, &[0, 1, 2]), [Other, Other, Other]);
    }

    #[test]
    fn formats_named_placeholders() {
        assert_eq!(format("Monitor {n} ({w}×{h})", &[("w", &1920), ("h", &1080), ("n", &2)]), "Monitor 2 (1920×1080)");
        assert_eq!(format("{h} by {w}", &[("w", &"a"), ("h", &"b")]), "b by a");
        // Unknown placeholders, braces that are no placeholders and unicode survive.
        assert_eq!(format("{x} {json:a} { } {", &[]), "{x} {json:a} { } {");
        assert_eq!(format("é{n}ü", &[("n", &1)]), "é1ü");
        assert_eq!(placeholders("{b} {a} {b} {not one}"), ["a", "b"]);
    }

    #[test]
    fn macros() {
        let (w, h) = (3, 4);
        assert_eq!(trf!("Size {w}×{h} at {pos}", w, h, pos = "x"), "Size 3×4 at x");
        assert_eq!(trn!("{n} item", "{n} items", 1usize), "1 item");
        assert_eq!(trn!("{n} item in {dir}", "{n} items in {dir}", 3, dir = "a"), "3 items in a");
    }

    #[test]
    fn locale_matching() {
        assert_eq!(match_locale("de_DE.UTF-8"), Some("de"));
        assert_eq!(match_locale("pt_PT.UTF-8"), Some("pt-BR"));
        assert_eq!(match_locale("pt_BR"), Some("pt-BR"));
        assert_eq!(match_locale("zh_CN.UTF-8"), Some("zh-CN"));
        assert_eq!(match_locale("zh-Hans-SG"), Some("zh-CN"));
        assert_eq!(match_locale("zh_TW"), None);
        assert_eq!(match_locale("en_US.UTF-8"), Some("en"));
        assert_eq!(match_locale("sr_RS@latin"), None);
        assert_eq!(match_locale("C.UTF-8"), Some("en"));
        assert_eq!(match_locale("ko-KR"), Some("ko"));
        assert_eq!(match_locale(""), None);
        assert_eq!(resolve("RU"), "ru");
        assert_eq!(resolve("xx"), "en");
        assert_eq!(resolve("qps"), PSEUDO);
    }

    #[test]
    fn env_language_order() {
        let env = |vars: &'static [(&'static str, &'static str)]| move |k: &str| vars.iter().find(|(n, _)| *n == k).map(|(_, v)| v.to_string());
        assert_eq!(env_language(env(&[("LANG", "fr_FR.UTF-8")])), Some("fr"));
        assert_eq!(env_language(env(&[("LANG", "fr_FR.UTF-8"), ("LC_MESSAGES", "ja_JP.UTF-8")])), Some("ja"));
        assert_eq!(env_language(env(&[("LANG", "fr_FR.UTF-8"), ("LC_ALL", "uk_UA.UTF-8")])), Some("uk"));
        assert_eq!(env_language(env(&[("LANG", "fr_FR.UTF-8"), ("LANGUAGE", "eo:nl:de")])), Some("nl"));
        // LANGUAGE is ignored for the C locale.
        assert_eq!(env_language(env(&[("LANG", "C"), ("LANGUAGE", "de")])), Some("en"));
        assert_eq!(env_language(env(&[])), None);
    }

    #[test]
    fn pseudo_keeps_placeholders() {
        assert_eq!(pseudo("Capture Region"), "[Ĉàptûré Régîôñ ~~~~~]");
        let p = pseudo("Monitor {n} ({w}×{h})");
        assert_eq!(placeholders(&p), ["h", "n", "w"]);
        assert!(p.starts_with("[Môñîtôr {n} ("));
    }

    #[test]
    fn parses_catalog_entries() {
        let e = parse("\"A\" = \"B\"\n\"{n} x\" = { one = \"{n} y\", few = \"\", other = \"{n} z\" }\n").unwrap();
        assert_eq!(e[0], ("A".into(), Entry::Text("B".into())));
        assert_eq!(e[1].1, Entry::Forms([Some("{n} y".into()), Some(String::new()), None, Some("{n} z".into())]));
        assert!(parse("\"A\" = 1").is_err());
        assert!(parse("\"A\" = { two = \"x\" }").is_err());
    }
}
