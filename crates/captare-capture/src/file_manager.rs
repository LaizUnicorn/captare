//! Which file manager opens folders: the desktop's default for `inode/directory`
//! (from the `mimeapps.list` files, as the XDG MIME applications spec describes), or one
//! the user picked in the settings from the installed file managers.
//!
//! Opening prefers a file manager that is already running and implements
//! `org.freedesktop.FileManager1` (instant, and it can select a file), but only when it
//! is the right one: with several file managers installed, D-Bus may hand the request
//! to any of them.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::{Result, bail};

/// An installed application that opens folders.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileManager {
    /// Desktop file id, e.g. `org.kde.dolphin.desktop`.
    pub id: String,
    pub name: String,
    exec: Vec<String>,
    /// File manager category (as opposed to editors that also accept folders).
    is_file_manager: bool,
}

impl FileManager {
    /// The program the entry runs (`dolphin`, `nautilus`…), for matching a running process.
    fn program(&self) -> Option<String> {
        program_of(&self.exec)
    }

    /// The name to show: with the program when the name alone is generic ("Files
    /// (nautilus)").
    pub fn label(&self) -> String {
        match self.program() {
            Some(p) if !self.name.to_lowercase().replace(' ', "").contains(&p.to_lowercase()) => format!("{} ({p})", self.name),
            _ => self.name.clone(),
        }
    }
}

/// The desktop file id the user picked (`None`: the system default). Set by the app from
/// its settings.
static PREFERRED: Mutex<Option<String>> = Mutex::new(None);

pub fn set_preferred(id: Option<String>) {
    if let Ok(mut p) = PREFERRED.lock() {
        *p = id.filter(|s| !s.is_empty());
    }
}

fn preferred() -> Option<String> {
    PREFERRED.lock().ok().and_then(|p| p.clone())
}

/// Installed file managers, by name (entries that are hidden or whose program is missing
/// are left out).
pub fn installed() -> Vec<FileManager> {
    let mut list: Vec<FileManager> = all_entries().into_iter().filter(|e| e.is_file_manager).collect();
    list.sort_by_key(|e| e.name.to_lowercase());
    list
}

/// The desktop's default folder handler, if one is set and installed.
pub fn system_default() -> Option<FileManager> {
    let entries = all_entries_with_hidden();
    let find = |id: &str| entries.iter().find(|e| e.id == id).cloned();
    for file in mimeapps_files() {
        let Ok(text) = std::fs::read_to_string(&file) else { continue };
        for id in default_ids(&text, "inode/directory") {
            if let Some(e) = find(&id) {
                return Some(e);
            }
        }
    }
    None
}

/// The file manager folders open in: the picked one when it is still installed, else
/// the system default.
pub fn current() -> Option<FileManager> {
    if let Some(id) = preferred() {
        if let Some(e) = all_entries_with_hidden().into_iter().find(|e| e.id == id) {
            return Some(e);
        }
        log::warn!("file manager {id} is not installed; using the system default");
    }
    system_default()
}

/// Open `dir` in the file manager, or show `select` in its folder when given. Returns
/// `Ok(false)` when the caller should use its generic route (the portal) instead: the
/// system default is wanted and it isn't running.
pub fn open(dir: &Path, select: Option<&Path>) -> Result<bool> {
    let picked = preferred().is_some();
    let Some(fm) = current() else {
        log::debug!("no default file manager is known: using the portal");
        return Ok(false);
    };
    // Fast route: the right file manager is running (or the only one D-Bus could start).
    if let Some(program) = fm.program()
        && file_manager1_is(&program)
    {
        let r = match select {
            Some(f) => file_manager1("ShowItems", &crate::util::file_uri(f)),
            None => file_manager1("ShowFolders", &crate::util::file_uri(dir)),
        };
        match r {
            Ok(()) => {
                log::debug!("{} shown in {} through FileManager1", select.unwrap_or(dir).display(), fm.id);
                return Ok(true);
            }
            Err(e) => log::debug!("FileManager1 call failed ({e:#}); launching {}", fm.name),
        }
    }
    if !picked {
        log::debug!("{} (the default file manager) can't be asked directly: using the portal", fm.id);
        return Ok(false);
    }
    log::debug!("starting {} on {}", fm.id, dir.display());
    // A picked file manager that isn't running: start it on the folder.
    launch(&fm, dir)?;
    Ok(true)
}

/// Whether `org.freedesktop.FileManager1` is served by `program`: the running owner, or,
/// when none runs, every D-Bus service file that could start one.
fn file_manager1_is(program: &str) -> bool {
    const NAME: &str = "org.freedesktop.FileManager1";
    if crate::services::name_has_owner(NAME) == Some(true) {
        return owner_program(NAME).is_some_and(|p| p == program);
    }
    let providers = dbus_service_programs(NAME);
    !providers.is_empty() && providers.iter().all(|p| p == program)
}

fn file_manager1(method: &str, uri: &str) -> Result<()> {
    // Starting the file manager through D-Bus activation can take a few seconds.
    let bus = zbus::blocking::connection::Builder::session()?.method_timeout(std::time::Duration::from_secs(15)).build()?;
    bus.call_method(Some("org.freedesktop.FileManager1"), "/org/freedesktop/FileManager1", Some("org.freedesktop.FileManager1"), method, &(vec![uri], ""))?;
    Ok(())
}

/// The executable name of the process that owns a bus name.
fn owner_program(name: &str) -> Option<String> {
    let bus = crate::services::session_bus()?;
    let reply = bus.call_method(Some("org.freedesktop.DBus"), "/org/freedesktop/DBus", Some("org.freedesktop.DBus"), "GetConnectionUnixProcessID", &(name,)).ok()?;
    let pid: u32 = reply.body().deserialize().ok()?;
    let exe = std::fs::read_link(format!("/proc/{pid}/exe")).ok()?;
    Some(exe.file_name()?.to_string_lossy().trim_end_matches(" (deleted)").to_string())
}

/// Programs of the D-Bus service files that can start `name`.
fn dbus_service_programs(name: &str) -> Vec<String> {
    let mut out = Vec::new();
    for dir in data_dirs() {
        let Ok(rd) = std::fs::read_dir(dir.join("dbus-1/services")) else { continue };
        for f in rd.flatten() {
            let Ok(text) = std::fs::read_to_string(f.path()) else { continue };
            let kv = |k: &str| text.lines().find_map(|l| l.trim().strip_prefix(k).and_then(|r| r.trim_start().strip_prefix('=')).map(|v| v.trim().to_string()));
            if kv("Name").as_deref() == Some(name)
                && let Some(p) = kv("Exec").and_then(|e| program_of(&split_exec(&e)))
            {
                out.push(p);
            }
        }
    }
    out
}

/// Start a file manager's desktop entry on `dir`, without a shell.
fn launch(fm: &FileManager, dir: &Path) -> Result<()> {
    let argv = expand_exec(&fm.exec, dir);
    let Some((program, args)) = argv.split_first() else { bail!("{} has no command", fm.id) };
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    crate::portal::spawn_detached(program, &args)
}

/// Desktop entry `Exec` arguments with the field codes filled in for one folder: `%u`
/// / `%U` get its URI, `%f` / `%F` its path; the rest are dropped. Without any, the
/// path is added at the end.
fn expand_exec(exec: &[String], dir: &Path) -> Vec<String> {
    let path = dir.to_string_lossy().to_string();
    let uri = crate::util::file_uri(dir);
    let mut used = false;
    let mut out = Vec::new();
    for arg in exec {
        match arg.as_str() {
            "%u" | "%U" => {
                out.push(uri.clone());
                used = true;
            }
            "%f" | "%F" => {
                out.push(path.clone());
                used = true;
            }
            "%i" | "%c" | "%k" | "%d" | "%D" | "%n" | "%N" | "%v" | "%m" => {}
            a => out.push(a.replace("%%", "%")),
        }
    }
    if !used {
        out.push(path);
    }
    out
}

/// The program an `Exec` line runs: the first word, skipping `env VAR=…`; for Flatpak
/// apps, their `--command=` (or the app id's last part).
fn program_of(exec: &[String]) -> Option<String> {
    let mut it = exec.iter().map(String::as_str).peekable();
    if it.peek().is_some_and(|w| base(w) == "env") {
        it.next();
        while it.peek().is_some_and(|w| w.contains('=') && !w.starts_with('-')) {
            it.next();
        }
    }
    let first = it.next()?;
    if base(first) == "flatpak" {
        let rest: Vec<&str> = it.collect();
        if let Some(c) = rest.iter().find_map(|a| a.strip_prefix("--command=")) {
            return Some(base(c).to_string());
        }
        let app = rest.iter().rev().find(|a| !a.starts_with('-') && !a.starts_with('%') && a.contains('.'))?;
        return app.rsplit('.').next().map(str::to_lowercase);
    }
    Some(base(first).to_string())
}

fn base(p: &str) -> &str {
    p.rsplit('/').next().unwrap_or(p)
}

/// Split an `Exec` value into arguments: spaces separate them, double quotes group,
/// and `\"`, `` \` ``, `\$`, `\\` escape inside quotes.
fn split_exec(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    let mut have = false;
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                quoted = !quoted;
                have = true;
            }
            '\\' if quoted => {
                if let Some(n) = chars.next() {
                    cur.push(n);
                }
            }
            ' ' | '\t' if !quoted => {
                if have || !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                    have = false;
                }
            }
            c => cur.push(c),
        }
    }
    if have || !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// The ids listed for `mime` under `[Default Applications]` in one mimeapps.list.
fn default_ids(text: &str, mime: &str) -> Vec<String> {
    let mut in_defaults = false;
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') {
            in_defaults = line == "[Default Applications]";
            continue;
        }
        if in_defaults
            && let Some((k, v)) = line.split_once('=')
            && k.trim() == mime
        {
            return v.split(';').map(str::trim).filter(|s| !s.is_empty()).map(String::from).collect();
        }
    }
    Vec::new()
}

/// mimeapps.list files, most important first (XDG MIME applications spec): the
/// desktop-specific one before the generic one in each config and data folder.
fn mimeapps_files() -> Vec<PathBuf> {
    let desktops: Vec<String> = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default().split(':').filter(|s| !s.is_empty()).map(str::to_lowercase).collect();
    let mut dirs = vec![crate_config_home()];
    dirs.extend(env_dirs("XDG_CONFIG_DIRS", "/etc/xdg"));
    dirs.extend(data_dirs().into_iter().map(|d| d.join("applications")));
    let mut out = Vec::new();
    for d in dirs {
        for de in &desktops {
            out.push(d.join(format!("{de}-mimeapps.list")));
        }
        out.push(d.join("mimeapps.list"));
    }
    out
}

fn crate_config_home() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).filter(|p| p.is_absolute()).unwrap_or_else(|| home().join(".config"))
}

fn home() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default()
}

fn env_dirs(var: &str, default: &str) -> Vec<PathBuf> {
    let v = std::env::var(var).ok().filter(|s| !s.is_empty()).unwrap_or_else(|| default.to_string());
    v.split(':').filter(|s| !s.is_empty()).map(PathBuf::from).filter(|p| p.is_absolute()).collect()
}

/// `$XDG_DATA_HOME` then `$XDG_DATA_DIRS`.
fn data_dirs() -> Vec<PathBuf> {
    let home = std::env::var_os("XDG_DATA_HOME").map(PathBuf::from).filter(|p| p.is_absolute()).unwrap_or_else(|| home().join(".local/share"));
    let mut v = vec![home];
    v.extend(env_dirs("XDG_DATA_DIRS", "/usr/local/share:/usr/share"));
    v
}

/// Every installed entry that opens folders, including hidden ones (a desktop's
/// default can be a hidden helper entry, like MATE's `caja-folder-handler`).
fn all_entries_with_hidden() -> Vec<FileManager> {
    scan(true)
}

fn all_entries() -> Vec<FileManager> {
    scan(false)
}

fn scan(with_hidden: bool) -> Vec<FileManager> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for d in data_dirs() {
        let root = d.join("applications");
        let mut stack = vec![root.clone()];
        while let Some(dir) = stack.pop() {
            let Ok(rd) = std::fs::read_dir(&dir) else { continue };
            for f in rd.flatten() {
                let p = f.path();
                if p.is_dir() {
                    stack.push(p);
                    continue;
                }
                if p.extension().and_then(|e| e.to_str()) != Some("desktop") {
                    continue;
                }
                // Ids of files in subfolders join the path parts with '-'.
                let id = p.strip_prefix(&root).map(|r| r.to_string_lossy().replace('/', "-")).unwrap_or_default();
                // The first folder (highest priority) that has an id wins, even when its
                // entry is hidden or not a folder handler.
                if !seen.insert(id.clone()) {
                    continue;
                }
                if let Ok(text) = std::fs::read_to_string(&p)
                    && let Some(e) = parse_entry(&id, &text, with_hidden)
                {
                    out.push(e);
                }
            }
        }
    }
    out
}

/// A desktop entry that opens folders (`MimeType` has `inode/directory`).
fn parse_entry(id: &str, text: &str, with_hidden: bool) -> Option<FileManager> {
    let mut in_main = false;
    let (mut name, mut exec, mut mime, mut cats, mut try_exec) = (None, None, String::new(), String::new(), None);
    let (mut hidden, mut no_display, mut is_app, mut terminal) = (false, false, false, false);
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') {
            in_main = line == "[Desktop Entry]";
            continue;
        }
        if !in_main {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else { continue };
        let v = v.trim();
        match k.trim() {
            "Name" => name = Some(v.to_string()),
            "Exec" => exec = Some(v.to_string()),
            "MimeType" => mime = v.to_string(),
            "Categories" => cats = v.to_string(),
            "TryExec" => try_exec = Some(v.to_string()),
            "Hidden" => hidden = v == "true",
            "NoDisplay" => no_display = v == "true",
            "Type" => is_app = v == "Application",
            "Terminal" => terminal = v == "true",
            _ => {}
        }
    }
    // Terminal file managers (yazi, ranger…) need a terminal to run in; they are left
    // to the portal, which knows how to start them.
    if !is_app || hidden || terminal || (no_display && !with_hidden) || !mime.split(';').any(|m| m.trim() == "inode/directory") {
        return None;
    }
    if let Some(t) = try_exec
        && !program_exists(&t)
    {
        return None;
    }
    let exec = split_exec(&exec?);
    if !program_exists(exec.first()?) {
        return None;
    }
    Some(FileManager { id: id.to_string(), name: name.unwrap_or_else(|| id.trim_end_matches(".desktop").to_string()), exec, is_file_manager: cats.split(';').any(|c| c.trim() == "FileManager") })
}

fn program_exists(p: &str) -> bool {
    if p.contains('/') { Path::new(p).is_file() } else { crate::services::which(p).is_some() }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn exec_lines_split_and_expand() {
        assert_eq!(split_exec(r#"dolphin %u"#), s(&["dolphin", "%u"]));
        assert_eq!(split_exec(r#""/opt/My FM/fm" --new-window %U"#), s(&["/opt/My FM/fm", "--new-window", "%U"]));
        assert_eq!(split_exec(r#"sh -c "echo \"hi\"""#), s(&["sh", "-c", "echo \"hi\""]));
        let dir = Path::new("/home/u/Pictures/Captare");
        assert_eq!(expand_exec(&s(&["dolphin", "%u"]), dir), s(&["dolphin", "file:///home/u/Pictures/Captare"]));
        assert_eq!(expand_exec(&s(&["thunar", "%F"]), dir), s(&["thunar", "/home/u/Pictures/Captare"]));
        assert_eq!(expand_exec(&s(&["pcmanfm-qt", "--icon", "%i"]), dir), s(&["pcmanfm-qt", "--icon", "/home/u/Pictures/Captare"]));
    }

    #[test]
    fn programs_of_exec_lines() {
        assert_eq!(program_of(&s(&["/usr/bin/dolphin", "%u"])).as_deref(), Some("dolphin"));
        assert_eq!(program_of(&s(&["env", "QT_QPA_PLATFORM=xcb", "nemo", "%U"])).as_deref(), Some("nemo"));
        assert_eq!(program_of(&s(&["/usr/bin/flatpak", "run", "--branch=stable", "--command=nautilus", "org.gnome.Nautilus", "%U"])).as_deref(), Some("nautilus"));
        assert_eq!(program_of(&s(&["flatpak", "run", "org.kde.dolphin", "%u"])).as_deref(), Some("dolphin"));
    }

    #[test]
    fn mimeapps_defaults() {
        let text = "[Added Associations]\ninode/directory=code.desktop;\n\n[Default Applications]\ntext/plain=kate.desktop\ninode/directory=org.kde.dolphin.desktop;org.gnome.Nautilus.desktop;\n";
        assert_eq!(default_ids(text, "inode/directory"), s(&["org.kde.dolphin.desktop", "org.gnome.Nautilus.desktop"]));
        assert!(default_ids("[Default Applications]\ntext/plain=kate.desktop\n", "inode/directory").is_empty());
    }

    #[test]
    fn desktop_entries() {
        let fm = "[Desktop Entry]\nType=Application\nName=Dolphin\nExec=sh %u\nMimeType=inode/directory;\nCategories=Qt;KDE;System;FileManager;\n\n[Desktop Action new]\nName=New Window\n";
        let e = parse_entry("org.kde.dolphin.desktop", fm, false).unwrap();
        assert_eq!((e.name.as_str(), e.is_file_manager), ("Dolphin", true));
        // Editors that accept folders are not file managers; entries without folders or
        // with a missing program are skipped; hidden helpers only count for defaults.
        let editor = fm.replace("Categories=Qt;KDE;System;FileManager;", "Categories=Development;");
        assert!(!parse_entry("code.desktop", &editor, false).unwrap().is_file_manager);
        assert!(parse_entry("x.desktop", &fm.replace("inode/directory;", "text/plain;"), false).is_none());
        assert!(parse_entry("x.desktop", &fm.replace("Exec=sh", "Exec=no-such-program-xyz"), false).is_none());
        let helper = fm.replace("Type=Application", "Type=Application\nNoDisplay=true");
        assert!(parse_entry("caja-folder-handler.desktop", &helper, false).is_none());
        assert!(parse_entry("caja-folder-handler.desktop", &helper, true).is_some());
        assert!(parse_entry("yazi.desktop", &fm.replace("Type=Application", "Type=Application\nTerminal=true"), true).is_none());
        let files = parse_entry("org.gnome.Nautilus.desktop", &fm.replace("Name=Dolphin", "Name=Files"), false).unwrap();
        assert_eq!(files.label(), "Files (sh)");
        assert_eq!(e.label(), "Dolphin (sh)");
        let named = FileManager { id: "x".into(), name: "PCManFM-Qt File Manager".into(), exec: vec!["pcmanfm-qt".into()], is_file_manager: true };
        assert_eq!(named.label(), "PCManFM-Qt File Manager");
    }
}

