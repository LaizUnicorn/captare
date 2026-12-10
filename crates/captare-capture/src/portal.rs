//! Desktop services: color picking, opening URIs, revealing files and file dialogs.
//!
//! Linux uses xdg-desktop-portal (works in and out of sandboxes, native dialogs on KDE
//! and GNOME). Where a portal interface has no backend (common on bare window
//! managers), file dialogs fall back to zenity or kdialog and opening falls back to
//! `xdg-open` / `gio open`; every portal probe has a timeout. Windows and macOS use
//! native APIs.

use std::path::{Path, PathBuf};

use anyhow::{bail, Result};

/// Reject URIs that should never be handed to the desktop from untrusted data
/// (uploader responses, history, clipboard, QR codes, IPC): only web and mail URIs
/// are allowed. Local files go through [`open_path`] instead, so a server can never
/// make us launch a local (or, on Windows, UNC) file or program.
pub fn is_safe_uri(uri: &str) -> bool {
    let lower = uri.trim().to_ascii_lowercase();
    (lower.starts_with("https://") || lower.starts_with("http://") || lower.starts_with("mailto:"))
        && !uri.chars().any(|c| c.is_control())
}

/// What a link is, for log messages: its scheme and host, never the rest.
fn uri_text(uri: &str) -> String {
    match uri.trim().split_once("://") {
        Some((scheme, rest)) => {
            let host = rest.split(['/', '?', '#', '\\']).next().unwrap_or_default();
            format!("{scheme} link to {}", host.rsplit('@').next().unwrap_or_default())
        }
        None => "mail link".into(),
    }
}

/// Log what a file dialog gave.
fn note_dialog(what: &str, picked: &[PathBuf]) {
    match picked {
        [] => log::debug!("{what} dialog: cancelled"),
        [one] => log::debug!("{what} dialog: {}", one.display()),
        many => log::debug!("{what} dialog: {} items, the first is {}", many.len(), many[0].display()),
    }
}

/// Whether Captare runs in a Flatpak sandbox (no host files, programs or session
/// services beyond what the manifest grants; portals instead).
pub fn sandboxed() -> bool {
    cfg!(target_os = "linux") && Path::new("/.flatpak-info").exists()
}

/// Start (or stop starting) with the desktop session through the Background portal,
/// the only way a sandboxed app can. Returns whether autostart is now on (the desktop
/// may ask the user, who can refuse).
#[cfg(target_os = "linux")]
pub fn request_autostart(on: bool) -> Result<bool> {
    use ashpd::desktop::background::Background;
    let r = with_timeout(std::time::Duration::from_secs(120), async {
        Background::request().reason("Start Captare when you log in").auto_start(on).command(["captare", "--background"]).dbus_activatable(false).send().await?.response()
    })
    .map_err(|e| anyhow::anyhow!("background portal: {e}"))?;
    log::debug!("background portal: autostart asked {on}, answered {}", r.auto_start());
    Ok(r.auto_start())
}

/// Pick a color from the screen with the desktop's picker. Returns sRGB bytes.
/// Not available on Windows/macOS (callers fall back to their own overlay picker).
pub fn pick_color() -> Result<[u8; 3]> {
    #[cfg(target_os = "linux")]
    {
        use ashpd::desktop::Color;
        let c = smol::block_on(async { Color::pick().send().await?.response() }).map_err(|e| anyhow::anyhow!("color picker portal: {e}"))?;
        let to8 = |v: f64| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
        Ok([to8(c.red()), to8(c.green()), to8(c.blue())])
    }
    #[cfg(not(target_os = "linux"))]
    {
        bail!("no system color picker on this platform")
    }
}

/// Open a web/mail URI in the default handler (browser for http/https).
/// `file:` and every other scheme are refused; use [`open_path`] for local files.
pub fn open_uri(uri: &str) -> Result<()> {
    if !is_safe_uri(uri) {
        bail!("refusing to open URI with unsupported scheme");
    }
    log::debug!("opening a {}", uri_text(uri));
    #[cfg(target_os = "linux")]
    {
        let parsed = ashpd::Uri::parse(uri).map_err(|e| anyhow::anyhow!("invalid URI: {e}"))?;
        let r = if crate::services::portal_version("org.freedesktop.portal.OpenURI").is_some() {
            with_timeout(CALL_TIMEOUT, async { ashpd::desktop::open_uri::OpenFileRequest::default().ask(false).send_uri(&parsed).await.map(|_| ()) })
        } else {
            Err("no OpenURI portal".into())
        };
        match r {
            Ok(()) => Ok(()),
            Err(e) => {
                log::debug!("OpenURI portal failed ({e}); trying xdg-open");
                open_with_helpers(uri)
            }
        }
    }
    #[cfg(windows)]
    {
        crate::win::shell_open(uri)
    }
    #[cfg(target_os = "macos")]
    {
        spawn_detached("/usr/bin/open", &[uri])
    }
}

/// Open a local file or directory the app itself chose (a saved capture, the output
/// folder) with its default handler. Never call this with paths from remote data.
pub fn open_path(path: &Path) -> Result<()> {
    let path = std::path::absolute(path)?;
    log::debug!("opening {}", path.display());
    #[cfg(target_os = "linux")]
    {
        open_file_linux(&path)
    }
    #[cfg(windows)]
    {
        crate::win::open_path(&path)
    }
    #[cfg(target_os = "macos")]
    {
        spawn_detached("/usr/bin/open", &[&path.to_string_lossy()])
    }
}

/// Show a file in the file manager, selected when supported.
pub fn open_directory(path: &Path) -> Result<()> {
    log::debug!("showing {} in the file manager", path.display());
    #[cfg(target_os = "linux")]
    {
        // The picked file manager, or the default one when it runs (or is the only one
        // D-Bus can start), shows the item selected via org.freedesktop.FileManager1.
        let dir = if path.is_dir() { path } else { path.parent().unwrap_or(path) };
        match crate::file_manager::open(dir, Some(path)) {
            Ok(true) => return Ok(()),
            Ok(false) => {}
            Err(e) => log::debug!("file manager: {e:#}; trying the portal"),
        }
        if crate::services::portal_version("org.freedesktop.portal.OpenURI").is_some_and(|v| v >= 3) {
            // A file that is gone (moved, deleted) still has its folder to show.
            match std::fs::File::open(path) {
                Ok(file) => match with_timeout(CALL_TIMEOUT, async { ashpd::desktop::open_uri::OpenDirectoryRequest::default().send(&file).await.map(|_| ()) }) {
                    Ok(()) => return Ok(()),
                    Err(e) => log::debug!("OpenDirectory portal failed ({e}); trying xdg-open"),
                },
                Err(e) => log::debug!("{} can't be handed to the portal ({e}); opening its folder", path.display()),
            }
        }
        open_with_helpers(&dir.to_string_lossy())
    }
    #[cfg(windows)]
    {
        crate::win::reveal(path)
    }
    #[cfg(target_os = "macos")]
    {
        spawn_detached("/usr/bin/open", &["-R", &path.to_string_lossy()])
    }
}

/// Glob patterns for the file chooser portal from filter entries, which may be bare
/// extensions (`"png"`) or globs (`"*.png"`). Bare extensions become `*.png` and `*.PNG`
/// (portal globs are case-sensitive).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn portal_globs(entries: &[&str]) -> Vec<String> {
    let mut out = Vec::new();
    for e in entries {
        if e.contains('*') || e.contains('?') {
            out.push(e.to_string());
        } else {
            let ext = e.trim_start_matches('.');
            out.push(format!("*.{}", ext.to_lowercase()));
            out.push(format!("*.{}", ext.to_uppercase()));
        }
    }
    out.dedup();
    out
}

/// Save dialog. `filters` are `(label, &["png", …])` (bare extensions or globs).
pub fn save_file_dialog(title: &str, suggested_name: &str, filters: &[(&str, &[&str])]) -> Result<Option<PathBuf>> {
    #[cfg(target_os = "linux")]
    {
        use ashpd::desktop::file_chooser::{FileFilter, SelectedFiles};
        if !file_chooser_portal() {
            return helper_dialog(&DialogSpec { title, save: true, suggested_name, multiple: false, directory: false, filters }).map(|v| {
                note_dialog("save", &v);
                v.into_iter().next()
            });
        }
        let ff: Vec<FileFilter> = filters.iter().map(|(l, globs)| portal_globs(globs).iter().fold(FileFilter::new(l), |f, g| f.glob(g))).collect();
        let r = smol::block_on(async {
            SelectedFiles::save_file().title(title).modal(true).current_name(suggested_name).filters(ff).send().await?.response()
        });
        match r {
            Ok(sel) => {
                let picked = sel.uris().first().and_then(|u| crate::util::path_from_file_uri(u.as_str()));
                if picked.is_none() {
                    log::warn!("the save dialog's answer has no local file ({} given)", sel.uris().len());
                } else {
                    note_dialog("save", picked.as_slice());
                }
                Ok(picked)
            }
            // xdg-desktop-portal-gtk answers "other" (2) when the dialog is closed with
            // Escape or the window's close button: that is a cancel too.
            Err(e @ ashpd::Error::Response(ashpd::desktop::ResponseError::Cancelled | ashpd::desktop::ResponseError::Other)) => {
                log::debug!("save dialog: cancelled ({e})");
                Ok(None)
            }
            Err(e) => Err(anyhow::anyhow!("file chooser portal: {e}")),
        }
    }
    #[cfg(any(windows, target_os = "macos"))]
    {
        let mut d = rfd::FileDialog::new().set_title(title).set_file_name(suggested_name);
        for (l, globs) in filters {
            let exts: Vec<&str> = globs.iter().map(|g| g.trim_start_matches("*.").trim_start_matches('.')).collect();
            d = d.add_filter(*l, &exts);
        }
        let picked = d.save_file();
        note_dialog("save", picked.as_slice());
        Ok(picked)
    }
}

/// Open dialog for files (or a directory when `directory`).
pub fn open_file_dialog(title: &str, multiple: bool, directory: bool, filters: &[(&str, &[&str])]) -> Result<Vec<PathBuf>> {
    #[cfg(target_os = "linux")]
    {
        use ashpd::desktop::file_chooser::{FileFilter, SelectedFiles};
        if !file_chooser_portal() {
            return helper_dialog(&DialogSpec { title, save: false, suggested_name: "", multiple, directory, filters }).inspect(|v| note_dialog("open", v));
        }
        let ff: Vec<FileFilter> = filters.iter().map(|(l, globs)| portal_globs(globs).iter().fold(FileFilter::new(l), |f, g| f.glob(g))).collect();
        let r = smol::block_on(async {
            SelectedFiles::open_file()
                .title(title)
                .modal(true)
                .multiple(multiple)
                .directory(directory)
                .filters(ff)
                .send()
                .await?
                .response()
        });
        match r {
            Ok(sel) => {
                let picked: Vec<PathBuf> = sel.uris().iter().filter_map(|u| crate::util::path_from_file_uri(u.as_str())).collect();
                if picked.len() < sel.uris().len() {
                    log::warn!("{} of the {} picked items are not local files: left out", sel.uris().len() - picked.len(), sel.uris().len());
                }
                note_dialog("open", &picked);
                Ok(picked)
            }
            // Closed with Escape / the close button (portal-gtk: response "other"): cancelled.
            Err(e @ ashpd::Error::Response(ashpd::desktop::ResponseError::Cancelled | ashpd::desktop::ResponseError::Other)) => {
                log::debug!("open dialog: cancelled ({e})");
                Ok(Vec::new())
            }
            Err(e) => Err(anyhow::anyhow!("file chooser portal: {e}")),
        }
    }
    #[cfg(any(windows, target_os = "macos"))]
    {
        let mut d = rfd::FileDialog::new().set_title(title);
        for (l, globs) in filters {
            let exts: Vec<&str> = globs.iter().map(|g| g.trim_start_matches("*.").trim_start_matches('.')).collect();
            d = d.add_filter(*l, &exts);
        }
        let picked: Vec<PathBuf> = match (directory, multiple) {
            (true, true) => d.pick_folders().unwrap_or_default(),
            (true, false) => d.pick_folder().into_iter().collect(),
            (false, true) => d.pick_files().unwrap_or_default(),
            (false, false) => d.pick_file().into_iter().collect(),
        };
        note_dialog("open", &picked);
        Ok(picked)
    }
}

/// Whether a portal backend implements FileChooser (cached). Bare window managers
/// often run xdg-desktop-portal without one (only -wlr or -hyprland).
#[cfg(target_os = "linux")]
fn file_chooser_portal() -> bool {
    crate::services::portal_version("org.freedesktop.portal.FileChooser").is_some()
}

/// A file dialog request for the helper programs.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
struct DialogSpec<'a> {
    title: &'a str,
    save: bool,
    suggested_name: &'a str,
    multiple: bool,
    directory: bool,
    filters: &'a [(&'a str, &'a [&'a str])],
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DialogHelper {
    Zenity,
    Kdialog,
}

/// Patterns like `*.png *.PNG` for a filter entry list.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn glob_list(globs: &[&str]) -> String {
    portal_globs(globs).join(" ")
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
const CONFIRM_OVERWRITE: &str = "--confirm-overwrite";

/// Arguments for zenity or kdialog. Start directory: the user's home.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn helper_args(helper: DialogHelper, d: &DialogSpec, home: &str) -> Vec<String> {
    let mut a: Vec<String> = Vec::new();
    match helper {
        DialogHelper::Zenity => {
            a.extend(["--file-selection".into(), format!("--title={}", d.title)]);
            if d.save {
                // Version 4 always asks before replacing a file, 3 only with this.
                a.extend(["--save".into(), CONFIRM_OVERWRITE.into()]);
                a.push(format!("--filename={home}/{}", d.suggested_name));
            }
            if d.directory {
                a.push("--directory".into());
            }
            if d.multiple {
                a.extend(["--multiple".into(), "--separator=\n".into()]);
            }
            if !d.directory {
                for (label, globs) in d.filters {
                    a.push(format!("--file-filter={label} | {}", glob_list(globs)));
                }
            }
        }
        DialogHelper::Kdialog => {
            let filter = d.filters.iter().map(|(label, globs)| format!("{label} ({})", glob_list(globs))).collect::<Vec<_>>().join("\n");
            if d.directory {
                a.extend(["--getexistingdirectory".into(), home.to_string()]);
            } else if d.save {
                a.extend(["--getsavefilename".into(), format!("{home}/{}", d.suggested_name), filter]);
            } else {
                a.extend(["--getopenfilename".into(), home.to_string(), filter]);
                if d.multiple {
                    a.extend(["--multiple".into(), "--separate-output".into()]);
                }
            }
            a.extend(["--title".into(), d.title.to_string()]);
        }
    }
    a
}

/// Paths a helper printed (one per line; empty output = cancelled).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn parse_helper_output(out: &str) -> Vec<PathBuf> {
    out.lines().map(str::trim_end).filter(|l| l.starts_with('/')).map(PathBuf::from).collect()
}

/// The file dialog without a FileChooser portal: zenity (GTK) or kdialog (Qt), the
/// native-looking one first. Exit status 1 means "cancelled" for both.
#[cfg(target_os = "linux")]
fn helper_dialog(d: &DialogSpec) -> Result<Vec<PathBuf>> {
    use std::process::{Command, Stdio};
    let qt = matches!(crate::services::current(), crate::Desktop::Kde | crate::Desktop::Lxqt);
    let order = if qt { [DialogHelper::Kdialog, DialogHelper::Zenity] } else { [DialogHelper::Zenity, DialogHelper::Kdialog] };
    let Some(helper) = order.into_iter().find(|h| crate::services::which(if *h == DialogHelper::Zenity { "zenity" } else { "kdialog" }).is_some()) else {
        bail!("no file dialog is available: install xdg-desktop-portal-gtk (or -kde / -gnome) for the portal's file chooser, or zenity");
    };
    let program = if helper == DialogHelper::Zenity { "zenity" } else { "kdialog" };
    log::debug!("no FileChooser portal: using {program}");
    let home = captare_core::paths::home().to_string_lossy().into_owned();
    // The dialog stays open as long as the user needs (this runs on a worker thread).
    let mut args = helper_args(helper, d, &home);
    let run = |args: &[String]| Command::new(program).args(args).stdin(Stdio::null()).stderr(Stdio::null()).output();
    let mut out = run(&args)?;
    // A version without that option refuses to start.
    if !matches!(out.status.code(), Some(0 | 1)) && args.iter().any(|a| a == CONFIRM_OVERWRITE) {
        log::debug!("{program} ended with {}; trying without {CONFIRM_OVERWRITE}", out.status);
        args.retain(|a| a != CONFIRM_OVERWRITE);
        out = run(&args)?;
    }
    match out.status.code() {
        Some(0) => Ok(parse_helper_output(&String::from_utf8_lossy(&out.stdout))),
        Some(1) => Ok(Vec::new()),
        _ => bail!("{program} failed ({})", out.status),
    }
}

#[cfg(target_os = "linux")]
fn open_file_linux(path: &Path) -> Result<()> {
    // A folder goes to the picked file manager, or to the default one when it is
    // already running (at once, where the portal starts a new process every time).
    if path.is_dir() {
        match crate::file_manager::open(path, None) {
            Ok(true) => return Ok(()),
            Ok(false) => {}
            Err(e) => log::debug!("file manager: {e:#}; trying the portal"),
        }
    }
    if crate::services::portal_version("org.freedesktop.portal.OpenURI").is_some() {
        let file = std::fs::File::open(path)?;
        match with_timeout(CALL_TIMEOUT, async { ashpd::desktop::open_uri::OpenFileRequest::default().ask(false).send_file(&file).await.map(|_| ()) }) {
            Ok(()) => return Ok(()),
            Err(e) => log::debug!("OpenURI portal failed ({e}); trying xdg-open"),
        }
    }
    open_with_helpers(&path.to_string_lossy())
}

/// How long an OpenURI request may take. The portal answers once the app was launched
/// (or after its app chooser, which `ask(false)` shows only without a default handler),
/// so this only cuts off a portal whose backend never answers.
#[cfg(target_os = "linux")]
const CALL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// Run a portal request with a deadline, so a portal frontend whose backend never
/// answers can't hang the caller.
#[cfg(target_os = "linux")]
fn with_timeout<T>(d: std::time::Duration, f: impl std::future::Future<Output = Result<T, ashpd::Error>>) -> Result<T, String> {
    smol::block_on(smol::future::or(async { f.await.map_err(|e| e.to_string()) }, async {
        smol::Timer::after(d).await;
        Err(format!("the portal did not answer within {} s", d.as_secs()))
    }))
}

/// Open a URI or path with the first launcher that exists: `xdg-open` (xdg-utils), then
/// `gio open` (GLib), then `kde-open`.
#[cfg(target_os = "linux")]
fn open_with_helpers(target: &str) -> Result<()> {
    for (program, args) in [("xdg-open", &[][..]), ("gio", &["open"][..]), ("kde-open", &[][..])] {
        if crate::services::which(program).is_none() {
            continue;
        }
        let mut argv: Vec<&str> = args.to_vec();
        argv.push(target);
        match spawn_detached(program, &argv) {
            Ok(()) => {
                log::debug!("handed to {program}");
                return Ok(());
            }
            Err(e) => log::debug!("{program} failed: {e}"),
        }
    }
    bail!("nothing can open files or links here: install xdg-utils (xdg-open) or xdg-desktop-portal")
}

/// Spawn a helper without a shell, detached from our stdio, and reap it in a thread.
#[allow(dead_code)]
pub(crate) fn spawn_detached(program: &str, args: &[&str]) -> Result<()> {
    use std::process::{Command, Stdio};
    let mut child = Command::new(program).args(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn()?;
    // Only the program's name: an argument can be a link.
    let name = program.to_string();
    std::thread::spawn(move || match child.wait() {
        Ok(s) if s.success() => log::debug!("{name} ended"),
        Ok(s) => log::warn!("{name} failed ({s})"),
        Err(e) => log::debug!("waiting for {name}: {e}"),
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uri_safety() {
        assert!(is_safe_uri("https://i.imgur.com/x.png"));
        assert!(is_safe_uri("mailto:a@b.c"));
        assert!(!is_safe_uri("file:///home/u/a.png"));
        assert!(!is_safe_uri("FILE:////attacker/share/x.exe"));
        assert!(!is_safe_uri("javascript:alert(1)"));
        assert!(!is_safe_uri("smb://host/share"));
        assert!(!is_safe_uri("https://x\n--flag"));
    }
}

#[cfg(test)]
mod filter_tests {
    use super::*;

    #[test]
    fn bare_extensions_become_globs() {
        assert_eq!(super::portal_globs(&["png", ".jpg", "*.webp"]), vec!["*.png", "*.PNG", "*.jpg", "*.JPG", "*.webp"]);
    }

    const IMAGES: &[(&str, &[&str])] = &[("Images", &["png", "jpg"])];

    #[test]
    fn zenity_arguments() {
        let open = DialogSpec { title: "Open", save: false, suggested_name: "", multiple: true, directory: false, filters: IMAGES };
        assert_eq!(
            helper_args(DialogHelper::Zenity, &open, "/home/u"),
            ["--file-selection", "--title=Open", "--multiple", "--separator=\n", "--file-filter=Images | *.png *.PNG *.jpg *.JPG"]
        );
        let save = DialogSpec { title: "Save", save: true, suggested_name: "a.png", multiple: false, directory: false, filters: IMAGES };
        assert_eq!(helper_args(DialogHelper::Zenity, &save, "/home/u"), ["--file-selection", "--title=Save", "--save", "--confirm-overwrite", "--filename=/home/u/a.png", "--file-filter=Images | *.png *.PNG *.jpg *.JPG"]);
        let dir = DialogSpec { title: "Folder", save: false, suggested_name: "", multiple: false, directory: true, filters: IMAGES };
        assert_eq!(helper_args(DialogHelper::Zenity, &dir, "/h"), ["--file-selection", "--title=Folder", "--directory"]);
    }

    #[test]
    fn kdialog_arguments() {
        let open = DialogSpec { title: "Open", save: false, suggested_name: "", multiple: true, directory: false, filters: IMAGES };
        assert_eq!(
            helper_args(DialogHelper::Kdialog, &open, "/home/u"),
            ["--getopenfilename", "/home/u", "Images (*.png *.PNG *.jpg *.JPG)", "--multiple", "--separate-output", "--title", "Open"]
        );
        let save = DialogSpec { title: "Save", save: true, suggested_name: "a.png", multiple: false, directory: false, filters: IMAGES };
        assert_eq!(helper_args(DialogHelper::Kdialog, &save, "/h"), ["--getsavefilename", "/h/a.png", "Images (*.png *.PNG *.jpg *.JPG)", "--title", "Save"]);
        let dir = DialogSpec { title: "Folder", save: false, suggested_name: "", multiple: false, directory: true, filters: &[] };
        assert_eq!(helper_args(DialogHelper::Kdialog, &dir, "/h"), ["--getexistingdirectory", "/h", "--title", "Folder"]);
    }

    #[test]
    fn helper_output() {
        assert_eq!(parse_helper_output("/a/b c.png\n/d.png\n"), vec![PathBuf::from("/a/b c.png"), PathBuf::from("/d.png")]);
        assert!(parse_helper_output("\n").is_empty());
    }
}
