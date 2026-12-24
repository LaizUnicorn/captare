//! File name templates compatible with ShareX's name parser.
//!
//! Supported tokens:
//! `%y` year, `%yy` two-digit year, `%mo` month, `%mon` month name, `%mon2` short month,
//! `%d` day, `%h` hour (24h), `%hh` hour (12h), `%mi` minute, `%s` second, `%ms` millis,
//! `%pm` AM/PM, `%w` weekday name, `%w2` short weekday, `%wy` week of year, `%unix` unix
//! time, `%i` auto-increment, `%rn` random digit, `%ra` random alphanumeric, `%rx` random
//! hex, `%guid` UUID, `%un` user name, `%cn` host name, `%t` window title, `%pn` process
//! name, `%width`/`%height` image size, `%n` new line is *not* supported (file names).
//! Also `%ia`, `%iAa`, `%ix` the counter in base 36, 62 and 16, `%ib{base,digits}` in any,
//! `%rna` random without look-alikes, `%radjective`, `%ranimal`, `%remoji`, `%uln` the
//! computer's or domain's name before the user's, `%rf{file}` a random line of a text file.
//!
//! Every token can be repeated, e.g. `%ra%ra%ra%ra`; random ones also as `%ra{4}`. A counter
//! gets zeros in front: `%i{4}` is `0001`. A literal `%` is written `%%`.

use chrono::{DateTime, Datelike, FixedOffset, Local, Timelike};
use rand::Rng;

/// Context values available to templates.
#[derive(Debug, Clone, Default)]
pub struct NameContext {
    pub window_title: Option<String>,
    pub process_name: Option<String>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub auto_increment: u64,
    /// `%rf{file}` reads the file. Only for templates the user wrote for their own files:
    /// an uploader someone else made could send the line anywhere.
    pub read_files: bool,
    /// The file has a name already (without an extension): templates don't make another.
    pub name: Option<String>,
}

/// Tokens sorted longest-first so that e.g. `%mon2` wins over `%mon` and `%mo`.
const TOKENS: &[&str] = &[
    "%width", "%height", "%unix", "%guid", "%mon2", "%mon", "%ms", "%mo", "%mi", "%yy", "%y",
    "%d", "%hh", "%h", "%s", "%pm", "%w2", "%wy", "%w", "%iAa", "%iaA", "%ia", "%iA", "%ix", "%iX",
    "%ib", "%iB", "%i", "%radjective", "%ranimal", "%remoji", "%rna", "%rn", "%ra", "%rx", "%rX",
    "%rf", "%GUID", "%uln", "%un", "%cn", "%t", "%pn",
];

/// Repeats of one random token, digits of one counter: names stay short enough.
const MAX_COUNT: usize = 64;

const ALNUM: &[u8] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
/// Without the ones that look alike (0 O, 1 I l…).
const CLEAR: &[u8] = b"23456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnpqrstuvwxyz";

const ADJECTIVES: &[&str] = &[
    "Agile", "Amber", "Ancient", "Bold", "Brave", "Bright", "Brisk", "Calm", "Clever", "Cosmic", "Crimson", "Curious", "Daring", "Eager", "Early", "Fancy", "Fearless", "Gentle",
    "Giant", "Golden", "Grand", "Happy", "Hidden", "Honest", "Icy", "Jolly", "Keen", "Kind", "Lively", "Lucky", "Lunar", "Mellow", "Mighty", "Misty", "Modest", "Noble", "Patient",
    "Playful", "Polite", "Proud", "Quick", "Quiet", "Rapid", "Rare", "Royal", "Rustic", "Shiny", "Silent", "Silver", "Sleepy", "Smooth", "Snowy", "Solar", "Speedy", "Stormy",
    "Sunny", "Swift", "Tidy", "Tiny", "Velvet", "Vivid", "Warm", "Wild", "Witty",
];
const ANIMALS: &[&str] = &[
    "Badger", "Bear", "Beaver", "Bison", "Bobcat", "Camel", "Cat", "Cheetah", "Cobra", "Crane", "Crow", "Deer", "Dolphin", "Dove", "Eagle", "Falcon", "Ferret", "Finch", "Fox",
    "Frog", "Gecko", "Goose", "Hamster", "Hare", "Hawk", "Hedgehog", "Heron", "Horse", "Jaguar", "Koala", "Lemur", "Leopard", "Lion", "Lizard", "Llama", "Lynx", "Magpie", "Mole",
    "Moose", "Mouse", "Newt", "Orca", "Otter", "Owl", "Panda", "Panther", "Parrot", "Pelican", "Penguin", "Pony", "Puffin", "Quail", "Rabbit", "Raccoon", "Raven", "Robin", "Seal",
    "Shark", "Sparrow", "Squirrel", "Swan", "Tiger", "Turtle", "Wolf",
];
const EMOJI: &[&str] = &[
    "😀", "😄", "😎", "🤓", "🥳", "🤖", "👻", "👽", "🐶", "🐱", "🦊", "🐻", "🐼", "🐸", "🐵", "🦉", "🐢", "🐙", "🦋", "🐝", "🌵", "🌲", "🌻", "🍀", "🍎", "🍋", "🍉", "🍓", "🥑", "🌽", "🍕",
    "🍩", "🍪", "☕", "⚽", "🏀", "🎲", "🎯", "🎸", "🎨", "🚀", "🚲", "⛵", "🌍", "🌙", "⭐", "🌈", "🔥", "💎", "🎁", "🎈", "💡", "🔑", "🧩",
];

/// Expand a template using the current local time.
/// The time in names: minutes from UTC, or [`COMPUTER_TIME`].
static ZONE: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(COMPUTER_TIME);
const COMPUTER_TIME: i32 = i32::MIN;

/// Names say the time this many minutes from UTC (`None`: the computer's).
pub(crate) fn set_zone(minutes: Option<i32>) {
    ZONE.store(minutes.unwrap_or(COMPUTER_TIME), std::sync::atomic::Ordering::Relaxed);
}

/// `now` at `minutes` from UTC.
fn at_zone(now: DateTime<Local>, minutes: i32) -> DateTime<FixedOffset> {
    match minutes.checked_mul(60).and_then(FixedOffset::east_opt) {
        Some(z) if minutes != COMPUTER_TIME => now.with_timezone(&z),
        _ => now.fixed_offset(),
    }
}

pub fn expand(template: &str, ctx: &NameContext) -> String {
    expand_zoned(template, ctx, at_zone(Local::now(), ZONE.load(std::sync::atomic::Ordering::Relaxed)))
}

/// Expand a template at a fixed time (testable).
pub fn expand_at(template: &str, ctx: &NameContext, now: DateTime<Local>) -> String {
    expand_zoned(template, ctx, now.fixed_offset())
}

fn expand_zoned(template: &str, ctx: &NameContext, now: DateTime<FixedOffset>) -> String {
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
                rest = r;
                let arg = takes_arg(tok).then(|| r.strip_prefix('{')?.split_once('}')).flatten();
                if let Some((_, after)) = arg {
                    rest = after;
                }
                match arg.map(|(a, _)| a.trim()) {
                    Some(a) => out.push_str(&with_arg(tok, a, ctx, &now, &mut rng)),
                    None => out.push_str(&value(tok, ctx, &now, &mut rng)),
                }
                continue 'outer;
            }
        }
        out.push('%');
        rest = &rest[1..];
    }
    out.push_str(rest);
    out
}

fn takes_arg(tok: &str) -> bool {
    tok.starts_with("%i") || matches!(tok, "%rn" | "%ra" | "%rna" | "%rx" | "%rX" | "%remoji" | "%rf" | "%t")
}

/// `tok{arg}`: a counter with that many digits, or a random value that often.
fn with_arg(tok: &str, arg: &str, ctx: &NameContext, now: &DateTime<FixedOffset>, rng: &mut impl Rng) -> String {
    if tok == "%rf" {
        return if ctx.read_files { random_line(arg, rng) } else { String::new() };
    }
    // `%t{40}`: no more than 40 characters of the title.
    if tok == "%t" {
        let title = value(tok, ctx, now, rng);
        return match arg.parse::<usize>() {
            Ok(n) if n > 0 => one_segment(title.chars().take(n).collect::<String>().trim_end()),
            _ => title,
        };
    }
    let mut numbers = arg.split(',').map(|n| n.trim().parse::<usize>().unwrap_or(0));
    let first = numbers.next().unwrap_or(0);
    if tok.starts_with("%i") {
        let (n, digits) = match tok {
            "%ib" | "%iB" => {
                let n = in_base(ctx.auto_increment, first);
                // ShareX's small letter starts with the small ones.
                (if tok == "%ib" { swap_case(&n) } else { n }, numbers.next().unwrap_or(0))
            }
            _ => (value(tok, ctx, now, rng), first),
        };
        return format!("{n:0>0$}", digits.min(MAX_COUNT));
    }
    (0..first.min(MAX_COUNT)).map(|_| value(tok, ctx, now, rng)).collect()
}

/// `n` in a base from 2 to 62.
fn in_base(mut n: u64, base: usize) -> String {
    let base = base.clamp(2, ALNUM.len());
    let mut out = Vec::new();
    loop {
        out.push(ALNUM[(n % base as u64) as usize]);
        n /= base as u64;
        if n == 0 {
            break;
        }
    }
    out.iter().rev().map(|b| *b as char).collect()
}

fn swap_case(s: &str) -> String {
    s.chars().map(|c| if c.is_ascii_uppercase() { c.to_ascii_lowercase() } else { c.to_ascii_uppercase() }).collect()
}

fn pick<'a>(list: &[&'a str], rng: &mut impl Rng) -> &'a str {
    list[rng.random_range(0..list.len())]
}

/// One line of a text file (its first megabyte), as a part of a name.
fn random_line(path: &str, rng: &mut impl Rng) -> String {
    use std::io::Read;
    let mut data = Vec::new();
    match std::fs::File::open(path).and_then(|f| f.take(1 << 20).read_to_end(&mut data)) {
        Ok(_) => {}
        Err(e) => {
            log::debug!("the file for %rf can't be read: {e}");
            return String::new();
        }
    }
    let text = String::from_utf8_lossy(&data);
    let lines: Vec<&str> = text.trim_start_matches('\u{feff}').lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    if lines.is_empty() { String::new() } else { one_segment(pick(&lines, rng)).chars().take(120).collect() }
}

fn value(tok: &str, ctx: &NameContext, now: &DateTime<FixedOffset>, rng: &mut impl Rng) -> String {
    let one = |set: &[u8], rng: &mut dyn rand::RngCore| (set[rng.random_range(0..set.len())] as char).to_string();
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
        "%ia" => in_base(ctx.auto_increment, 36).to_lowercase(),
        "%iA" => in_base(ctx.auto_increment, 36),
        "%iAa" => in_base(ctx.auto_increment, 62),
        "%iaA" => swap_case(&in_base(ctx.auto_increment, 62)),
        "%ix" => format!("{:x}", ctx.auto_increment),
        "%iX" => format!("{:X}", ctx.auto_increment),
        "%rn" => one(&ALNUM[..10], rng),
        "%ra" => one(ALNUM, rng),
        "%rna" => one(CLEAR, rng),
        "%rx" => one(b"0123456789abcdef", rng),
        "%rX" => one(b"0123456789ABCDEF", rng),
        "%radjective" => pick(ADJECTIVES, rng).into(),
        "%ranimal" => pick(ANIMALS, rng).into(),
        "%remoji" => pick(EMOJI, rng).into(),
        "%guid" => uuid::Uuid::new_v4().to_string(),
        "%GUID" => uuid::Uuid::new_v4().to_string().to_uppercase(),
        "%uln" => one_segment(&std::env::var("USERDOMAIN").ok().filter(|d| !d.is_empty()).unwrap_or_else(hostname)),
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
    if let Some(name) = ctx.name.as_deref().filter(|n| !n.trim().is_empty()) {
        return crate::fsutil::sanitize_file_name(name);
    }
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
    fn counts_and_counters() {
        let t = Local.with_ymd_and_hms(2026, 3, 7, 14, 5, 9).unwrap();
        let ctx = NameContext { auto_increment: 75, ..Default::default() };
        let e = |s: &str| expand_at(s, &ctx, t);
        assert_eq!(e("%i %i{4} %i{1} %i{x}"), "75 0075 75 75");
        assert_eq!(e("%ia %iA{4} %iAa %iaA %ix %iX{3}"), "23 0023 1D 1d 4b 04B");
        assert_eq!(e("%ib{2,8} %iB{16,1} %ib{16,4}"), "01001011 4B 004b");
        assert_eq!((e("%ra{10}").len(), e("%rn{6}").len(), e("%rx{8}%rX{8}").len(), e("%ra{9999}").len()), (10, 6, 16, MAX_COUNT));
        assert!(e("%rn{20}").chars().all(|c| c.is_ascii_digit()));
        assert!(!e("%rna{64}").contains(['0', 'O', '1', 'I', 'l', 'o']));
        assert!(e("%rX{40}").chars().all(|c| c.is_ascii_digit() || ('A'..='F').contains(&c)));
        assert_eq!(e("%remoji{3}").chars().count(), 3);
        assert!(ADJECTIVES.contains(&e("%radjective").as_str()) && ANIMALS.contains(&e("%ranimal").as_str()));
        // Braces after others, and ones that don't close, are text.
        assert_eq!(e("%y{2} %d{ %i{4"), "2026{2} 07{ 75{4");
        assert_eq!(e("%GUID").len(), 36);
    }

    #[test]
    fn a_line_of_a_file() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("a.txt");
        std::fs::write(&p, "\u{feff}\r\n  a/b  \r\n\r\n").unwrap();
        let t = format!("x%rf{{{}}}", p.display());
        let mut ctx = NameContext { read_files: true, ..Default::default() };
        assert_eq!(expand(&t, &ctx), "xa_b");
        assert_eq!(expand("x%rf{no such file}", &ctx), "x");
        ctx.read_files = false;
        assert_eq!(expand(&t, &ctx), "x", "uploaders read no files");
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
    fn names_can_say_the_time_elsewhere() {
        let now = DateTime::parse_from_rfc3339("2026-12-31T23:30:00Z").unwrap().with_timezone(&Local);
        let at = |m| expand_zoned("%y-%mo-%d %h-%mi", &NameContext::default(), at_zone(now, m));
        assert_eq!((at(0), at(330), at(-120)), ("2026-12-31 23-30".into(), "2027-01-01 05-00".into(), "2026-12-31 21-30".into()));
        // Not a time zone: the computer's.
        assert_eq!(at(i32::MAX), at(COMPUTER_TIME));
    }

    #[test]
    fn a_title_can_be_cut_short() {
        let ctx = NameContext { window_title: Some("Größe of things".into()), ..Default::default() };
        assert_eq!(["%t{5}", "%t{6}_x", "%t{99}", "%t{}", "%t"].map(|t| expand(t, &ctx)), ["Größe", "Größe_x", "Größe of things", "Größe of things", "Größe of things"]);
    }

    #[test]
    fn window_titles_stay_one_segment() {
        let t = Local.with_ymd_and_hms(2026, 3, 7, 14, 5, 9).unwrap();
        let ctx = NameContext { window_title: Some("../../etc/a\\b\nc".into()), process_name: Some("..".into()), ..Default::default() };
        assert_eq!(expand_at("%t/%pn", &ctx, t), ".._.._etc_a_b_c/__");
    }

    #[test]
    fn a_name_of_its_own_is_kept() {
        let ctx = |n: &str| NameContext { name: Some(n.into()), ..Default::default() };
        assert_eq!(file_name("%y", &ctx("100%y a")), "100%y a");
        assert!(!file_name("%y", &ctx("../x")).contains('/'));
        assert_eq!(file_name("fixed", &ctx(" ")), "fixed");
    }
}
