//! `captare config …`. Only `config.toml` is read or written here: secrets (API keys,
//! tokens, passwords) live in `secrets.toml` and are never printed or changed by the
//! command line. Every change is checked before it is saved, and a running app is told
//! to reload its settings.

use std::io::IsTerminal;

use anyhow::{Context, anyhow, bail};
use captare_core::{Config, fsutil, paths};

use super::run::{load_config, tell_running};
use super::{ConfigCmd, Out, usage};
use crate::command::Command;

/// Key names that look like credentials: never shown, never set from here.
fn secret_like(key: &str) -> bool {
    // By whole words (`max_tokens` is a number, not a token), or at the end of a word run
    // together (`accesstoken`, `x-api-key`).
    let k = format!("_{}_", key.to_ascii_lowercase().replace(['-', '.', ' '], "_"));
    let words: Vec<&str> = k.split('_').filter(|w| !w.is_empty()).collect();
    ["token", "password", "passwd", "secret", "api_key", "apikey", "passphrase", "private_key", "credential", "credentials", "authorization", "cookie", "cookies"]
        .iter()
        .any(|s| if s.contains('_') { k.contains(&format!("_{s}_")) } else { words.iter().any(|w| w.ends_with(s)) })
}

/// Replace values under secret-looking keys (should a user have put one in the file).
fn redact(v: &mut toml::Value) {
    match v {
        toml::Value::Table(t) => {
            for (k, val) in t.iter_mut() {
                if secret_like(k) && !matches!(val, toml::Value::Table(_)) {
                    *val = toml::Value::String("<hidden>".into());
                } else {
                    redact(val);
                }
            }
        }
        toml::Value::Array(a) => a.iter_mut().for_each(redact),
        _ => {}
    }
}

/// Split `a.b.0.c` into segments.
fn segments(key: &str) -> anyhow::Result<Vec<&str>> {
    let s: Vec<&str> = key.split('.').collect();
    if key.is_empty() || s.iter().any(|p| p.is_empty()) {
        return Err(usage(format!("`{key}` is not a setting name (e.g. capture.backend)")));
    }
    Ok(s)
}

fn lookup<'a>(v: &'a toml::Value, path: &[&str]) -> Option<&'a toml::Value> {
    path.iter().try_fold(v, |cur, seg| match cur {
        toml::Value::Table(t) => t.get(*seg),
        toml::Value::Array(a) => seg.parse::<usize>().ok().and_then(|i| a.get(i)),
        _ => None,
    })
}

fn lookup_mut<'a>(v: &'a mut toml::Value, path: &[&str]) -> Option<&'a mut toml::Value> {
    path.iter().try_fold(v, |cur, seg| match cur {
        toml::Value::Table(t) => t.get_mut(*seg),
        toml::Value::Array(a) => seg.parse::<usize>().ok().and_then(move |i| a.get_mut(i)),
        _ => None,
    })
}

/// A value typed on the command line: TOML if it parses, else plain text.
fn parse_value(s: &str) -> toml::Value {
    toml::from_str::<toml::Table>(&format!("v = {s}")).ok().and_then(|mut t| t.remove("v")).unwrap_or_else(|| toml::Value::String(s.to_string()))
}

/// Folder and file settings, by their last name part.
const PATH_SETTINGS: [&str; 10] = [
    "output_dir",
    "screenshots_dir",
    "second_dir",
    "path",
    "key_file",
    "folder",
    "capture_file",
    "finished_file",
    "action_file",
    "error_file",
];

/// A folder or file typed for `key` as the app needs it: `~` expanded and a relative path
/// made full from the current folder (the app runs elsewhere, so it would mean another
/// place). Other settings, and an empty value, stay as typed.
fn path_value(key: &str, raw: &str) -> String {
    if !key.rsplit('.').next().is_some_and(|last| PATH_SETTINGS.contains(&last)) {
        return raw.to_string();
    }
    let toml::Value::String(text) = parse_value(raw) else { return raw.to_string() };
    if text.trim().is_empty() {
        return raw.to_string();
    }
    let p = fsutil::expand_home(&text);
    std::path::absolute(&p).unwrap_or(p).display().to_string()
}

/// Settings present in `input` that do not survive loading (unknown or misspelled).
fn unknown_keys(input: &toml::Value, normalized: &toml::Value, prefix: &str) -> Vec<String> {
    let mut out = Vec::new();
    if let (toml::Value::Table(a), toml::Value::Table(b)) = (input, normalized) {
        for (k, v) in a {
            let name = if prefix.is_empty() { k.clone() } else { format!("{prefix}.{k}") };
            match b.get(k) {
                None => out.push(name),
                Some(n) => out.extend(unknown_keys(v, n, &name)),
            }
        }
    }
    out
}

fn to_value(c: &Config) -> anyhow::Result<toml::Value> {
    toml::Value::try_from(c).context("serializing the settings")
}

/// Set `key` to `raw` in `config`, checking that the result is a valid config in which
/// the new value took effect.
pub fn set_value(config: &Config, key: &str, raw: &str) -> anyhow::Result<Config> {
    let path = segments(key)?;
    if path.iter().any(|p| secret_like(p)) {
        return Err(usage(format!("`{key}` looks like a credential: those are kept in the app's secure storage, set them in the app")));
    }
    let mut tree = to_value(config)?;
    let (last, parent_path) = path.split_last().expect("not empty");
    let parent = lookup_mut(&mut tree, parent_path).ok_or_else(|| anyhow!("unknown setting `{key}` (see `captare config show`)"))?;
    let existing = lookup(parent, &[last]).cloned();
    let mut value = parse_value(raw);
    // A text setting stays text even if the word looks like a number or boolean.
    if matches!(existing, Some(toml::Value::String(_))) && !value.is_str() {
        value = toml::Value::String(raw.to_string());
    }
    // A number with a fraction can be given without one.
    if let (Some(toml::Value::Float(_)), toml::Value::Integer(i)) = (&existing, &value) {
        value = toml::Value::Float(*i as f64);
    }
    match parent {
        toml::Value::Table(t) => {
            t.insert(last.to_string(), value.clone());
        }
        toml::Value::Array(a) => {
            let i: usize = last.parse().map_err(|_| anyhow!("unknown setting `{key}`"))?;
            *a.get_mut(i).ok_or_else(|| anyhow!("unknown setting `{key}` (index out of range)"))? = value.clone();
        }
        _ => bail!("unknown setting `{key}`"),
    }
    let new: Config = tree.clone().try_into().map_err(|e: toml::de::Error| anyhow!("invalid value for `{key}`: {}", e.message()))?;
    // Unknown keys are silently ignored when loading: make sure the value is really used.
    let back = to_value(&new)?;
    let used = lookup(&back, &path);
    // A field cleared to its default/empty may be omitted by `skip_serializing_if`.
    if used.is_none() && existing.is_some() {
        return Ok(new);
    }
    const SKIPPED_DEFAULTS: &[&str] = &[
        "output.second_dir",
        "general.file_manager",
        "general.sounds.capture_file",
        "general.sounds.finished_file",
        "general.sounds.action_file",
        "general.sounds.error_file",
        "archive.last_run",
        "backup.last_run",
        "backup.last_failed",
        "task.window_filename_template",
        "notifications.buttons",
    ];
    if used.is_none() && SKIPPED_DEFAULTS.contains(&key) {
        return Ok(new);
    }
    // An empty list may be left out of the file.
    if used.is_none() && value.as_array().is_some_and(|a| a.is_empty()) && set_value(config, key, "[\"x\"]").is_ok() {
        return Ok(new);
    }
    if !used.is_some_and(|b| same_value(b, &value)) {
        if existing.is_none() && used.is_none() {
            bail!("unknown setting `{key}` (see `captare config show`)");
        }
        bail!("invalid value for `{key}`: {raw}");
    }
    Ok(new)
}

/// Refuse a value of `key` that has the right type but can't work: it would only show at
/// the next upload or recording.
fn check_meaning(new: &Config, key: &str, registry: &captare_upload::Registry) -> anyhow::Result<()> {
    use captare_upload::DataKind as K;
    let path = segments(key)?;
    let tree = to_value(new)?;
    let given = lookup(&tree, &path);
    // Public hosts take only encrypted backups, however the two settings are changed.
    if matches!(path[..], ["backup", "destination" | "encrypt"])
        && let Some(id) = new.backup.destination.as_deref()
    {
        let secrets = captare_core::config::Secrets::load();
        match crate::backup::targets(registry, new, &secrets).into_iter().find(|t| t.id == id) {
            None => bail!("invalid value for `{key}`: {id:?} isn't a destination that takes files (see `captare backup destinations`)"),
            Some(t) if t.public && !new.backup.encrypt => {
                bail!("anyone with a link can download from {}: turn on `backup.encrypt` before backing up there", t.name)
            }
            Some(_) => {}
        }
    }
    let kind = match path[..] {
        [.., "fps" | "gif_fps"] => {
            return match given.and_then(|v| v.as_integer()) {
                Some(n) if !(1..=240).contains(&n) => Err(anyhow!("invalid value for `{key}`: {n} (1 to 240)")),
                _ => Ok(()),
            };
        }
        [.., "image_destination"] | [.., "fallbacks", "image"] => K::Image,
        [.., "text_destination"] | [.., "fallbacks", "text"] => K::Text,
        [.., "file_destination"] | [.., "fallbacks", "file"] => K::File,
        [.., "url_shortener"] | [.., "fallbacks", "url"] => K::Url,
        _ => return Ok(()),
    };
    let ids = match given {
        Some(toml::Value::Array(a)) => a.iter().filter_map(|v| v.as_str()).collect(),
        Some(v) => v.as_str().into_iter().collect::<Vec<_>>(),
        None => vec![],
    };
    // Empty: that uploader is turned off (a fallback can't be empty).
    let off = !path.contains(&"fallbacks");
    for id in ids {
        if id.is_empty() && off {
            continue;
        }
        if !registry.get(id).is_some_and(|u| u.kinds().contains(&kind)) {
            bail!("invalid value for `{key}`: no such destination {id:?} (see `captare destinations list`)");
        }
    }
    Ok(())
}

/// Whether a setting came back as it was given. Most numbers with a fraction are kept in
/// single precision, so 0.3 comes back as 0.30000001192092896.
fn same_value(back: &toml::Value, given: &toml::Value) -> bool {
    match (back, given) {
        (toml::Value::Float(b), toml::Value::Float(g)) => b == g || *b as f32 == *g as f32,
        _ => back == given,
    }
}

fn print_value(v: &toml::Value, out: Out) -> anyhow::Result<()> {
    if out.json {
        out.json(v);
        return Ok(());
    }
    match v {
        toml::Value::String(s) => out.line(s),
        toml::Value::Table(t) => out.line(toml::to_string_pretty(t)?.trim_end()),
        other => out.line(other),
    }
    Ok(())
}

pub fn run(cmd: &ConfigCmd, out: Out) -> anyhow::Result<()> {
    match cmd {
        ConfigCmd::Path => {
            if out.json {
                out.json(&serde_json::json!({ "config": super::path_text(&paths::config_file()), "exists": paths::config_file().exists() }));
            } else {
                out.line(paths::config_file().display());
            }
            Ok(())
        }
        ConfigCmd::Show => {
            let mut v = to_value(&load_config()?)?;
            redact(&mut v);
            print_value(&v, out)
        }
        ConfigCmd::Get { key } => {
            let path = segments(key)?;
            let mut v = to_value(&load_config()?)?;
            redact(&mut v);
            let found = lookup(&v, &path).ok_or_else(|| anyhow!("no setting `{key}` (see `captare config show`)"))?;
            if path.iter().any(|p| secret_like(p)) {
                bail!("`{key}` looks like a credential and is not shown");
            }
            print_value(found, out)
        }
        ConfigCmd::Set { key, value } => {
            let config = load_config()?;
            let value = &path_value(key, value);
            let new = set_value(&config, key, value)?;
            check_meaning(&new, key, &captare_upload::Registry::load(&new))?;
            new.save().context("saving the settings")?;
            log::info!("setting {key} changed");
            tell_running(Command::ReloadConfig);
            out.info(format!("{key} = {value}"));
            Ok(())
        }
        ConfigCmd::Check => {
            let path = paths::config_file();
            let text = match std::fs::read_to_string(&path) {
                Ok(t) => t,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    out.info(format!("{} does not exist; the defaults are used", path.display()));
                    return Ok(());
                }
                Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
            };
            let warnings = check_text(&text).map_err(|e| anyhow!("{}: {e}", path.display()))?;
            log::debug!("{} is valid, with {} unknown settings", path.display(), warnings.len());
            for w in &warnings {
                eprintln!("captare: warning: unknown setting `{w}` is ignored");
            }
            if out.json {
                out.json(&serde_json::json!({ "file": super::path_text(&path), "valid": true, "unknown": warnings }));
            } else {
                out.info(format!("{} is valid", path.display()));
            }
            Ok(())
        }
        ConfigCmd::Edit => edit(out),
    }
}

/// Parse a config file's text; returns the unknown settings it contains.
pub fn check_text(text: &str) -> anyhow::Result<Vec<String>> {
    let c = Config::parse(text).map_err(|e| anyhow!("{}", e.to_string().trim_end()))?;
    let input: toml::Value = toml::from_str(text)?;
    Ok(unknown_keys(&input, &to_value(&c)?, ""))
}

/// The editor for `config edit`: the user's choice, else the one every system has.
fn editor(visual: Option<String>, editor: Option<String>) -> String {
    let set = |v: Option<String>| v.filter(|s| !s.trim().is_empty());
    set(visual).or_else(|| set(editor)).unwrap_or_else(|| if cfg!(windows) { "notepad" } else { "vi" }.into())
}

/// The editor setting as a program and its arguments. A program whose path has spaces
/// (`C:\Program Files\…\notepad++.exe`) can be quoted, or given alone unquoted.
fn editor_command(editor: &str) -> Option<(String, Vec<String>)> {
    let editor = editor.trim();
    let words = |s: &str| s.split_whitespace().map(str::to_string).collect::<Vec<_>>();
    if let Some(q) = editor.chars().next().filter(|c| matches!(c, '"' | '\''))
        && let Some((program, rest)) = editor[1..].split_once(q)
    {
        return (!program.is_empty()).then(|| (program.to_string(), words(rest)));
    }
    if std::path::Path::new(editor).is_file() {
        return Some((editor.to_string(), Vec::new()));
    }
    let mut all = words(editor);
    (!all.is_empty()).then(|| (all.remove(0), all))
}

/// The program to start for `program`. Windows starts only `.exe` files found by a bare
/// name, so `code` (code.cmd) would not be found: look along PATH with PATHEXT, as a shell
/// does. Elsewhere, and for a name with a folder or an extension, as given.
fn resolve_program(program: &str, path: Option<std::ffi::OsString>, pathext: Option<String>) -> std::path::PathBuf {
    let p = std::path::Path::new(program);
    if !cfg!(windows) || p.extension().is_some() || p.components().count() != 1 {
        return p.to_path_buf();
    }
    let exts = pathext.filter(|e| !e.trim().is_empty()).unwrap_or_else(|| ".COM;.EXE;.BAT;.CMD".into());
    let dirs = path.map(|p| std::env::split_paths(&p).collect::<Vec<_>>()).unwrap_or_default();
    dirs.iter()
        .flat_map(|d| exts.split(';').filter(|e| !e.is_empty()).map(move |e| d.join(format!("{program}{}", e.to_ascii_lowercase()))))
        .find(|c| c.is_file())
        .unwrap_or_else(|| p.to_path_buf())
}

/// An editor that hands the file to a window and ends at once (Windows 11's Notepad, `code`
/// without `-w`): wait until the file is saved. `None` after an hour without a change.
fn wait_for_save(file: &std::path::Path, before: &str) -> anyhow::Result<Option<String>> {
    eprintln!("captare: the editor runs on its own; save the file and Captare goes on (it waits up to an hour)");
    let tick = std::time::Duration::from_millis(500);
    let until = std::time::Instant::now() + std::time::Duration::from_secs(60 * 60);
    while std::time::Instant::now() < until {
        std::thread::sleep(tick);
        let text = std::fs::read_to_string(file).unwrap_or_else(|_| before.to_string());
        if text != before {
            // Saving may take more than one write.
            std::thread::sleep(tick * 2);
            return Ok(Some(std::fs::read_to_string(file)?));
        }
    }
    Ok(None)
}

fn edit(out: Out) -> anyhow::Result<()> {
    let terminal = std::io::stdin().is_terminal();
    // On Windows the editor has a window of its own, so no terminal is needed; captare.exe
    // started directly has none, only through captare.com (see the `console` module).
    if !terminal && !cfg!(windows) {
        return Err(usage("`config edit` needs a terminal; use `config set` in scripts"));
    }
    let path = paths::config_file();
    let original = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => toml::to_string_pretty(&Config::default())?,
        Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
    };
    // Edit a private copy; the real file is only replaced by a valid version.
    let dir = paths::runtime_dir().join("cli");
    fsutil::ensure_private_dir(&dir)?;
    let tmp = dir.join(format!("config-{:08x}.toml", rand::random::<u32>()));
    fsutil::atomic_write(&tmp, original.as_bytes(), 0o600)?;
    struct Remove(std::path::PathBuf);
    impl Drop for Remove {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }
    let _guard = Remove(tmp.clone());
    let editor = editor(std::env::var("VISUAL").ok(), std::env::var("EDITOR").ok());
    // No shell: the editor setting is split into a program and its arguments.
    let (program, args) = editor_command(&editor).ok_or_else(|| anyhow!("$EDITOR is empty"))?;
    let program = program.as_str();
    let resolved = resolve_program(program, std::env::var_os("PATH"), std::env::var("PATHEXT").ok());
    let mut refused = String::new();
    loop {
        let before = std::fs::read_to_string(&tmp)?;
        let started = std::time::Instant::now();
        let status = std::process::Command::new(&resolved).args(&args).arg(&tmp).status().with_context(|| format!("starting the editor `{program}`"))?;
        log::debug!("the editor {program} ended with {status}");
        if !status.success() {
            bail!("the editor exited with {status}; nothing was changed");
        }
        let mut text = std::fs::read_to_string(&tmp)?;
        // Nobody closes an editor that fast: it only opened a window.
        if cfg!(windows) && text == before && started.elapsed() < std::time::Duration::from_secs(2) {
            text = wait_for_save(&tmp, &before)?.unwrap_or(text);
        }
        if text == original {
            out.info("No changes");
            return Ok(());
        }
        match check_text(&text) {
            Ok(unknown) => {
                for w in &unknown {
                    eprintln!("captare: warning: unknown setting `{w}` is ignored");
                }
                fsutil::ensure_private_dir(&paths::config_dir())?;
                fsutil::atomic_write(&path, text.as_bytes(), 0o600)?;
                log::info!("settings edited and saved");
                tell_running(Command::ReloadConfig);
                out.info(format!("Saved {}", path.display()));
                return Ok(());
            }
            Err(e) => {
                log::info!("the edited settings are not valid");
                eprintln!("captare: the settings are not valid: {e:#}");
                if !terminal {
                    // Nobody to ask: open it again until it is valid or left as it was.
                    if text == refused {
                        return Err(anyhow!("not saved: the settings were not valid"));
                    }
                    refused = text;
                    continue;
                }
                eprint!("Edit again? [Y/n] ");
                let mut answer = String::new();
                std::io::stdin().read_line(&mut answer)?;
                if matches!(answer.trim().to_ascii_lowercase().as_str(), "n" | "no") {
                    return Err(anyhow!("not saved: the settings were not valid"));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn set_checks_values_and_keys() {
        let c = Config::default();
        let n = set_value(&c, "general.play_sounds", "false").unwrap();
        assert!(!n.general.play_sounds);
        let n = set_value(&c, "capture.backend", "kwin").unwrap();
        assert_eq!(n.capture.backend, captare_core::config::CaptureBackend::Kwin);
        let n = set_value(&c, "output.screenshots_dir", "/tmp/shots").unwrap();
        assert_eq!(n.output.screenshots_dir, std::path::PathBuf::from("/tmp/shots"));
        // A text setting keeps numbers as text.
        let n = set_value(&c, "general.language", "123").unwrap();
        assert_eq!(n.general.language, "123");
        // Numbers with a fraction: whole ones too, and ones that aren't exact in binary.
        for (typed, want) in [("2", 2.0), ("2.0", 2.0), ("0.3", 0.3)] {
            assert_eq!(set_value(&c, "task.capture_delay", typed).unwrap().task.capture_delay, want, "{typed}");
        }
        assert!(set_value(&c, "task.capture_delay", "soon").is_err());
        // Option fields that are unset (absent from the file) can be set.
        let n = set_value(&c, "capture.custom_region", "[0, 0, 100, 50]").unwrap();
        assert_eq!(n.capture.custom_region, Some([0, 0, 100, 50]));
        assert!(set_value(&c, "capture.backend", "nonsense").is_err());
        assert!(set_value(&c, "general.play_sounds", "\"loud\"").is_err());
        assert!(set_value(&c, "general.nope", "1").is_err(), "unknown key");
        assert!(set_value(&c, "nope.nope", "1").is_err());
        assert!(set_value(&c, "general..x", "1").is_err());
        assert!(set_value(&c, "ai.api_key", "sk-123").is_err(), "credentials are refused");
        // Lists can be emptied, also when they are empty already.
        let n = set_value(&c, "archive.destinations", "[\"webdav\"]").unwrap();
        assert_eq!(n.archive.destinations, ["webdav"]);
        assert!(set_value(&n, "archive.destinations", "[]").unwrap().archive.destinations.is_empty());
        assert!(set_value(&c, "archive.destinations", "[]").is_ok() && set_value(&c, "archive.nope", "[]").is_err());
        // Arrays by index.
        let n = set_value(&c, "workflows.0.enabled", "false").unwrap();
        assert!(!n.workflows[0].enabled);
    }

    #[test]
    fn set_refuses_what_cannot_work() {
        let registry = captare_upload::Registry::new(vec![]);
        let ok = |key: &str, raw: &str| check_meaning(&set_value(&Config::default(), key, raw).unwrap(), key, &registry).is_ok();
        assert!(ok("recording.fps", "60") && ok("recording.gif_fps", "10"));
        assert!(!ok("recording.fps", "0") && !ok("recording.gif_fps", "500"));
        assert!(ok("task.image_destination", "catbox") && ok("task.url_shortener", "is_gd"));
        assert!(!ok("task.image_destination", "nope") && !ok("task.image_destination", "is_gd"));
        // Turned off.
        assert!(ok("task.file_destination", ""));
        assert!(ok("general.play_sounds", "false"));
    }

    #[test]
    fn the_editor_is_the_users_or_one_that_is_there() {
        let s = |v: &str| Some(v.to_string());
        assert_eq!(editor(s("code -w"), s("nano")), "code -w");
        assert_eq!(editor(s(" "), s("nano")), "nano");
        assert_eq!(editor(None, None), if cfg!(windows) { "notepad" } else { "vi" });
    }

    #[test]
    fn editors_with_spaces_in_their_path() {
        let c = |s: &str| editor_command(s);
        let v = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(c("code -w"), Some(("code".into(), v(&["-w"]))));
        assert_eq!(c("\"/opt/my editor/ed\" --wait"), Some(("/opt/my editor/ed".into(), v(&["--wait"]))));
        assert_eq!(c("'/opt/my editor/ed'"), Some(("/opt/my editor/ed".into(), vec![])));
        assert_eq!(c("  "), None);
        assert_eq!(c("\"\""), None);
        // A whole path with spaces, unquoted, when it is a file.
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("my editor.exe");
        std::fs::write(&exe, b"x").unwrap();
        let s = exe.display().to_string();
        assert_eq!(c(&s), Some((s.clone(), vec![])));
    }

    #[cfg(windows)]
    #[test]
    fn editors_are_found_like_a_shell_finds_them() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("code.cmd"), b"@echo off").unwrap();
        let path = Some(dir.path().as_os_str().to_owned());
        assert_eq!(resolve_program("code", path.clone(), Some(".EXE;.CMD".into())), dir.path().join("code.cmd"));
        assert_eq!(resolve_program("code", path.clone(), None), dir.path().join("code.cmd"));
        assert_eq!(resolve_program("nothere", path.clone(), None), std::path::PathBuf::from("nothere"));
        assert_eq!(resolve_program("code.exe", path, None), std::path::PathBuf::from("code.exe"));
    }

    #[test]
    fn secrets_are_redacted() {
        let mut v: toml::Value = toml::from_str("[uploaders.x]\nurl = \"https://a\"\naccess_token = \"SECRET\"\n").unwrap();
        redact(&mut v);
        let s = toml::to_string(&v).unwrap();
        assert!(!s.contains("SECRET") && s.contains("https://a"), "{s}");
        assert!(secret_like("client_secret") && secret_like("API_KEY") && !secret_like("hotkeys_enabled"));
        assert!(secret_like("accessToken") && secret_like("X-Api-Key") && secret_like("refresh_token") && secret_like("Cookie"));
        assert!(!secret_like("max_tokens") && !secret_like("tokenizer") && !secret_like("secretary_mode"));
    }

    #[test]
    fn check_reports_unknown_and_invalid() {
        assert_eq!(check_text("[general]\nplay_sounds = false\nplay_sound = true\n").unwrap(), vec!["general.play_sound".to_string()]);
        assert!(check_text("[general]\nplay_sounds = 3\n").is_err());
        assert!(check_text("not toml [").is_err());
        assert!(check_text("").unwrap().is_empty());
    }

    #[test]
    fn folders_are_set_as_full_paths() {
        let home = captare_core::paths::home();
        assert_eq!(path_value("output.screenshots_dir", "~/Shots"), home.join("Shots").display().to_string());
        assert_eq!(path_value("backup.folder", "\"~/B\""), home.join("B").display().to_string());
        assert_eq!(path_value("recording.output_dir", "rec"), std::env::current_dir().unwrap().join("rec").display().to_string());
        let abs = home.join("Watched").display().to_string();
        assert_eq!(path_value("watch_folders.0.path", &abs), abs);
        // Other settings and empty values stay as typed.
        assert_eq!(path_value("general.language", "~/x"), "~/x");
        assert_eq!(path_value("archive.key_file", "\"\""), "\"\"");
    }

    #[test]
    fn values_parse_as_toml_or_text() {
        assert_eq!(parse_value("true"), toml::Value::Boolean(true));
        assert_eq!(parse_value("5"), toml::Value::Integer(5));
        assert_eq!(parse_value("hello world"), toml::Value::String("hello world".into()));
        assert_eq!(parse_value("\"x\""), toml::Value::String("x".into()));
    }
}
