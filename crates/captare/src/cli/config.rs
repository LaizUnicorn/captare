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
    let k = key.to_ascii_lowercase();
    ["token", "password", "passwd", "secret", "api_key", "apikey", "passphrase", "private_key", "credential", "authorization", "cookie"].iter().any(|s| k.contains(s))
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
    if lookup(&back, &path) != Some(&value) {
        if existing.is_none() && lookup(&back, &path).is_none() {
            bail!("unknown setting `{key}` (see `captare config show`)");
        }
        bail!("invalid value for `{key}`: {raw}");
    }
    Ok(new)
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
                out.json(&serde_json::json!({ "config": paths::config_file(), "exists": paths::config_file().exists() }));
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
            let new = set_value(&config, key, value)?;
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
                out.json(&serde_json::json!({ "file": path, "valid": true, "unknown": warnings }));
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

fn edit(out: Out) -> anyhow::Result<()> {
    if !std::io::stdin().is_terminal() {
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
    let editor =
        std::env::var("VISUAL").ok().filter(|s| !s.trim().is_empty()).or_else(|| std::env::var("EDITOR").ok().filter(|s| !s.trim().is_empty())).unwrap_or_else(|| "vi".into());
    // No shell: the editor setting is split into a program and its arguments.
    let mut words = editor.split_whitespace();
    let program = words.next().ok_or_else(|| anyhow!("$EDITOR is empty"))?;
    let args: Vec<&str> = words.collect();
    loop {
        let status = std::process::Command::new(program).args(&args).arg(&tmp).status().with_context(|| format!("starting the editor `{program}`"))?;
        log::debug!("the editor {program} ended with {status}");
        if !status.success() {
            bail!("the editor exited with {status}; nothing was changed");
        }
        let text = std::fs::read_to_string(&tmp)?;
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
        // Option fields that are unset (absent from the file) can be set.
        let n = set_value(&c, "capture.custom_region", "[0, 0, 100, 50]").unwrap();
        assert_eq!(n.capture.custom_region, Some([0, 0, 100, 50]));
        assert!(set_value(&c, "capture.backend", "nonsense").is_err());
        assert!(set_value(&c, "general.play_sounds", "\"loud\"").is_err());
        assert!(set_value(&c, "general.nope", "1").is_err(), "unknown key");
        assert!(set_value(&c, "nope.nope", "1").is_err());
        assert!(set_value(&c, "general..x", "1").is_err());
        assert!(set_value(&c, "ai.api_key", "sk-123").is_err(), "credentials are refused");
        // Arrays by index.
        let n = set_value(&c, "workflows.0.enabled", "false").unwrap();
        assert!(!n.workflows[0].enabled);
    }

    #[test]
    fn secrets_are_redacted() {
        let mut v: toml::Value = toml::from_str("[uploaders.x]\nurl = \"https://a\"\naccess_token = \"SECRET\"\n").unwrap();
        redact(&mut v);
        let s = toml::to_string(&v).unwrap();
        assert!(!s.contains("SECRET") && s.contains("https://a"), "{s}");
        assert!(secret_like("client_secret") && secret_like("API_KEY") && !secret_like("hotkeys_enabled"));
    }

    #[test]
    fn check_reports_unknown_and_invalid() {
        assert_eq!(check_text("[general]\nplay_sounds = false\nplay_sound = true\n").unwrap(), vec!["general.play_sound".to_string()]);
        assert!(check_text("[general]\nplay_sounds = 3\n").is_err());
        assert!(check_text("not toml [").is_err());
        assert!(check_text("").unwrap().is_empty());
    }

    #[test]
    fn values_parse_as_toml_or_text() {
        assert_eq!(parse_value("true"), toml::Value::Boolean(true));
        assert_eq!(parse_value("5"), toml::Value::Integer(5));
        assert_eq!(parse_value("hello world"), toml::Value::String("hello world".into()));
        assert_eq!(parse_value("\"x\""), toml::Value::String("x".into()));
    }
}
