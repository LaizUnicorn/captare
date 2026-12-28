//! The debug log: what Captare did, in a file per day (`data/logs/captare-DATE.log`) and in
//! memory for the Debug Log window, so problems can be looked into afterwards.
//!
//! * Every message goes through [`hide`] first: saved passwords, keys and tokens, the query
//!   of links and the name of the home folder never reach the log, so it can be shared.
//! * Captare's own messages are kept from [`Detail`]'s level up, other libraries' only from
//!   warnings up (some print whole requests below that).
//! * [`Session`] leaves a file behind while Captare runs; one that is still there at the
//!   next start means the last run crashed or was killed.
//!
//! Levels, so that a log reads the same everywhere: `error` something the user asked for
//! failed; `warn` it went on, but not as it should; `info` the steps a user would
//! recognize (a capture, an upload and its result, a setting that took effect); `debug`
//! the details needed to see why (requests, commands, sizes, times, choices made);
//! `trace` what repeats many times a second.

use std::collections::{BTreeMap, VecDeque};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, OnceLock, RwLock};
use std::time::{Duration, Instant};

use chrono::{DateTime, Local, NaiveDate};
use log::{Level, LevelFilter, Log, Metadata, Record};
use regex::Regex;
use serde::{Deserialize, Serialize};

/// Messages kept in memory for the Debug Log window.
const KEEP: usize = 10_000;
/// A day's file is closed and a new one started at this size.
const MAX_FILE: u64 = 10 * 1024 * 1024;
/// All logs together.
const MAX_TOTAL: u64 = 100 * 1024 * 1024;
/// One message (a server's whole error page, say).
const MAX_MESSAGE: usize = 8 * 1024;

/// How much Captare's own code writes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Detail {
    /// What happened and what failed.
    Normal,
    /// Also every request, command and decision.
    #[default]
    Detailed,
    /// Also what repeats many times a second, and TLS handshakes.
    Everything,
}

impl Detail {
    fn level(self) -> LevelFilter {
        match self {
            Detail::Normal => LevelFilter::Info,
            Detail::Detailed => LevelFilter::Debug,
            Detail::Everything => LevelFilter::Trace,
        }
    }
}

/// Settings of the log (`[logging]`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Logging {
    /// Write log files. Off, the Debug Log window still shows the running copy's messages.
    pub enabled: bool,
    pub detail: Detail,
    /// Days log files and crash reports are kept.
    pub keep_days: u32,
}

impl Default for Logging {
    fn default() -> Self {
        Self { enabled: true, detail: Detail::default(), keep_days: 14 }
    }
}

impl Logging {
    /// These settings straight from the settings file, before anything else is loaded (so
    /// that loading is logged too). Defaults when it can't be read.
    pub fn peek() -> Logging {
        #[derive(Default, Deserialize)]
        #[serde(default)]
        struct Only {
            logging: Logging,
        }
        std::fs::read_to_string(crate::paths::config_file()).ok().and_then(|t| toml::from_str::<Only>(&t).ok()).unwrap_or_default().logging
    }
}

/// `data/logs`
pub fn dir() -> PathBuf {
    crate::paths::data_dir().join("logs")
}

/// One message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub at: DateTime<Local>,
    pub level: Level,
    /// The part of Captare it is about, see [`area`].
    pub area: String,
    pub text: String,
    /// How many times in a row it came.
    pub times: u32,
}

impl Entry {
    /// As in the log file; further lines of a message are indented, so no message can
    /// pass for another one.
    pub fn line(&self) -> String {
        let text = self.text.trim_end().replace("\r\n", "\n").replace('\r', "\n").replace('\n', "\n    ");
        let times = if self.times > 1 { format!(" (×{})", self.times) } else { String::new() };
        format!("{} {:<5} [{}] {text}{times}", self.at.format("%Y-%m-%d %H:%M:%S%.3f"), self.level, self.area)
    }
}

/// What a message is about, from the module that wrote it.
pub fn area(target: &str) -> &str {
    const AREAS: &[(&str, &str)] = &[
        ("captare_capture::record", "Recording"),
        ("captare_capture::hotkeys", "Hotkeys"),
        ("captare_capture::clipboard", "Clipboard"),
        ("captare_capture::notify", "Notifications"),
        ("captare_capture::services", "Desktop"),
        ("captare_capture::portal", "Desktop"),
        ("captare_capture::file_manager", "Desktop"),
        ("captare_capture", "Capture"),
        ("captare_upload::oauth", "Sign-in"),
        ("captare_upload::ai", "AI"),
        ("captare_upload::http", "Network"),
        ("captare_upload::sxcu", "Custom Uploaders"),
        ("captare_upload::syntax", "Custom Uploaders"),
        ("captare_upload", "Upload"),
        ("captare_tools::archive", "Archive"),
        ("captare_tools::watch", "Watch Folders"),
        ("captare_tools", "Tools"),
        ("captare_image", "Image"),
        ("captare_core::config", "Settings"),
        ("captare_core::history", "History"),
        ("captare_core", "Captare"),
        ("captare::updater", "Update"),
        ("captare::archiving", "Archive"),
        ("captare::tray", "Tray"),
        ("captare::ipc", "Commands"),
        ("captare::command", "Commands"),
        ("captare::cli", "Command Line"),
        ("captare::shell_integration", "Desktop"),
        ("captare::pipeline", "Tasks"),
        ("captare::headless", "Tasks"),
        ("captare::import", "Tasks"),
        ("captare::timing", "Timing"),
        ("captare::crash", "Crash"),
        ("captare::stall", "Freeze"),
        ("captare::ui::recording", "Recording"),
        ("captare::ui::overlay", "Capture"),
        ("captare::ui::archive_window", "Archive"),
        ("captare::ui::history_window", "History"),
        ("captare::ui::editor", "Editor"),
        ("captare::ui::tools", "Tools"),
        ("captare::ui::debug", "Debug"),
        ("captare::ui", "Interface"),
        ("captare", "Captare"),
    ];
    let within = |p: &str| target.strip_prefix(p).is_some_and(|rest| rest.is_empty() || rest.starts_with("::") || rest.starts_with('_'));
    AREAS.iter().find(|(p, _)| within(p)).map(|(_, a)| *a).unwrap_or_else(|| target.split("::").next().unwrap_or(target))
}

fn own(target: &str) -> bool {
    target == "captare" || target.starts_with("captare::") || target.starts_with("captare_")
}

// ---------------------------------------------------------------------------------------
// Hiding what must not be in a log

static SECRETS: RwLock<Vec<String>> = RwLock::new(Vec::new());

/// What is being typed into secret fields, by field, with the time of the last change.
static TYPED: RwLock<BTreeMap<String, (String, Instant)>> = RwLock::new(BTreeMap::new());
/// A typed value left alone this long may have been in use: it stays hidden once replaced.
const SETTLED: Duration = Duration::from_secs(10);

/// Never write the value being typed into `field`. Its beginnings, which can be ordinary
/// words, are hidden only until the next key.
pub fn hide_typed(field: &str, value: &str) {
    let before = TYPED.write().unwrap_or_else(|e| e.into_inner()).insert(field.to_string(), (value.to_string(), Instant::now()));
    if let Some((old, at)) = before
        && at.elapsed() >= SETTLED
    {
        hide_values([old.as_str()]);
    }
}

/// The ways `v` can appear in a message; none when it is too ordinary to hide.
fn forms(v: &str) -> Vec<String> {
    let v = v.trim();
    // Very short ones would black out ordinary words.
    if v.len() < 4 || matches!(v, "true" | "false" | "none") {
        return Vec::new();
    }
    let quoted = serde_json::to_string(v).unwrap_or_default();
    vec![v.to_string(), percent_encode(v), quoted.get(1..quoted.len().saturating_sub(1)).unwrap_or_default().to_string()]
}

/// Never write these values (saved passwords, keys and tokens). They add up: one that was
/// replaced may still show up in an error.
pub fn hide_values<'a>(values: impl IntoIterator<Item = &'a str>) {
    let mut s = SECRETS.write().unwrap_or_else(|e| e.into_inner());
    for v in values {
        for form in forms(v) {
            if !s.contains(&form) {
                s.push(form);
            }
        }
    }
    // The longest first: a value can contain another one.
    s.sort_by_key(|v| std::cmp::Reverse(v.len()));
}

fn percent_encode(v: &str) -> String {
    v.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-._~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

/// `text` without secrets, link parameters and the home folder's name.
pub fn hide(text: &str) -> String {
    // The query, fragment and sign-in part of links.
    static LINK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"(?i)\b([a-z][a-z0-9+.-]*://)(?:[^\s/@"'<>]*@)?([^\s?#"'<>]*)([?#][^\s"'<>]*)?"#).expect("valid"));
    // `"access_token": "…"`, `password=…`, `Bearer …`.
    static NAMED: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?i)((?:"[a-z0-9_.-]*(?:token|secret|password|passwd|passphrase|api[_-]?key|authorization|signature|deletehash|cookie|session)[a-z0-9_.-]*"\s*:\s*)|(?:\b[a-z0-9_.-]*(?:token|secret|password|passwd|passphrase|api[_-]?key|signature|deletehash)\s*=\s*))("(?:[^"\\]|\\.)*"|[^\s,;&}"]+)"#).expect("valid")
    });
    static SCHEME: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\b(Bearer|Basic|Digest|AWS4-HMAC-SHA256)\s+([A-Za-z0-9+/=._~-]{8,})[^\r\n]*").expect("valid"));
    let mut t = text.to_string();
    let typed: Vec<String> = TYPED.read().unwrap_or_else(|e| e.into_inner()).values().flat_map(|(v, _)| forms(v)).collect();
    let saved = SECRETS.read().unwrap_or_else(|e| e.into_inner());
    let mut secrets: Vec<&String> = saved.iter().chain(&typed).collect();
    if !typed.is_empty() {
        secrets.sort_by_key(|v| std::cmp::Reverse(v.len()));
    }
    for s in secrets {
        if t.contains(s.as_str()) {
            t = t.replace(s.as_str(), "[hidden]");
        }
    }
    if t.contains("://") {
        t = LINK.replace_all(&t, |c: &regex::Captures| format!("{}{}{}", &c[1], &c[2], if c.get(3).is_some() { "?…" } else { "" })).into_owned();
    }
    t = NAMED.replace_all(&t, "${1}[hidden]").into_owned();
    t = SCHEME
        .replace_all(&t, |c: &regex::Captures| {
            // "Basic settings" is no sign-in.
            let word = &c[1] != "Bearer" && c[2].bytes().all(|b| b.is_ascii_lowercase());
            if word { c[0].to_string() } else { format!("{} [hidden]", &c[1]) }
        })
        .into_owned();
    hide_home(&t)
}

fn hide_home(text: &str) -> String {
    static HOME: LazyLock<Option<Regex>> = LazyLock::new(|| home_pattern(&crate::paths::home().to_string_lossy()));
    match &*HOME {
        Some(r) => r.replace_all(text, "~$1").into_owned(),
        None => text.to_string(),
    }
}

/// Matches the folder `home` with either kind of slash, also doubled ones (`{:?}`).
fn home_pattern(home: &str) -> Option<Regex> {
    let parts: Vec<String> = home.split(['/', '\\']).filter(|p| !p.is_empty()).map(regex::escape).collect();
    // `/`, `/root` and `C:\` say nothing about anyone.
    if parts.len() < 2 {
        return None;
    }
    let start = if home.starts_with('/') { "/" } else { "" };
    Regex::new(&format!(r#"(?{}){start}{}([/\\"'\s:;,)\]]|$)"#, if cfg!(windows) { "im" } else { "m" }, parts.join(r"[/\\]+"))).ok()
}

// ---------------------------------------------------------------------------------------
// The logger

#[derive(Default)]
struct State {
    settings: Option<Logging>,
    entries: VecDeque<Arc<Entry>>,
    file: Option<(NaiveDate, File)>,
    /// The last message came again this often since it was written.
    repeats: u32,
    /// Writing failed: say so once.
    failed: bool,
}

struct Logger {
    stderr: Box<dyn Log>,
    state: Mutex<State>,
}

static LOGGER: OnceLock<Logger> = OnceLock::new();
/// Changes with every message.
static REVISION: AtomicU64 = AtomicU64::new(0);

/// Install the log. `stderr` also gets every message it wants (from `stderr_level` up).
/// Messages are marked as the command line tool's until [`is_app`].
pub fn init(stderr: Box<dyn Log>, stderr_level: LevelFilter, settings: Logging) {
    LazyLock::force(&STARTED);
    let level = settings.detail.level().max(stderr_level);
    let logger = LOGGER.get_or_init(|| Logger { stderr, state: Mutex::default() });
    logger.lock().settings = Some(settings);
    if log::set_logger(logger).is_ok() {
        STDERR_LEVEL.store(stderr_level as u64, Ordering::Relaxed);
        log::set_max_level(level);
    }
}

static STDERR_LEVEL: AtomicU64 = AtomicU64::new(0);

/// This process is the app, not a command that ends by itself; both write into one file.
pub fn is_app() {
    APP.store(true, Ordering::Relaxed);
}

static APP: AtomicBool = AtomicBool::new(false);

/// The settings changed.
pub fn configure(settings: Logging) {
    let Some(l) = LOGGER.get() else { return };
    let stderr = LevelFilter::iter().find(|f| *f as u64 == STDERR_LEVEL.load(Ordering::Relaxed)).unwrap_or(LevelFilter::Off);
    log::set_max_level(settings.detail.level().max(stderr));
    let mut s = l.lock();
    if !settings.enabled {
        s.file = None;
    }
    s.settings = Some(settings);
}

/// Changes whenever a message was added or removed.
pub fn revision() -> u64 {
    REVISION.load(Ordering::Acquire)
}

/// The messages in memory, oldest first.
pub fn entries() -> Vec<Arc<Entry>> {
    LOGGER.get().map(|l| l.lock().entries.iter().cloned().collect()).unwrap_or_default()
}

/// Empty the Debug Log window (the files stay).
pub fn clear() {
    if let Some(l) = LOGGER.get() {
        l.lock().entries.clear();
        REVISION.fetch_add(1, Ordering::Release);
    }
}

/// Today's log file, if there is one.
pub fn current_file() -> Option<PathBuf> {
    Some(file_for(Local::now().date_naive())).filter(|p| p.exists())
}

fn file_for(day: NaiveDate) -> PathBuf {
    dir().join(format!("captare-{}.log", day.format("%Y-%m-%d")))
}

impl Logger {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn wants(&self, m: &Metadata, detail: Detail) -> bool {
        let limit = match m.target() {
            t if own(t) => detail.level(),
            // Which TLS version, cipher and key exchange a server agreed to.
            t if t.starts_with("rustls") && detail == Detail::Everything => LevelFilter::Debug,
            t if t.starts_with("zbus") || t.starts_with("tracing") => LevelFilter::Error,
            _ => LevelFilter::Warn,
        };
        m.level() <= limit
    }
}

/// A message as it goes into the log. Hidden first: half of a secret at the cut would no
/// longer be recognized.
fn message(text: String) -> String {
    let mut text = hide(&text);
    if text.len() > MAX_MESSAGE {
        let cut = (0..=MAX_MESSAGE).rev().find(|i| text.is_char_boundary(*i)).unwrap_or(0);
        text.truncate(cut);
        text.push_str(" … (shortened)");
    }
    text
}

/// The window library reports an error whenever something still refers to a window that was
/// just closed. Nothing is wrong then. Some of its messages carry no target at all.
fn window_is_gone(target: &str, text: &str) -> bool {
    (target.is_empty() || target.starts_with("gpui")) && (text.contains("window not found") || text.contains("Invalid window handle"))
}

impl Log for Logger {
    fn enabled(&self, m: &Metadata) -> bool {
        let detail = self.lock().settings.as_ref().map(|s| s.detail).unwrap_or_default();
        self.wants(m, detail) || self.stderr.enabled(m)
    }

    fn log(&self, r: &Record) {
        if r.level() != Level::Error || !window_is_gone(r.target(), &r.args().to_string()) {
            self.stderr.log(r);
        }
        let detail = self.lock().settings.as_ref().map(|s| s.detail).unwrap_or_default();
        if !self.wants(r.metadata(), detail) {
            return;
        }
        // Formatted without the lock: a message's own formatting may log.
        let text = message(r.args().to_string());
        let mut level = r.level();
        if window_is_gone(r.target(), &text) {
            level = Level::Debug;
            if detail.level() < level {
                return;
            }
        }
        let entry = Entry { at: Local::now(), level, area: format!("{}{}", if APP.load(Ordering::Relaxed) { "" } else { "cli: " }, area(r.target())), text, times: 1 };
        self.lock().add(entry);
        REVISION.fetch_add(1, Ordering::Release);
    }

    fn flush(&self) {
        self.stderr.flush();
        let mut s = self.lock();
        s.write_repeats();
        if let Some((_, f)) = &mut s.file {
            let _ = f.sync_data();
        }
    }
}

impl State {
    fn add(&mut self, e: Entry) {
        // The same again (some libraries complain on every frame): count it.
        if let Some(last) = self.entries.back_mut()
            && last.level == e.level
            && last.text == e.text
            && last.area == e.area
        {
            let l = Arc::make_mut(last);
            l.times = l.times.saturating_add(1);
            l.at = e.at;
            self.repeats += 1;
            return;
        }
        self.write_repeats();
        self.write(&e.line());
        if self.entries.len() >= KEEP {
            self.entries.pop_front();
        }
        self.entries.push_back(Arc::new(e));
    }

    fn write_repeats(&mut self) {
        let n = std::mem::take(&mut self.repeats);
        if n > 0 && let Some(e) = self.entries.back() {
            let line = format!("{} {:<5} [{}] (the last message came {n} more times)", e.at.format("%Y-%m-%d %H:%M:%S%.3f"), e.level, e.area);
            self.write(&line);
        }
    }

    fn write(&mut self, line: &str) {
        if !self.settings.as_ref().is_some_and(|s| s.enabled) {
            return;
        }
        let today = Local::now().date_naive();
        let full = |f: &File| f.metadata().is_ok_and(|m| m.len() > MAX_FILE);
        if !self.file.as_ref().is_some_and(|(d, f)| *d == today && !full(f)) {
            let new_day = self.file.as_ref().is_some_and(|(d, _)| *d != today);
            let keep_days = self.settings.as_ref().map(|s| s.keep_days).unwrap_or(14);
            self.file = None;
            if new_day {
                let limit = std::time::Duration::from_secs(u64::from(keep_days.max(1)) * 24 * 60 * 60);
                let _ = clean_dir(&dir(), limit, MAX_TOTAL);
            }
            match open_for(today) {
                Ok(f) => self.file = Some((today, f)),
                Err(e) => return self.note_failure(&e),
            }
        }
        // One call per line: the command line tool appends to the same file.
        if let Some((_, f)) = &mut self.file
            && let Err(e) = f.write_all(format!("{line}\n").as_bytes())
        {
            self.file = None;
            self.note_failure(&e);
        }
    }

    /// A full disk must not stop Captare; the window says why the file ends.
    fn note_failure(&mut self, e: &std::io::Error) {
        if !std::mem::replace(&mut self.failed, true) {
            let text = hide(&format!("cannot write the log file in {}: {e}", dir().display()));
            self.entries.push_back(Arc::new(Entry { at: Local::now(), level: Level::Warn, area: "Captare".into(), text, times: 1 }));
        }
    }
}

fn open_for(day: NaiveDate) -> std::io::Result<File> {
    crate::fsutil::ensure_private_dir(&dir()).map_err(std::io::Error::other)?;
    let path = file_for(day);
    if std::fs::metadata(&path).is_ok_and(|m| m.len() > MAX_FILE) {
        let free = (1..1000).map(|n| path.with_extension(format!("{n}.log"))).find(|p| !p.exists());
        if let Some(p) = free {
            std::fs::rename(&path, p)?;
        }
    }
    append(&path)
}

fn append(path: &Path) -> std::io::Result<File> {
    let mut o = std::fs::OpenOptions::new();
    o.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600).custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
    }
    o.open(path)
}

/// Delete logs and crash reports older than `keep_days`, and the oldest ones beyond
/// [`MAX_TOTAL`]. Only files named as Captare names them.
pub fn clean_up(keep_days: u32) {
    let limit = std::time::Duration::from_secs(u64::from(keep_days.max(1)) * 24 * 60 * 60);
    let removed = clean_dir(&dir(), limit, MAX_TOTAL);
    if removed > 0 {
        log::info!("removed {removed} old log files");
    }
}

fn clean_dir(dir: &Path, limit: std::time::Duration, max_total: u64) -> usize {
    let mut files: Vec<(std::time::SystemTime, u64, PathBuf)> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| {
            let n = e.file_name().to_string_lossy().into_owned();
            n.starts_with("captare-") && n.ends_with(".log") || n.starts_with("crash-") && n.ends_with(".txt")
        })
        .filter_map(|e| {
            let m = e.metadata().ok().filter(|m| m.is_file())?;
            Some((m.modified().ok()?, m.len(), e.path()))
        })
        .collect();
    // Newest first.
    files.sort_by_key(|f| std::cmp::Reverse(f.0));
    let (mut total, mut removed) = (0u64, 0);
    for (at, len, path) in files {
        total += len;
        let old = at.elapsed().is_ok_and(|age| age > limit);
        if (old || total > max_total) && std::fs::remove_file(&path).is_ok() {
            removed += 1;
        }
    }
    removed
}

/// For [`tail_before`]: everything of `day`, except what this run wrote.
fn end_of_day(day: NaiveDate) -> DateTime<Local> {
    let end = day.and_hms_milli_opt(23, 59, 59, 999).and_then(|t| t.and_local_timezone(Local).latest());
    end.map_or(*STARTED, |t| t.min(*STARTED))
}

/// The end of the log as it was at `cut`: at most `lines` lines from that day's files,
/// written before it. Not simply the newest file: by the time a crash is collected the new
/// run (and any command run since) has written its own lines, and a crash late at night
/// is in the day before's file.
fn tail_before(dir: &Path, cut: DateTime<Local>, lines: usize) -> String {
    // Lines start with this; the same width, so they compare as text.
    let cut = cut.format("%Y-%m-%d %H:%M:%S%.3f").to_string();
    let day = format!("captare-{}", &cut[..10]);
    // The day's file and the ones it was rotated into (captare-DAY.N.log), oldest first.
    let mut files: Vec<(std::time::SystemTime, PathBuf)> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| {
            let n = e.file_name().to_string_lossy().into_owned();
            n.starts_with(&day) && n.ends_with(".log")
        })
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .collect();
    files.sort();
    let read = |path: &Path| -> std::io::Result<Vec<u8>> {
        let mut f = File::open(path)?;
        let len = f.metadata()?.len();
        f.seek(SeekFrom::Start(len.saturating_sub(MAX_FILE)))?;
        let mut v = Vec::new();
        f.take(MAX_FILE).read_to_end(&mut v)?;
        Ok(v)
    };
    let mut kept: VecDeque<String> = VecDeque::new();
    for (_, path) in files {
        let text = String::from_utf8_lossy(&read(&path).unwrap_or_default()).into_owned();
        // A line without a time (the rest of a long message) goes with the line before.
        let mut keep = false;
        for line in text.lines() {
            if let Some(at) = line.get(..cut.len()).filter(|t| t.as_bytes().first().is_some_and(u8::is_ascii_digit) && t.as_bytes()[4] == b'-') {
                keep = at < cut.as_str();
            }
            if keep {
                if kept.len() == lines {
                    kept.pop_front();
                }
                kept.push_back(line.to_string());
            }
        }
    }
    Vec::from(kept).join("\n")
}

// ---------------------------------------------------------------------------------------
// Crashes

/// How the run before this one ended, when it didn't quit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LastRun {
    /// It crashed; the report.
    Crashed(PathBuf),
    /// It stopped reacting and never came back, until it was ended; the report.
    Froze(PathBuf),
    /// It was gone without a word: ended by the system or the user, or a power cut. What is
    /// known of its end.
    Vanished(String),
}

/// The running app's entry in the log folder (`running-PID.txt`). A crash is written into
/// it; quitting removes it.
pub struct Session {
    path: PathBuf,
    file: File,
}

static CRASHED: AtomicBool = AtomicBool::new(false);

/// When this process started (first asked for by [`init`]): its own lines are no crash's.
static STARTED: LazyLock<DateTime<Local>> = LazyLock::new(Local::now);

impl Session {
    /// Look at what earlier runs left, then begin this one. Only for the one running app
    /// (it must hold the instance lock). `about`: first lines of a crash report.
    pub fn begin(about: &str) -> (std::io::Result<Session>, Option<LastRun>) {
        let last = Self::collect(&dir());
        let begin = || {
            crate::fsutil::ensure_private_dir(&dir()).map_err(std::io::Error::other)?;
            let path = dir().join(format!("running-{}.txt", std::process::id()));
            let _ = std::fs::remove_file(&path);
            let mut file = append(&path)?;
            file.write_all(format!("{}\n", hide(about)).as_bytes())?;
            Ok(Session { path, file })
        };
        (begin(), last)
    }

    fn collect(dir: &Path) -> Option<LastRun> {
        let mut last = None;
        for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if !(name.starts_with("running-") && name.ends_with(".txt")) {
                continue;
            }
            let path = e.path();
            let text = std::fs::read(&path).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default();
            let froze = !text.contains(CRASH_MARK) && text.lines().rev().find(|l| l.starts_with(STALL_MARK) || l.starts_with(REACTS_MARK)).is_some_and(|l| l.starts_with(STALL_MARK));
            if froze || text.contains(CRASH_MARK) {
                let at: DateTime<Local> = e.metadata().and_then(|m| m.modified()).map(DateTime::from).unwrap_or_else(|_| Local::now());
                let report = dir.join(format!("crash-{}.txt", at.format("%Y-%m-%d-%H%M%S")));
                // The crash's own message is logged just after the report is written; this
                // run's lines begin when it started.
                // After a freeze was noted other threads went on for as long as it lasted.
                let cut = if froze { end_of_day(at.date_naive()) } else { (at + chrono::Duration::seconds(5)).min(*STARTED) };
                let full = format!("{}\n\nThe last messages:\n{}\n", text.trim_end(), tail_before(dir, cut, 300));
                if crate::fsutil::atomic_write(&report, full.as_bytes(), 0o600).is_ok() {
                    last = Some(if froze { LastRun::Froze(report) } else { LastRun::Crashed(report) });
                }
            } else if last.is_none() {
                last = Some(LastRun::Vanished(Self::end_of(dir, &text)));
            }
            let _ = std::fs::remove_file(&path);
        }
        last
    }

    /// What is known of a run that was gone without a word: its last message, and freezes
    /// it got over (being ended right after one is no coincidence).
    fn end_of(dir: &Path, session: &str) -> String {
        let names = std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.file_name().to_string_lossy().into_owned());
        let mut days: Vec<NaiveDate> = names.filter_map(|n| n.strip_prefix("captare-")?.get(..10)?.parse().ok()).collect();
        days.sort_unstable();
        days.dedup();
        // Today's file can have this run's lines only.
        let tail = days.into_iter().rev().take(3).map(|d| tail_before(dir, end_of_day(d), 100)).find(|t| !t.is_empty()).unwrap_or_default();
        let mut s = match tail.lines().rfind(|l| l.starts_with(|c: char| c.is_ascii_digit())) {
            Some(l) => format!("its last message: {}", l.chars().take(300).collect::<String>()),
            None => "it left no messages".into(),
        };
        let freezes = session.lines().filter(|l| l.starts_with(REACTS_MARK)).count();
        if let Some(l) = session.lines().rfind(|l| l.starts_with(REACTS_MARK)) {
            s.push_str(&format!("; it froze {freezes} time(s) before, the last: {l}"));
        }
        s
    }

    /// Add a line about how the run goes: `mark` ([`STALL_MARK`] or [`REACTS_MARK`]), the
    /// time and `text`.
    pub fn note(&self, mark: &str, text: &str) {
        let line = hide(text).replace('\n', " ");
        let mut f = &self.file;
        let _ = f.write_all(format!("{mark} {}: {line}\n", Local::now().format("%Y-%m-%d %H:%M:%S")).as_bytes());
    }

    /// For a crash handler that can only write to an open file.
    pub fn file(&self) -> &File {
        &self.file
    }

    /// Captare quits as it should.
    pub fn end(self) {
        log::logger().flush();
        let Session { path, file } = self;
        drop(file);
        if !CRASHED.load(Ordering::SeqCst) {
            let _ = std::fs::remove_file(path);
        }
    }

    /// Write a crash into the report.
    pub fn crash(&self, details: &str) {
        CRASHED.store(true, Ordering::SeqCst);
        let mut f = &self.file;
        let _ = f.write_all(format!("\n{CRASH_MARK} {}\n{}\n", Local::now().format("%Y-%m-%d %H:%M:%S"), hide(details)).as_bytes());
        let _ = f.sync_all();
    }
}

/// Whether a crash was written already (a panic ends in an abort, which is one crash).
pub fn crashed() -> bool {
    CRASHED.load(Ordering::SeqCst)
}

/// Starts the crash part of a report.
pub const CRASH_MARK: &str = "Captare crashed";
/// Starts a line about the windows not reacting, and one about the end of that.
pub const STALL_MARK: &str = "Not reacting";
pub const REACTS_MARK: &str = "Reacting again";

/// The latest crash report.
pub fn newest_crash() -> Option<PathBuf> {
    std::fs::read_dir(dir())
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("crash-")))
        .max()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets_links_and_tokens_are_hidden() {
        hide_values(["hunter2-\"quoted\"", "p@ss word/1", "abc", "true"]);
        assert_eq!(hide("login with p@ss word/1 failed"), "login with [hidden] failed");
        assert_eq!(hide("sent p%40ss%20word%2F1"), "sent [hidden]");
        assert_eq!(hide(r#"{"x":"hunter2-\"quoted\""}"#), r#"{"x":"[hidden]"}"#);
        assert_eq!(hide("abc is true"), "abc is true");
        assert_eq!(hide("GET https://user:pw@host.example/a/b?key=1&x=2#f now"), "GET https://host.example/a/b?… now");
        assert_eq!(hide("https://host.example/a (200)"), "https://host.example/a (200)");
        assert_eq!(hide(r#"{"access_token": "ey.J", "expires_in": 3600}"#), r#"{"access_token": [hidden], "expires_in": 3600}"#);
        assert_eq!(hide("client_secret=abcdef&grant=x"), "client_secret=[hidden]&grant=x");
        assert_eq!(hide("Authorization: Bearer abcdefgh.ijkl"), "Authorization: Bearer [hidden]");
        assert_eq!(hide("Authorization: Basic dXNlcjpwYXNz"), "Authorization: Basic [hidden]");
        // Ordinary words stay.
        assert_eq!(hide("activation token: yes; Basic settings"), "activation token: yes; Basic settings");
    }

    #[test]
    fn closing_a_window_is_no_error() {
        assert!(window_is_gone("gpui::window", "window not found"));
        assert!(window_is_gone("", "window not found") && !window_is_gone("", "device lost"));
        assert!(window_is_gone("gpui_windows::window", "Invalid window handle. (0x80070578)"));
        assert!(!window_is_gone("gpui::window", "device lost") && !window_is_gone("captare::app", "window not found"));
    }

    #[test]
    fn a_secret_at_the_cut_of_a_long_message_is_hidden() {
        hide_values(["correct-horse-battery"]);
        let m = message(format!("{} correct-horse-battery {}", "x".repeat(MAX_MESSAGE - 10), "y".repeat(100)));
        assert!(!m.contains("correct") && m.ends_with("(shortened)"), "{}", &m[MAX_MESSAGE - 20..]);
    }

    #[test]
    fn a_password_being_typed_does_not_hide_ordinary_words() {
        let mut s = crate::config::Secrets::default();
        let full = "gallery-2026!";
        for n in 1..=full.len() {
            s.set_typed("test.typed", &full[..n]);
            if n >= 4 {
                assert!(!hide(&format!("sent {}", &full[..n])).contains("gall"));
            }
        }
        assert_eq!(hide("the gallery opened"), "the gallery opened");
        assert_eq!(hide(&format!("sent {full}")), "sent [hidden]");
    }

    #[test]
    fn the_home_folder_is_not_named() {
        let on = |home: &str, text: &str| home_pattern(home).map(|r| r.replace_all(text, "~$1").into_owned());
        assert_eq!(on(r"C:\Users\Jo Doe", r#"saved C:\Users\Jo Doe\a.png, "C:\\Users\\Jo Doe\\b" and C:/Users/Jo Doe"#).unwrap(), r#"saved ~\a.png, "~\\b" and ~"#);
        assert_eq!(on("/home/jo", "/home/jo/x /home/joan/y").unwrap(), "~/x /home/joan/y");
        assert!(on("/root", "/root/x").is_none());
    }

    #[test]
    fn messages_name_their_area() {
        assert_eq!(area("captare_upload::builtin::ftp"), "Upload");
        assert_eq!(area("captare_upload::http"), "Network");
        assert_eq!(area("captare_capture::record::native"), "Recording");
        assert_eq!(area("captare::archiving_remote"), "Archive");
        assert_eq!(area("captare::ui::tools_more::gif"), "Tools");
        assert_eq!(area("captare::app"), "Captare");
        assert_eq!(area("gpui_windows::events"), "gpui_windows");
        assert!(own("captare_core") && own("captare") && !own("captarex"));
    }

    fn entry(text: &str) -> Entry {
        Entry { at: Local::now(), level: Level::Info, area: "Upload".into(), text: text.into(), times: 1 }
    }

    #[test]
    fn a_message_cannot_pass_for_another_and_repeats_are_counted() {
        let l = entry("one\r\n2026-01-01 00:00:00.000 ERROR [X] two").line();
        assert_eq!(l.lines().count(), 2);
        assert!(l.lines().nth(1).unwrap().starts_with("    2026"));
        let mut s = State::default();
        for t in ["a", "a", "a", "b"] {
            s.add(entry(t));
        }
        assert_eq!(s.entries.iter().map(|e| (e.text.as_str(), e.times)).collect::<Vec<_>>(), [("a", 3), ("b", 1)]);
        for i in 0..KEEP + 5 {
            s.add(entry(&i.to_string()));
        }
        assert_eq!(s.entries.len(), KEEP);
    }

    #[test]
    fn old_logs_go_and_other_files_stay() {
        let d = tempfile::tempdir().unwrap();
        for n in ["captare-2026-01-01.log", "captare-2026-01-02.log", "crash-x.txt", "notes.txt", "other.log"] {
            std::fs::write(d.path().join(n), [0u8; 100]).unwrap();
        }
        assert_eq!(clean_dir(d.path(), std::time::Duration::from_secs(1000), 1000), 0);
        std::thread::sleep(std::time::Duration::from_millis(30));
        assert_eq!(clean_dir(d.path(), std::time::Duration::from_millis(1), 1000), 3);
        assert!(d.path().join("notes.txt").exists() && d.path().join("other.log").exists());
    }

    #[test]
    fn a_crash_report_ends_with_the_crashed_runs_lines() {
        use chrono::TimeZone;
        let d = tempfile::tempdir().unwrap();
        std::fs::write(
            d.path().join("captare-2026-03-04.log"),
            "2026-03-04 23:59:00.000 INFO  [app] before\n    second line\n2026-03-04 23:59:58.000 ERROR [app] boom\n2026-03-04 23:59:59.500 INFO  [app] new run\n",
        )
        .unwrap();
        // The next day's file (the new run, or a command since) is not the crash's.
        std::fs::write(d.path().join("captare-2026-03-05.log"), "2026-03-05 00:00:01.000 INFO  [app] tomorrow\n").unwrap();
        let cut = Local.with_ymd_and_hms(2026, 3, 4, 23, 59, 59).unwrap();
        assert_eq!(tail_before(d.path(), cut, 300), "2026-03-04 23:59:00.000 INFO  [app] before\n    second line\n2026-03-04 23:59:58.000 ERROR [app] boom");
        assert_eq!(tail_before(d.path(), cut, 1), "2026-03-04 23:59:58.000 ERROR [app] boom");
    }

    #[test]
    fn a_crash_is_found_at_the_next_start() {
        let d = tempfile::tempdir().unwrap();
        assert_eq!(Session::collect(d.path()), None);
        std::fs::write(d.path().join("running-1.txt"), "Captare 1\n").unwrap();
        assert_eq!(Session::collect(d.path()), Some(LastRun::Vanished("it left no messages".into())));
        std::fs::write(d.path().join("running-2.txt"), format!("Captare 1\n\n{CRASH_MARK} now\nboom\n")).unwrap();
        let Some(LastRun::Crashed(p)) = Session::collect(d.path()) else { panic!("no report") };
        assert!(std::fs::read_to_string(p).unwrap().contains("boom"));
        assert_eq!(Session::collect(d.path()), None);
    }

    #[test]
    fn a_run_ended_while_it_was_frozen_leaves_a_report() {
        let d = tempfile::tempdir().unwrap();
        let file = d.path().join("running-1.txt");
        let s = Session { path: file.clone(), file: append(&file).unwrap() };
        s.note(STALL_MARK, "for 2 s; before that: clicked: Emoji\nmore");
        drop(s);
        let Some(LastRun::Froze(p)) = Session::collect(d.path()) else { panic!("no report") };
        let text = std::fs::read_to_string(p).unwrap();
        assert!(text.contains("clicked: Emoji more") && text.starts_with(STALL_MARK), "{text}");

        // It came back, and ended later: no report, but the freeze is named.
        let s = Session { path: file.clone(), file: append(&file).unwrap() };
        s.note(STALL_MARK, "for 2 s");
        s.note(REACTS_MARK, "after 7 s");
        drop(s);
        std::fs::write(d.path().join("captare-2026-03-04.log"), "2026-03-04 23:59:00.000 INFO  [app] capture cancelled\n").unwrap();
        let Some(LastRun::Vanished(why)) = Session::collect(d.path()) else { panic!("a report") };
        assert!(why.contains("capture cancelled") && why.contains("after 7 s"), "{why}");
    }
}
