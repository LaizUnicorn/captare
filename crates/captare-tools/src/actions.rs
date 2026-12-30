//! User-defined actions (ShareX "Actions"): run an external program on a file.
//!
//! The program is executed directly with an explicit argv - never through a shell - so
//! file names and URLs can never inject commands or extra arguments. Each configured
//! argument stays exactly one argv element after placeholder substitution.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{bail, Result};
use captare_core::config::CustomAction;

use crate::proc;

/// Values substituted into argument templates.
#[derive(Debug, Clone)]
pub struct Placeholders {
    pub input: String,
    pub output: String,
    pub dir: String,
    pub name: String,
    pub stem: String,
    pub ext: String,
    pub url: String,
}

impl Placeholders {
    pub fn new(input: &Path, output: Option<&Path>, url: Option<&str>) -> Placeholders {
        let s = |p: Option<&std::ffi::OsStr>| p.map(|v| v.to_string_lossy().into_owned()).unwrap_or_default();
        // `$name`/`$stem` are relative to the working directory (the file's folder); a
        // file called `-rf.png` must not become an option of the user's program.
        let rel = |v: String| if v.starts_with('-') { format!("./{v}") } else { v };
        Placeholders {
            input: input.to_string_lossy().into_owned(),
            output: output.map(|p| p.to_string_lossy().into_owned()).unwrap_or_default(),
            dir: s(input.parent().map(|p| p.as_os_str())),
            name: rel(s(input.file_name())),
            stem: rel(s(input.file_stem())),
            ext: s(input.extension()),
            url: url.unwrap_or_default().to_string(),
        }
    }

    /// Single-pass substitution: inserted values are never re-scanned.
    pub fn substitute(&self, template: &str) -> String {
        let tokens: [(&str, &str); 7] = [
            ("$output", &self.output),
            ("$input", &self.input),
            ("$stem", &self.stem),
            ("$name", &self.name),
            ("$dir", &self.dir),
            ("$ext", &self.ext),
            ("$url", &self.url),
        ];
        let mut out = String::with_capacity(template.len() + 64);
        let mut rest = template;
        'outer: while let Some(pos) = rest.find('$') {
            out.push_str(&rest[..pos]);
            rest = &rest[pos..];
            if let Some(r) = rest.strip_prefix("$$") {
                out.push('$');
                rest = r;
                continue;
            }
            for (t, v) in tokens {
                if let Some(r) = rest.strip_prefix(t) {
                    out.push_str(v);
                    rest = r;
                    continue 'outer;
                }
            }
            out.push('$');
            rest = &rest[1..];
        }
        out.push_str(rest);
        out
    }
}

/// Arguments typed as one line: parts are separated by spaces, and quotes keep spaces in a
/// part (`--name "my file.png"`). A quote after a backslash is an ordinary character.
pub fn split_args(line: &str) -> Vec<String> {
    let (mut out, mut part, mut started, mut quoted) = (Vec::new(), String::new(), false, false);
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' if chars.peek() == Some(&'"') => {
                part.extend(chars.next());
                started = true;
            }
            '"' => (quoted, started) = (!quoted, true),
            c if c.is_whitespace() && !quoted => {
                if std::mem::take(&mut started) {
                    out.push(std::mem::take(&mut part));
                }
            }
            c => {
                part.push(c);
                started = true;
            }
        }
    }
    if started {
        out.push(part);
    }
    out
}

/// The line that [`split_args`] reads as `args`.
pub fn join_args(args: &[String]) -> String {
    let quote = |a: &String| {
        let safe = a.replace('"', "\\\"");
        if a.is_empty() || a.contains(char::is_whitespace) { format!("\"{safe}\"") } else { safe }
    };
    args.iter().map(quote).collect::<Vec<_>>().join(" ")
}

/// Whether an action's program is there and can be run.
pub fn program_found(program: &str) -> bool {
    proc::find_executable(&captare_core::fsutil::expand_home(program.trim()).to_string_lossy()).is_some()
}

/// Whether `action` is for files like `input`.
pub fn applies_to(action: &CustomAction, input: &Path) -> bool {
    if action.extensions.is_empty() {
        return true;
    }
    let ext = input.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    action.extensions.iter().any(|e| e.trim().trim_start_matches("*.").trim_start_matches('.').eq_ignore_ascii_case(&ext))
}

fn output_path(input: &Path, ext: &str) -> Result<PathBuf> {
    if ext.is_empty() || ext.len() > 16 || !ext.bytes().all(|b| b.is_ascii_alphanumeric()) {
        bail!("invalid output extension {ext:?}");
    }
    let mut out = input.with_extension(ext);
    if out == input {
        let stem = input.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        out = input.with_file_name(format!("{stem}_output.{ext}"));
    }
    Ok(out)
}

/// Build the program path and argv for an action without running it.
pub fn prepare(action: &CustomAction, input: &Path, url: Option<&str>) -> Result<(PathBuf, Vec<String>, Option<PathBuf>)> {
    let program_str = captare_core::fsutil::expand_home(action.program.trim());
    let program = proc::find_executable(&program_str.to_string_lossy())
        .ok_or_else(|| anyhow::anyhow!("program {:?} not found or not executable", action.program))?;
    let output = match action.output_extension.as_deref().map(str::trim).filter(|e| !e.is_empty()) {
        Some(ext) => Some(output_path(input, ext.trim_start_matches('.'))?),
        None => None,
    };
    let ph = Placeholders::new(input, output.as_deref(), url);
    let args = action.args.iter().map(|a| ph.substitute(a)).collect();
    Ok((program, args, output))
}

/// Run `action` on `input`. Returns the produced file when the action has an output
/// extension and the file exists afterwards; `Ok(None)` when the action does not apply,
/// or its program still runs after `wait` (it may be an editor in use: it is left alone).
pub fn run(action: &CustomAction, input: &Path, url: Option<&str>, wait: Duration) -> Result<Option<PathBuf>> {
    if !applies_to(action, input) {
        log::debug!("action {:?} is not for files like {}", action.name, input.display());
        return Ok(None);
    }
    log::info!("action {:?} on {}", action.name, input.display());
    proc::require_file(input)?;
    let (program, args, output) = prepare(action, input, url)?;
    let mut cmd = proc::minimal_command(&program);
    cmd.args(&args);
    if let Some(dir) = input.parent().filter(|d| d.is_dir()) {
        cmd.current_dir(dir);
    }
    let Some(out) = proc::run_or_leave(cmd, wait)? else { return Ok(None) };
    if !out.status.success() {
        bail!("action {:?} failed ({}): {}", action.name, out.status, out.stderr_tail());
    }
    if let Some(p) = &output {
        match p.metadata() {
            Ok(m) if m.is_file() => log::debug!("action {:?} made {} ({} bytes)", action.name, p.display(), m.len()),
            _ => log::warn!("action {:?} ended well but didn't make {}; going on with the original", action.name, p.display()),
        }
    }
    Ok(output.filter(|p| p.is_file()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_arguments_round_trip() {
        let list = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(split_args("  -o \"my file.png\"  $input "), list(&["-o", "my file.png", "$input"]));
        // Half typed, empty and Windows paths.
        assert_eq!(split_args("\"a b"), list(&["a b"]));
        assert_eq!(split_args("\"\" C:\\Dir\\x.exe"), list(&["", "C:\\Dir\\x.exe"]));
        for args in [list(&["-o", "my file.png", ""]), list(&["say \"hi\" now", "a\"b", "C:\\Dir\\x"]), vec![]] {
            assert_eq!(split_args(&join_args(&args)), args);
        }
    }

    fn action(program: &str, args: &[&str]) -> CustomAction {
        CustomAction {
            name: "t".into(),
            program: program.into(),
            args: args.iter().map(|s| s.to_string()).collect(),
            output_extension: None,
            extensions: vec![],
            enabled: true,
            hidden_window: true,
        }
    }

    #[test]
    fn substitution_is_single_pass() {
        let ph = Placeholders::new(Path::new("/p/$url.png"), None, Some("$input"));
        assert_eq!(ph.substitute("$input|$url|$stem|$ext|$$x|$nope"), "/p/$url.png|$input|$url|png|$x|$nope");
        let ph = Placeholders::new(Path::new("/p/-rf.png"), None, None);
        assert_eq!(ph.substitute("$name $stem"), "./-rf.png ./-rf");
    }

    #[cfg(unix)]
    #[test]
    fn hostile_file_name_stays_one_argument() {
        let d = tempfile::tempdir().unwrap();
        // Only harmless commands in the name: code that hands it to a shell would run them.
        let name = "; true $(id) `id`.png";
        let input = d.path().join(name);
        std::fs::write(&input, b"x").unwrap();
        let marker = d.path().join("argv.txt");
        // A tiny script that records its argument count and arguments. `sh` reads it, so the
        // file just written is never executed: a child forked by another test can still hold
        // its write handle, and running it would then fail with "Text file busy".
        std::fs::write(d.path().join("rec.sh"), "printf '%s\\n' \"$#\" \"$@\" > argv.txt\n").unwrap();
        // Relative names work because `run` starts the program in the input's folder.
        let a = action("/bin/sh", &["rec.sh", "--file=$input", "$name"]);
        run(&a, &input, None, Duration::from_secs(10)).unwrap();
        let rec = std::fs::read_to_string(&marker).unwrap();
        let lines: Vec<&str> = rec.lines().collect();
        assert_eq!(lines[0], "2");
        assert_eq!(lines[1], format!("--file={}", input.display()));
        assert_eq!(lines[2], name);
    }

    #[cfg(unix)]
    #[test]
    fn output_and_filters() {
        let d = tempfile::tempdir().unwrap();
        let input = d.path().join("a.png");
        std::fs::write(&input, b"x").unwrap();
        let mut a = action("cp", &["$input", "$output"]);
        a.output_extension = Some("jpg".into());
        a.extensions = vec!["png".into()];
        let out = run(&a, &input, None, Duration::from_secs(10)).unwrap().unwrap();
        assert_eq!(out, d.path().join("a.jpg"));
        a.extensions = vec!["*.gif".into()];
        assert_eq!(run(&a, &input, None, Duration::from_secs(10)).unwrap(), None);
        a.extensions.clear();
        a.output_extension = Some("../x".into());
        assert!(run(&a, &input, None, Duration::from_secs(10)).is_err());
        assert!(run(&action("definitely-not-a-program-xyz", &[]), &input, None, Duration::from_secs(1)).is_err());
    }

    #[test]
    fn a_program_still_running_is_left_alone() {
        let d = tempfile::tempdir().unwrap();
        let input = d.path().join("a.png");
        std::fs::write(&input, b"x").unwrap();
        // Waits about 2 s, then writes a file beside the input.
        #[cfg(windows)]
        let a = action("cmd", &["/c", "ping", "-n", "3", "127.0.0.1", ">nul", "&", "echo", "x>done.txt"]);
        #[cfg(not(windows))]
        let a = action("sh", &["-c", "sleep 2; echo x > done.txt"]);
        let t = std::time::Instant::now();
        assert_eq!(run(&a, &input, None, Duration::from_millis(200)).unwrap(), None);
        assert!(t.elapsed() < Duration::from_millis(1500));
        let done = d.path().join("done.txt");
        assert!(!done.exists());
        while !done.exists() {
            assert!(t.elapsed() < Duration::from_secs(20), "the program was stopped");
            std::thread::sleep(Duration::from_millis(50));
        }
        // Let it exit before its folder goes.
        std::thread::sleep(Duration::from_millis(300));
    }

    #[cfg(unix)]
    #[test]
    fn env_is_minimal() {
        let d = tempfile::tempdir().unwrap();
        let input = d.path().join("a.txt");
        std::fs::write(&input, b"x").unwrap();
        let mut a = action("sh", &["-c", "env > \"$0\"", "$output"]);
        a.output_extension = Some("env".into());
        // SAFETY: test-only, single-threaded access to this variable.
        unsafe { std::env::set_var("CAPTARE_SECRET_TEST", "leak") };
        let out = run(&a, &input, None, Duration::from_secs(10)).unwrap().unwrap();
        let env = std::fs::read_to_string(out).unwrap();
        assert!(!env.contains("CAPTARE_SECRET_TEST"));
        assert!(env.contains("PATH="));
    }
}
