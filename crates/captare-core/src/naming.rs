//! File name templates compatible with ShareX's name parser.
//!
//! Supported tokens:
//! `%y` year, `%yy` two-digit year, `%mo` month, `%mon` month name, `%mon2` short month,
//! `%d` day, `%h` hour (24h), `%hh` hour (12h), `%mi` minute, `%s` second, `%ms` millis,
//! `%pm` AM/PM, `%w` weekday name, `%w2` short weekday, `%wy` week of year, `%unix` unix
//! time, `%i` auto-increment, `%rn` random digit, `%ra` random alphanumeric, `%rx` random
//! hex, `%guid` UUID, `%un` user name, `%cn` host name, `%t` window title, `%pn` process
//! name, `%width`/`%height` image size, `%n` new line is *not* supported (file names).
//!
//! Every token can be repeated, e.g. `%ra%ra%ra%ra`. A literal `%` is written `%%`.

use chrono::{DateTime, Datelike, Local, Timelike};
use rand::Rng;

/// Context values available to templates.
#[derive(Debug, Clone, Default)]
pub struct NameContext {
    pub window_title: Option<String>,
    pub process_name: Option<String>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub auto_increment: u64,
}

/// Tokens sorted longest-first so that e.g. `%mon2` wins over `%mon` and `%mo`.
const TOKENS: &[&str] = &[
    "%width", "%height", "%unix", "%guid", "%mon2", "%mon", "%ms", "%mo", "%mi", "%yy", "%y",
    "%d", "%hh", "%h", "%s", "%pm", "%w2", "%wy", "%w", "%i", "%rn", "%ra", "%rx", "%un", "%cn",
    "%t", "%pn",
];

/// Expand a template using the current local time.
pub fn expand(template: &str, ctx: &NameContext) -> String {
    expand_at(template, ctx, Local::now())
}

/// Expand a template at a fixed time (testable).
pub fn expand_at(template: &str, ctx: &NameContext, now: DateTime<Local>) -> String {
    let mut out = String::with_capacity(template.len() + 16);
    let mut rng = rand::rng();
    let mut rest = template;
    'outer: while let Some(pos) = rest.find('%') {
        out.push_str(&rest[..pos]);
        rest = &rest[pos..];
        if let Some(r) = rest.strip_prefix("%%") {
            out.push('%');
            rest = r;
            continue;
        }
        for tok in TOKENS {
            if let Some(r) = rest.strip_prefix(tok) {
                out.push_str(&value(tok, ctx, &now, &mut rng));
                rest = r;
                continue 'outer;
            }
        }
        out.push('%');
        rest = &rest[1..];
    }
    out.push_str(rest);
    out
}

fn value(tok: &str, ctx: &NameContext, now: &DateTime<Local>, rng: &mut impl Rng) -> String {
    const ALNUM: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
    match tok {
        "%y" => format!("{:04}", now.year()),
        "%yy" => format!("{:02}", now.year() % 100),
        "%mo" => format!("{:02}", now.month()),
        "%mon" => now.format("%B").to_string(),
        "%mon2" => now.format("%b").to_string(),
        "%d" => format!("{:02}", now.day()),
        "%h" => format!("{:02}", now.hour()),
        "%hh" => format!("{:02}", now.hour12().1),
        "%mi" => format!("{:02}", now.minute()),
        "%s" => format!("{:02}", now.second()),
        "%ms" => format!("{:03}", now.timestamp_subsec_millis()),
        "%pm" => if now.hour12().0 { "PM" } else { "AM" }.into(),
        "%w" => now.format("%A").to_string(),
        "%w2" => now.format("%a").to_string(),
        "%wy" => format!("{:02}", now.iso_week().week()),
        "%unix" => now.timestamp().to_string(),
        "%i" => ctx.auto_increment.to_string(),
        "%rn" => rng.random_range(0..10).to_string(),
        "%ra" => (ALNUM[rng.random_range(0..ALNUM.len())] as char).to_string(),
        "%rx" => format!("{:x}", rng.random_range(0..16u8)),
        "%guid" => uuid::Uuid::new_v4().to_string(),
        "%un" => one_segment(&user_name()),
        "%cn" => one_segment(&hostname()),
        // Window titles are controlled by whatever app is focused (e.g. a web page):
        // they must never add directories or escape when used in a folder template.
        "%t" => one_segment(ctx.window_title.as_deref().unwrap_or_default()),
        "%pn" => one_segment(&program_name(ctx.process_name.as_deref().unwrap_or_default())),
        "%width" => ctx.width.map(|w| w.to_string()).unwrap_or_default(),
        "%height" => ctx.height.map(|h| h.to_string()).unwrap_or_default(),
        _ => String::new(),
    }
}

/// A short program name from a Wayland app id / X11 class / executable, as ShareX's
/// `%pn`: `org.kde.dolphin` → `dolphin`, `firefox.desktop` → `firefox`,
/// `C:\\…\\chrome.exe` → `chrome`.
pub fn program_name(app_id: &str) -> String {
    let s = app_id.trim();
    let s = s.rsplit(['/', '\\']).next().unwrap_or(s);
    let s = s.strip_suffix(".exe").or_else(|| s.strip_suffix(".EXE")).unwrap_or(s);
    // Reverse-DNS ids (`org.telegram.desktop`): the last meaningful component.
    const GENERIC: &[&str] = &["desktop", "app", "application", "client", "bin"];
    // Lowercase: KWin reports either the app id (`io.github.captare.Captare`) or the
    // window class (`captare`) for the same program, so names would differ in case.
    s.split('.').rfind(|c| !c.is_empty() && !GENERIC.contains(&c.to_ascii_lowercase().as_str())).unwrap_or(s).to_lowercase()
}

/// Expand a file-name template into a safe file name (no extension). Separators left
/// dangling by empty tokens (e.g. `%pn_…` with no program) are trimmed.
pub fn file_name(template: &str, ctx: &NameContext) -> String {
    let expanded = expand(template, ctx);
    let tidy = expanded.trim_matches(|c: char| matches!(c, '_' | '-' | ' ' | '.'));
    let name = crate::fsutil::sanitize_file_name(if tidy.is_empty() { &expanded } else { tidy });
    if tidy.is_empty() {
        note_empty(template, &name);
    }
    name
}

/// Logged once per template in a row: the settings page shows an example all the time.
fn note_empty(template: &str, name: &str) {
    static LAST: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    if last.as_deref() != Some(template) {
        *last = Some(template.to_string());
        log::debug!("the file name template {template:?} gives no name; using {name:?}");
    }
}

/// Flatten an external string so it stays within one path segment.
fn one_segment(v: &str) -> String {
    let s: String = v
        .chars()
        .map(|c| if matches!(c, '/' | '\\') || c.is_control() || crate::fsutil::is_bidi_control(c) { '_' } else { c })
        .collect();
    if s.trim_matches('.').is_empty() { s.replace('.', "_") } else { s }
}

/// The signed-in user's name (ShareX's `Environment.UserName`): `USERNAME` on Windows,
/// `USER` (or `LOGNAME`) elsewhere.
fn user_name() -> String {
    let vars: &[&str] = if cfg!(windows) { &["USERNAME", "USER"] } else { &["USER", "LOGNAME"] };
    vars.iter().find_map(|v| std::env::var(v).ok().filter(|s| !s.is_empty())).unwrap_or_default()
}

/// The computer's name (ShareX's `Environment.MachineName`).
fn hostname() -> String {
    #[cfg(windows)]
    {
        std::env::var("COMPUTERNAME").unwrap_or_default()
    }
    #[cfg(unix)]
    {
        let mut buf = [0u8; 256];
        // SAFETY: gethostname writes at most `buf.len()` bytes into the buffer.
        let ok = unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len()) } == 0;
        if !ok {
            return String::new();
        }
        let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
        String::from_utf8_lossy(&buf[..end]).trim().to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_and_computer_names_are_filled() {
        assert!(!user_name().is_empty(), "user name");
        assert!(!hostname().is_empty(), "computer name");
    }
    use chrono::TimeZone;

    #[test]
    fn expands_dates() {
        let t = Local.with_ymd_and_hms(2026, 3, 7, 14, 5, 9).unwrap();
        let ctx = NameContext { width: Some(800), height: Some(600), ..Default::default() };
        assert_eq!(expand_at("%y-%mo-%d_%h-%mi-%s", &ctx, t), "2026-03-07_14-05-09");
        assert_eq!(expand_at("%width x %height", &ctx, t), "800 x 600");
        assert_eq!(expand_at("%mon2 %%y %q", &ctx, t), "Mar %y %q");
        assert_eq!(expand_at("%hh%pm", &ctx, t), "02PM");
        assert_eq!(expand_at("%ra%ra%ra", &ctx, t).len(), 3);
    }

    #[test]
    fn program_names_are_short() {
        assert_eq!(program_name("org.kde.dolphin"), "dolphin");
        assert_eq!(program_name("firefox"), "firefox");
        assert_eq!(program_name("vivaldi-stable"), "vivaldi-stable");
        assert_eq!(program_name("org.telegram.desktop"), "telegram");
        assert_eq!(program_name("code.desktop"), "code");
        assert_eq!(program_name(r"C:\\Program Files\\Google\\chrome.exe"), "chrome");
        assert_eq!(program_name("/usr/bin/kate"), "kate");
        assert_eq!(program_name("io.github.captare.Captare"), program_name("captare"));
    }

    #[test]
    fn file_names_start_with_the_program() {
        let ctx = NameContext { process_name: Some("org.kde.dolphin".into()), ..Default::default() };
        assert!(file_name("%pn_%y", &ctx).starts_with("dolphin_20"));
        let none = NameContext::default();
        let n = file_name("%pn_%y-%mo", &none);
        assert!(n.starts_with("20") && !n.starts_with('_'), "{n}");
    }

    #[test]
    fn window_titles_stay_one_segment() {
        let t = Local.with_ymd_and_hms(2026, 3, 7, 14, 5, 9).unwrap();
        let ctx = NameContext { window_title: Some("../../etc/a\\b\nc".into()), process_name: Some("..".into()), ..Default::default() };
        assert_eq!(expand_at("%t/%pn", &ctx, t), ".._.._etc_a_b_c/__");
    }
}
