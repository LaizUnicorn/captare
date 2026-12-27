//! The right-click menu of captures and uploads, shared by Home and the History window
//! (ShareX's task menu): everything that can be done with one or several history entries.
//! Only what applies to the entries is offered.

use std::path::{Path, PathBuf};
use std::rc::Rc;

use captare_core::AfterCaptureTask;
use captare_core::history::{EntryKind, HistoryEntry};
use captare_core::result_format::{self, LinkFormat, ResultVars};
use captare_upload::{DataKind, mime_for_path};
use gpui::{App, AppContext as _, Keystroke};

use crate::command::Command;
use crate::i18n::tr;
use crate::pipeline;
use crate::state::AppState;
use crate::ui::menu::MenuItem;
use crate::ui::tools_extra::ExtraTool;
use crate::ui::tools_more::MoreTool;

/// What has a key of its own (also while the menu is closed, on the selected entries).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Open,
    OpenFolder,
    /// The links, or the paths of entries without one.
    CopyLink,
    CopyFile,
    CopyImage,
    CopyPath,
    Upload,
    Download,
    Edit,
    Pin,
}

impl Key {
    fn label(self) -> &'static str {
        match self {
            Key::Open => "Enter",
            Key::OpenFolder => "Shift+Enter",
            Key::CopyLink => "Ctrl+C",
            Key::CopyFile => "Shift+C",
            Key::CopyImage => "Alt+C",
            Key::CopyPath => "Ctrl+Shift+C",
            Key::Upload => "Ctrl+U",
            Key::Download => "Ctrl+D",
            Key::Edit => "Ctrl+E",
            Key::Pin => "Ctrl+P",
        }
    }

    /// The action of a key press, if it is one of these.
    pub fn of(k: &Keystroke) -> Option<Key> {
        let m = &k.modifiers;
        Some(match (m.control || m.platform, m.shift, m.alt, k.key.as_str()) {
            (_, false, false, "enter") => Key::Open,
            (false, true, false, "enter") => Key::OpenFolder,
            (true, false, false, "c") => Key::CopyLink,
            (false, true, false, "c") => Key::CopyFile,
            (false, false, true, "c") => Key::CopyImage,
            (true, true, false, "c") => Key::CopyPath,
            (true, false, false, "u") => Key::Upload,
            (true, false, false, "d") => Key::Download,
            (true, false, false, "e") => Key::Edit,
            (true, false, false, "p") => Key::Pin,
            _ => return None,
        })
    }
}

fn existing(e: &HistoryEntry) -> Option<PathBuf> {
    e.file_path.clone().filter(|p| p.is_file())
}

/// The thumbnail that "Save Thumbnail to File" put beside an entry's file.
fn thumbnail(e: &HistoryEntry, cx: &App) -> Option<PathBuf> {
    let file = existing(e)?;
    let t = pipeline::thumbnail_file(&file, &AppState::config(cx).output.thumbnail_suffix);
    (t != file && t.is_file()).then_some(t)
}

/// The files of `entries` that are there.
pub fn files(entries: &[HistoryEntry]) -> Vec<PathBuf> {
    entries.iter().filter_map(existing).collect()
}

/// A picture Captare can open (not a drawing like SVG).
pub fn is_picture(p: &Path) -> bool {
    let mime = mime_for_path(p);
    mime.starts_with("image/") && mime != "image/svg+xml"
}

fn pictures(entries: &[HistoryEntry]) -> Vec<PathBuf> {
    files(entries).into_iter().filter(|p| is_picture(p)).collect()
}

fn is_gif(p: &Path) -> bool {
    mime_for_path(p) == "image/gif"
}

/// A text file small enough for the clipboard.
fn is_text(e: &HistoryEntry, p: &Path) -> bool {
    let mime = mime_for_path(p);
    let document = p.extension().is_some_and(|x| x.eq_ignore_ascii_case("docx") || x.eq_ignore_ascii_case("rtf"));
    let text = (e.kind == EntryKind::Text && !document) || mime.starts_with("text/") || matches!(mime, "application/json" | "application/xml");
    text && std::fs::metadata(p).is_ok_and(|m| m.len() <= 4 << 20)
}

/// The link leads to a file itself, not to a page about it: its last part has an
/// extension that isn't a page's.
fn is_file_link(url: &str) -> bool {
    let Ok(u) = captare_upload::http::check_url(url, true) else { return false };
    let Some(name) = u.path_segments().and_then(|mut s| s.next_back()) else { return false };
    let Some((stem, ext)) = name.rsplit_once('.') else { return false };
    !stem.is_empty()
        && (1..=10).contains(&ext.len())
        && ext.bytes().all(|b| b.is_ascii_alphanumeric())
        && !["html", "htm", "php", "asp", "aspx", "jsp"].iter().any(|p| ext.eq_ignore_ascii_case(p))
}

/// A web link (what can be shortened, shared or searched for).
fn web_link(e: &HistoryEntry) -> Option<String> {
    e.url.clone().or_else(|| e.short_url.clone()).filter(|u| u.starts_with("https://") || u.starts_with("http://"))
}

fn vars(e: &HistoryEntry) -> ResultVars {
    ResultVars {
        url: e.url.clone().or_else(|| e.short_url.clone()),
        short_url: e.short_url.clone(),
        thumbnail_url: e.thumbnail_url.clone(),
        deletion_url: e.deletion_url.clone(),
        file: e.file_path.clone(),
        file_name: Some(e.file_name.clone()).filter(|n| !n.is_empty()),
        upload_time: Some(e.created),
    }
}

/// Recognize the text in a picture file.
pub(crate) fn recognize_file(p: PathBuf, cx: &mut App) {
    process(move || captare_image::encode::open(&p), Some(vec![AfterCaptureTask::PerformOcr]), cx)
}

/// Run work off the UI thread; a failure is shown.
fn background(title: &'static str, work: impl FnOnce() -> anyhow::Result<()> + Send + 'static, cx: &mut App) {
    cx.spawn(async move |cx| {
        if let Err(e) = cx.background_spawn(async move { work() }).await {
            cx.update(|cx| pipeline::error(title, &e, cx));
        }
    })
    .detach();
}

fn copy_text(text: String, cx: &App) {
    if !text.is_empty() {
        AppState::get(cx).commands.send(Command::CopyText { text });
    }
}

fn lines(entries: &[HistoryEntry], f: impl Fn(&HistoryEntry) -> Option<String>) -> String {
    entries.iter().filter_map(f).filter(|s| !s.is_empty()).collect::<Vec<_>>().join("\n")
}

/// A line for each entry: its link, or the path of one without a link.
fn links_or_paths(entries: &[HistoryEntry]) -> String {
    lines(entries, |e| e.best_url().filter(|u| !u.is_empty()).map(str::to_string).or_else(|| LinkFormat::LocalPath.render(&vars(e), false)))
}

/// Whether `key` does something for these entries.
fn applies(key: Key, entries: &[HistoryEntry]) -> bool {
    match (key, entries) {
        (_, []) => false,
        (Key::Open, [e]) => existing(e).is_some() || e.best_url().is_some(),
        (Key::OpenFolder, [e]) => existing(e).is_some(),
        (Key::Edit | Key::Pin, [e]) => existing(e).is_some_and(|p| is_picture(&p)),
        (Key::CopyImage, [e]) => existing(e).is_some_and(|p| is_picture(&p)),
        (Key::Open | Key::OpenFolder | Key::Edit | Key::Pin | Key::CopyImage, _) => false,
        (Key::CopyLink, es) => es.iter().any(|e| e.best_url().is_some() || e.file_path.is_some()),
        (Key::CopyPath, es) => es.iter().any(|e| e.file_path.is_some()),
        (Key::CopyFile | Key::Upload, es) => es.iter().any(|e| existing(e).is_some()),
        (Key::Download, es) => es.iter().any(|e| e.url.as_deref().is_some_and(is_file_link)),
    }
}

/// What a short menu offers for one entry: the keys with their name and icon there.
/// Looks at the disk, so not for the UI thread.
pub fn quick_keys(e: &HistoryEntry, archived: bool) -> Vec<(Key, &'static str, &'static str)> {
    let es = std::slice::from_ref(e);
    let mut v = Vec::new();
    if existing(e).is_none() && archived {
        v.push((Key::Open, tr("Open from Archive"), "archive"));
    } else if applies(Key::Open, es) {
        v.push((Key::Open, tr("Open"), if existing(e).is_some() { "open" } else { "link" }));
    }
    let link = e.best_url().is_some_and(|u| !u.is_empty());
    let all = [
        (Key::OpenFolder, tr("Show in Folder"), "folder"),
        (Key::CopyImage, tr("Copy Image"), "clipboard"),
        (Key::CopyFile, tr("Copy File"), "copy"),
        (Key::CopyLink, tr("Copy Link"), "link"),
        (Key::CopyPath, tr("Copy Path"), "copy"),
        (Key::Edit, tr("Edit Image"), "edit"),
        (Key::Pin, tr("Pin to Screen"), "pin"),
        (Key::Upload, tr("Upload File"), "upload"),
        (Key::Download, tr("Download"), "save"),
    ];
    v.extend(all.into_iter().filter(|(k, _, _)| applies(*k, es) && (*k != Key::CopyLink || link)));
    v
}

/// Do what `key` stands for with `entries`; false when it doesn't apply to them.
pub fn run(key: Key, entries: &[HistoryEntry], cx: &mut App) -> bool {
    // The file was packed into an archive: take it out there.
    if let (Key::Open, [e]) = (key, entries)
        && existing(e).is_none()
        && crate::ui::archive_window::is_archived(e.id, cx)
    {
        crate::ui::archive_window::open_history_entry(e.id, cx);
        return true;
    }
    if !applies(key, entries) {
        return false;
    }
    let first = &entries[0];
    let send = |c: Command, cx: &App| AppState::get(cx).commands.send(c);
    match key {
        // A link's file is a shortcut to it, which not every system can open.
        Key::Open => match (existing(first).filter(|_| first.kind != EntryKind::Url || first.best_url().is_none()), first.best_url()) {
            (Some(path), _) => send(Command::OpenPath { path }, cx),
            (None, Some(u)) => send(Command::OpenUrl { url: u.to_string() }, cx),
            (None, None) => {}
        },
        Key::OpenFolder => {
            if let Some(path) = existing(first) {
                send(Command::RevealPath { path }, cx);
            }
        }
        Key::CopyLink => {
            copy_text(links_or_paths(entries), cx);
        }
        Key::CopyPath => copy_text(lines(entries, |e| LinkFormat::LocalPath.render(&vars(e), false)), cx),
        Key::CopyFile => {
            let f = files(entries);
            background(tr("Copying failed"), move || captare_capture::clipboard::set_files(f), cx);
        }
        Key::CopyImage => {
            if let Some(p) = existing(first) {
                background(tr("Copying failed"), move || captare_capture::clipboard::set_image_png(captare_image::encode::encode_png(&captare_image::encode::open(&p)?)?), cx);
            }
        }
        Key::Upload => pipeline::upload_files(files(entries), None, cx),
        Key::Download => {
            for e in entries.iter().filter(|e| e.url.as_deref().is_some_and(is_file_link)) {
                download(e.clone(), cx);
            }
        }
        Key::Edit => {
            if let Some(path) = existing(first) {
                send(Command::EditImage { path }, cx);
            }
        }
        Key::Pin => {
            if let Some(path) = existing(first) {
                send(Command::PinImage { path }, cx);
            }
        }
    }
    true
}

/// Download an upload into the captures folder. An entry whose local file is gone gets
/// this one, so everything that needs a file works on it again.
fn download(e: HistoryEntry, cx: &mut App) {
    let Some(url) = e.url.clone() else { return };
    let (config, history) = (AppState::config(cx).clone(), AppState::get(cx).history.clone());
    cx.spawn(async move |cx| {
        let r = cx
            .background_spawn(async move {
                let temp = crate::ui::tools::download(&url, &config.upload, &std::sync::atomic::AtomicBool::new(false), false)?;
                let keep = || -> anyhow::Result<PathBuf> {
                    let name = temp.file_name().ok_or_else(|| anyhow::anyhow!("the download has no name"))?.to_owned();
                    // Beside the captures of today: their folder, the download's own name.
                    let like = crate::headless::output_path(&config.task, &Default::default(), "png", &config.output.screenshots_dir)?;
                    Ok(captare_core::fsutil::write_unique(&like.with_file_name(name), &std::fs::read(&temp)?)?)
                };
                // The temporary copy goes whether or not it could be kept.
                let saved = keep();
                let _ = std::fs::remove_file(&temp);
                let saved = saved?;
                if existing(&e).is_none()
                    && let Ok(h) = history.lock()
                {
                    h.set_file_path(e.id, &saved)?;
                }
                anyhow::Ok(saved)
            })
            .await;
        cx.update(|cx| match r {
            Ok(path) => {
                log::info!("history: an upload was downloaded to {}", path.display());
                let picture = is_picture(&path).then(|| path.clone());
                let actions = vec![(Command::OpenPath { path: path.clone() }, tr("Open")), (Command::RevealPath { path: path.clone() }, tr("Show in Folder"))];
                pipeline::notify(tr("Downloaded"), path.display().to_string(), picture, actions, cx);
                crate::ui::main_window::refresh_history(cx);
            }
            Err(e) => pipeline::error(tr("Download failed"), &e, cx),
        });
    })
    .detach();
}

/// Shorten an entry's link with `service`, keep the short link in its history and copy it.
fn shorten(id: i64, url: String, service: String, cx: &mut App) {
    let mut task = AppState::config(cx).task.clone();
    crate::headless::pick_destination(&mut task, DataKind::Url, service);
    cx.spawn(async move |cx| {
        // The entry manages its upload; the short link is only another link to it.
        let short = match pipeline::shorten(url, &task, cx).await {
            Ok(s) => s.url,
            Err(e) => return cx.update(|cx| pipeline::error(tr("URL shortening failed"), &e, cx)),
        };
        let history = cx.update(|cx| AppState::get(cx).history.clone());
        let s = short.clone();
        let kept = cx
            .background_spawn(async move {
                let h = history.lock().map_err(|_| anyhow::anyhow!("the history database is unavailable"))?;
                if let Some(mut e) = h.get(id)? {
                    e.short_url = Some(s);
                    h.update_urls(&e)?;
                }
                anyhow::Ok(())
            })
            .await;
        cx.update(|cx| {
            if let Err(e) = kept {
                log::error!("history: {e:#}");
            }
            copy_text(short.clone(), cx);
            pipeline::notify(tr("Short link copied"), short.clone(), None, vec![(Command::OpenUrl { url: short }, tr("Open"))], cx);
            crate::ui::main_window::refresh_history(cx);
        });
    })
    .detach();
}

fn share(service: String, url: String, cx: &mut App) {
    cx.spawn(async move |cx| {
        if let Err(e) = pipeline::share_with(Some(service), url, cx).await {
            cx.update(|cx| pipeline::error(tr("Sharing the link failed"), &e, cx));
        }
    })
    .detach();
}

/// Make one image of `work`'s and run it through `tasks` (or the usual after-capture ones).
fn process(work: impl FnOnce() -> anyhow::Result<image::RgbaImage> + Send + 'static, tasks: Option<Vec<AfterCaptureTask>>, cx: &mut App) {
    let mut task = AppState::config(cx).task.clone();
    if let Some(t) = tasks {
        task.after_capture = t;
    }
    cx.spawn(async move |cx| {
        let img = cx.background_spawn(async move { work() }).await;
        cx.update(|cx| match img {
            Ok(img) => pipeline::spawn_process_image(img, task, tr("Task failed"), cx),
            Err(e) => pipeline::error(tr("Cannot open image"), &e, cx),
        });
    })
    .detach();
}

fn combine(files: Vec<PathBuf>, vertical: bool, cx: &mut App) {
    use captare_image::tools::{Align, Orientation, combine};
    let work = move || {
        let imgs = files.iter().map(|f| captare_image::encode::open(f)).collect::<anyhow::Result<Vec<_>>>()?;
        let way = if vertical { Orientation::Vertical } else { Orientation::Horizontal };
        combine(&imgs, way, Align::Center, 0, captare_core::effects::Rgba::TRANSPARENT)
    };
    process(work, None, cx);
}

fn run_action(action: captare_core::config::CustomAction, files: Vec<PathBuf>, cx: &mut App) {
    let work = move || {
        let wait = std::time::Duration::from_secs(300);
        for_each_file(files.iter().filter(|f| captare_tools::actions::applies_to(&action, f)), |f| captare_tools::actions::run(&action, f, None, wait).map(drop))
    };
    background(tr("Custom action failed"), work, cx);
}

/// `work` on every file, also after one failed; all failures are reported together.
fn for_each_file<'a>(files: impl Iterator<Item = &'a PathBuf>, work: impl Fn(&Path) -> anyhow::Result<()>) -> anyhow::Result<()> {
    let failed: Vec<String> = files.filter_map(|f| work(f).err().map(|e| format!("{}: {e:#}", f.display()))).collect();
    anyhow::ensure!(failed.is_empty(), "{}", failed.join("; "));
    Ok(())
}

/// The menu for `entries`. `manage` (favorites, tags, …) and `delete` are the window's own
/// items, since each window keeps its own list and asks in its own way.
pub fn items(entries: Vec<HistoryEntry>, manage: Vec<MenuItem>, delete: Vec<MenuItem>, cx: &App) -> Vec<MenuItem> {
    let es: Rc<[HistoryEntry]> = entries.into();
    let one = if let [e] = &es[..] { Some(e.clone()) } else { None };
    let by_key = |key: Key, label: &str, ic: &'static str| {
        let es2 = es.clone();
        applies(key, &es).then(|| {
            MenuItem::action(label.to_string(), move |_, cx| {
                run(key, &es2, cx);
            })
            .icon(ic)
            .shortcut(Some(key.label()))
        })
    };
    let mut out = Vec::new();
    // Check File Integrity: shown further down, with Analyze Image and Recognize Text.
    let mut check = None;
    if es.len() > 1 {
        out.push(MenuItem::header(trn!("{n} item selected", "{n} items selected", es.len())));
    }

    if let Some(e) = &one {
        let file = existing(e);
        let archived = file.is_none() && crate::ui::archive_window::is_archived(e.id, cx);
        if archived {
            let id = e.id;
            out.push(MenuItem::action(tr("Open from Archive"), move |_, cx| crate::ui::archive_window::open_history_entry(id, cx)).icon("archive").shortcut(Some(Key::Open.label())));
        }
        let mut open = Vec::new();
        for (label, url) in [(tr("URL"), &e.url), (tr("Short URL"), &e.short_url), (tr("Thumbnail URL"), &e.thumbnail_url), (tr("Deletion URL"), &e.deletion_url)] {
            if let Some(url) = url.clone().filter(|u| !u.is_empty()) {
                // Without a file, Enter opens the link.
                let enter = file.is_none() && !archived && e.best_url() == Some(url.as_str());
                open.push(MenuItem::action(label, move |_, cx| AppState::get(cx).commands.send(Command::OpenUrl { url: url.clone() })).icon("link").shortcut(enter.then(|| Key::Open.label())));
            }
        }
        if file.is_some() {
            if !open.is_empty() {
                open.push(MenuItem::Separator);
            }
            open.extend(by_key(Key::Open, tr("File"), "open"));
            open.extend(by_key(Key::OpenFolder, tr("Folder"), "folder"));
        }
        if let Some(p) = thumbnail(e, cx) {
            open.push(MenuItem::action(tr("Thumbnail File"), move |_, cx| {
                let p = p.clone();
                background(tr("Cannot open the file"), move || captare_capture::portal::open_path(&p), cx)
            }).icon("image"));
        }
        if !open.is_empty() {
            out.push(MenuItem::submenu(tr("Open"), open).icon("open"));
        }
        if let Some(f) = file.clone() {
            check = Some(MenuItem::action(tr("Check File Integrity"), move |_, cx| crate::integrity::check_one(f.clone(), cx)).icon("alert"));
        }
    }
    out.push(MenuItem::submenu(tr("Copy"), copy_items(&es, &by_key, cx)).icon("copy"));
    if let Some(e) = &one {
        let text = |label: &'static str, ic: &'static str, text: Option<String>| text.map(|s| MenuItem::action(label, move |_, cx| crate::ui::tools::open_text_result(label, s.clone(), cx)).icon(ic));
        out.extend(text(tr("Show Upload Error"), "alert", crate::unsent::errors(Some(e.id))));
        out.extend(text(tr("Show Response"), "text", pipeline::answer_of(e.id)));
    }
    // Greyed out while "Disable Uploads" is on.
    let uploads_on = !AppState::config(cx).upload.off();
    out.extend(by_key(Key::Upload, if one.is_some() { tr("Upload File") } else { tr("Upload Files") }, "upload").map(|i| i.enabled(uploads_on)));
    out.extend(by_key(Key::Download, tr("Download"), "save"));

    let pics = pictures(&es);
    let all = files(&es);
    out.extend(by_key(Key::Edit, tr("Edit Image"), "edit"));
    let single_picture = one.as_ref().and_then(|_| pics.first().cloned());
    let more = |label: &str, ic: &'static str, tool: MoreTool, p: PathBuf| MenuItem::action(label.to_string(), move |_, cx| crate::ui::tools_more::open_file(tool, Some(p.clone()), cx)).icon(ic);
    let extra = |label: &str, ic: &'static str, tool: ExtraTool, f: Vec<PathBuf>| MenuItem::action(label.to_string(), move |_, cx| crate::ui::tools_extra::open_files(tool, f.clone(), cx)).icon(ic);
    if let Some(p) = &single_picture {
        out.push(more(tr("Photo Editor"), "image", MoreTool::PhotoEditor, p.clone()));
        out.push(more(tr("Pixel Editor"), "grid", MoreTool::PixelEditor, p.clone()));
    }
    if !pics.is_empty() {
        out.push(extra(if one.is_some() { tr("Resize Image") } else { tr("Resize Images") }, "fit", ExtraTool::ImageResizer, pics.clone()));
    }
    if let [f] = &all[..]
        && one.is_some()
    {
        if crate::headless::is_video(f) {
            out.push(extra(tr("Trim Video"), "cut", ExtraTool::VideoTrimmer, vec![f.clone()]));
        } else if is_gif(f) {
            out.push(more(tr("Trim GIF"), "gif", MoreTool::AnimatedGifTrimmer, f.clone()));
        }
    }
    if let Some(p) = &single_picture {
        out.push(extra(tr("Beautify Image"), "sticker", ExtraTool::ImageBeautifier, vec![p.clone()]));
        let p = p.clone();
        out.push(MenuItem::action(tr("Add Image Effects"), move |_, cx| crate::ui::effects::open(p.clone(), cx)).icon("effects"));
    }
    out.extend(by_key(Key::Pin, tr("Pin to Screen"), "pin"));
    if pics.len() > 1 {
        let way = |label: &str, vertical: bool| {
            let f = pics.clone();
            MenuItem::action(label.to_string(), move |_, cx| combine(f.clone(), vertical, cx)).icon("combine")
        };
        out.push(MenuItem::submenu(tr("Combine Images"), vec![way(tr("Side by Side"), false), way(tr("Stacked"), true)]).icon("combine"));
    }
    let actions: Vec<MenuItem> = AppState::config(cx)
        .actions
        .iter()
        .filter(|a| all.iter().any(|f| captare_tools::actions::applies_to(a, f)))
        .map(|a| {
            let (a, f) = (a.clone(), all.clone());
            MenuItem::action(a.name.clone(), move |_, cx| run_action(a.clone(), f.clone(), cx)).icon("play")
        })
        .collect();
    if !actions.is_empty() {
        out.push(MenuItem::submenu(tr("Run Action"), actions).icon("play"));
    }

    if let Some(e) = &one {
        let rest = out.len();
        out.push(MenuItem::Separator);
        if let Some(url) = web_link(e) {
            link_items(e, &url, &mut out, cx);
        }
        if let Some(p) = &single_picture {
            let p2 = p.clone();
            out.push(more(tr("Analyze Image"), "search", MoreTool::AnalyzeImage, p.clone()));
            out.push(
                MenuItem::action(tr("Recognize Text (OCR)"), move |_, cx| {
                    let p = p2.clone();
                    recognize_file(p, cx)
                })
                .icon("ocr"),
            );
        }
        out.extend(check);
        if out.len() == rest + 1 {
            out.pop();
        }
    }
    let on_host = match &one {
        Some(e) => remote_items(e, cx),
        None => bulk_remote_items(&es, cx),
    };
    for group in [manage, on_host, delete] {
        if !group.is_empty() {
            out.push(MenuItem::Separator);
            out.extend(group);
        }
    }
    out
}

/// What can be done with an entry's upload on its host (see [`crate::remote_manage`]).
fn remote_items(e: &HistoryEntry, cx: &App) -> Vec<MenuItem> {
    use captare_upload::remote::RemoteAction;
    let Some(o) = crate::remote_manage::offer(e, cx) else { return vec![] };
    let mut out = Vec::new();
    for a in &o.actions {
        let (label, icon) = match a {
            RemoteAction::Clicks => (tr("Count Clicks").to_string(), "info"),
            RemoteAction::StopSharing => (tr("Stop Sharing…").to_string(), "lock"),
            RemoteAction::Delete => (trf!("Delete from {host}…", host = o.host), "trash"),
        };
        let (e, a) = (e.clone(), *a);
        out.push(MenuItem::action(label, move |_, cx| crate::remote_manage::start(e.clone(), a, cx)).icon(icon));
    }
    if let Some(page) = o.page {
        let label = if o.host.is_empty() { tr("Open the Delete Page").to_string() } else { trf!("Delete from {host} (Opens Its Page)", host = o.host) };
        out.push(MenuItem::action(label, move |_, cx| AppState::get(cx).commands.send(Command::OpenUrl { url: page.clone() })).icon("trash"));
    }
    out
}

/// Deleting several entries' uploads at once, where at least one can be.
fn bulk_remote_items(es: &Rc<[HistoryEntry]>, cx: &App) -> Vec<MenuItem> {
    let can = es.iter().filter(|e| crate::remote_manage::offer(e, cx).is_some_and(|o| o.actions.contains(&captare_upload::remote::RemoteAction::Delete))).count();
    if can == 0 {
        return vec![];
    }
    let all: Vec<HistoryEntry> = es.to_vec();
    vec![MenuItem::action(trn!("Delete {n} Upload from Its Host…", "Delete {n} Uploads from Their Hosts…", can), move |_, cx| crate::remote_manage::delete_all(all.clone(), cx)).icon("trash")]
}

/// What can be done with one entry's link.
fn link_items(e: &HistoryEntry, url: &str, out: &mut Vec<MenuItem>, cx: &App) {
    let st = AppState::get(cx);
    let mut services = st.registry.list(DataKind::Url);
    services.retain(|u| u.is_configured(&st.config.uploader_options(&u.id()), &st.secrets));
    services.sort_by_key(|u| u.name().to_lowercase());
    if !services.is_empty() {
        let items = services
            .into_iter()
            .map(|u| {
                let (id, url, service) = (e.id, url.to_string(), u.id());
                MenuItem::action(u.name(), move |_, cx| shorten(id, url.clone(), service.clone(), cx)).enabled(!st.config.upload.off())
            })
            .collect();
        out.push(MenuItem::submenu(tr("Shorten URL"), items).icon("link"));
    }
    let best = e.best_url().unwrap_or(url).to_string();
    let share_item = |label: String, service: String, url: String| MenuItem::action(label, move |_, cx| share(service.clone(), url.clone(), cx));
    let is_search = |id: &str| matches!(id, "google_lens" | "bing_visual_search");
    let shares = st.registry.share_targets().into_iter().filter(|s| !is_search(&s.id)).map(|s| share_item(s.name, s.id, best.clone())).collect();
    out.push(MenuItem::submenu(tr("Share URL"), shares).icon("share"));
    if e.kind == EntryKind::Image {
        out.push(share_item(tr("Search with Google Lens").into(), "google_lens".into(), url.to_string()).icon("search"));
        out.push(share_item(tr("Search with Bing Visual Search").into(), "bing_visual_search".into(), url.to_string()).icon("search"));
    }
    out.push(MenuItem::action(tr("Show QR Code"), move |_, cx| crate::ui::tools::open_qr(best.clone(), cx)).icon("qr"));
}

/// The menu's names for the link formats.
fn format_label(f: LinkFormat) -> &'static str {
    match f {
        LinkFormat::Url => tr("URL"),
        LinkFormat::ShortUrl => tr("Short URL"),
        LinkFormat::ThumbnailUrl => tr("Thumbnail URL"),
        LinkFormat::DeletionUrl => tr("Deletion URL"),
        LinkFormat::HtmlLink => tr("HTML Link"),
        LinkFormat::HtmlImage => tr("HTML Image"),
        LinkFormat::HtmlLinkedThumbnail => tr("HTML Linked Thumbnail"),
        LinkFormat::ForumLink => tr("BBCode Link"),
        LinkFormat::ForumImage => tr("BBCode Image"),
        LinkFormat::ForumLinkedThumbnail => tr("BBCode Linked Thumbnail"),
        LinkFormat::MarkdownLink => tr("Markdown Link"),
        LinkFormat::MarkdownImage => tr("Markdown Image"),
        LinkFormat::MarkdownLinkedThumbnail => tr("Markdown Linked Thumbnail"),
        LinkFormat::LocalPath => tr("File Path"),
        LinkFormat::LocalPathUri => tr("File URI"),
        LinkFormat::WikiImage | LinkFormat::WikiLinkedThumbnail => f.label(),
    }
}

fn copy_items(es: &Rc<[HistoryEntry]>, by_key: &dyn Fn(Key, &str, &'static str) -> Option<MenuItem>, cx: &App) -> Vec<MenuItem> {
    let is_image = |e: &HistoryEntry| e.kind == EntryKind::Image;
    let format = |f: LinkFormat, ic: &'static str| {
        let es2 = es.clone();
        es.iter().any(|e| f.render(&vars(e), is_image(e)).is_some()).then(|| {
            MenuItem::action(format_label(f), move |_, cx| copy_text(lines(&es2, |e| f.render(&vars(e), e.kind == EntryKind::Image)), cx)).icon(ic)
        })
    };
    let mut groups: Vec<Vec<MenuItem>> = Vec::new();

    let mut links: Vec<MenuItem> = [LinkFormat::Url, LinkFormat::ShortUrl, LinkFormat::ThumbnailUrl, LinkFormat::DeletionUrl].into_iter().filter_map(|f| format(f, "link")).collect();
    // Ctrl+C copies the short link when there is one.
    let short = es.iter().any(|e| e.short_url.is_some());
    if let Some(i) = links.get_mut(usize::from(short)) {
        *i = i.clone().shortcut(Some(Key::CopyLink.label()));
    }
    groups.push(links);

    let mut contents: Vec<MenuItem> = Vec::new();
    contents.extend(by_key(Key::CopyFile, if es.len() > 1 { tr("Files") } else { tr("File") }, "file"));
    contents.extend(by_key(Key::CopyImage, tr("Image"), "image"));
    if let [e] = &es[..]
        && let Some(p) = existing(e)
    {
        if is_picture(&p) {
            let p = p.clone();
            let size = move || {
                let (w, h) = image::image_dimensions(&p)?;
                captare_capture::clipboard::set_text(format!("{w} x {h}"))
            };
            contents.push(MenuItem::action(tr("Image Dimensions"), move |_, cx| background(tr("Copying failed"), size.clone(), cx)).icon("ruler"));
        }
        if let Some(p) = thumbnail(e, cx) {
            contents.push(MenuItem::action(tr("Thumbnail File"), move |_, cx| {
                let p = p.clone();
                background(tr("Copying failed"), move || captare_capture::clipboard::set_files(vec![p]), cx)
            }).icon("image"));
        }
        if is_text(e, &p) {
            let text = move || captare_capture::clipboard::set_text(String::from_utf8_lossy(&std::fs::read(&p)?).into_owned());
            contents.push(MenuItem::action(tr("Text"), move |_, cx| background(tr("Copying failed"), text.clone(), cx)).icon("text"));
        }
    }
    // Uploaded text and text recognized in a capture, kept with the entry.
    if let [e] = &es[..]
        && !existing(e).is_some_and(|p| is_text(e, &p))
        && let Some(kept) = e.text.clone()
    {
        let label = if e.kind == EntryKind::Text { tr("Text") } else { tr("Recognized Text") };
        contents.push(MenuItem::action(label, move |_, cx| copy_text(kept.clone(), cx)).icon("text"));
    }
    groups.push(contents);

    use LinkFormat as L;
    for group in [
        [L::HtmlLink, L::HtmlImage, L::HtmlLinkedThumbnail],
        [L::ForumLink, L::ForumImage, L::ForumLinkedThumbnail],
        [L::MarkdownLink, L::MarkdownImage, L::MarkdownLinkedThumbnail],
    ] {
        groups.push(group.into_iter().filter_map(|f| format(f, "text")).collect());
    }

    let text = |label: &str, ic: &'static str, f: fn(&HistoryEntry) -> Option<String>| {
        let es2 = es.clone();
        es.iter().any(|e| f(e).is_some()).then(|| MenuItem::action(label.to_string(), move |_, cx| copy_text(lines(&es2, f), cx)).icon(ic))
    };
    let mut paths: Vec<MenuItem> = Vec::new();
    paths.extend(by_key(Key::CopyPath, tr("File Path"), "file"));
    paths.extend(text(tr("File Name"), "file", |e| Path::new(&e.file_name).file_stem().map(|s| s.to_string_lossy().into_owned())));
    paths.extend(text(tr("File Name with Extension"), "file", |e| Some(e.file_name.clone()).filter(|n| Path::new(n).extension().is_some())));
    paths.extend(text(tr("Folder Path"), "folder", |e| e.file_path.as_ref()?.parent().map(|p| p.display().to_string())));
    paths.extend(format(L::LocalPathUri, "file"));
    groups.push(paths);

    // The user's own formats (their names are theirs, not translated).
    let own = AppState::config(cx)
        .upload
        .copy_formats
        .iter()
        .take(32)
        .map(|f| {
            let name = if f.name.trim().is_empty() { f.format.clone() } else { f.name.clone() };
            let (es, f) = (es.clone(), f.format.clone());
            MenuItem::action(name, move |_, cx| copy_text(lines(&es, |e| Some(result_format::expand(&f, &vars(e)))), cx)).icon("text")
        })
        .collect();
    groups.push(own);

    let mut out = Vec::new();
    for g in groups.into_iter().filter(|g| !g.is_empty()) {
        if !out.is_empty() {
            out.push(MenuItem::Separator);
        }
        out.extend(g);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_match_their_labels() {
        let keys = [Key::Open, Key::OpenFolder, Key::CopyLink, Key::CopyFile, Key::CopyImage, Key::CopyPath, Key::Upload, Key::Download, Key::Edit, Key::Pin];
        for k in keys {
            let stroke = Keystroke::parse(&k.label().to_lowercase().replace('+', "-")).unwrap();
            assert_eq!(Key::of(&stroke), Some(k), "{}", k.label());
        }
        for other in ["c", "u", "ctrl-alt-c", "ctrl-shift-u", "delete"] {
            assert_eq!(Key::of(&Keystroke::parse(other).unwrap()), None, "{other}");
        }
    }

    #[test]
    fn only_links_to_files_are_downloaded() {
        for yes in ["https://i.example.com/a/b.png", "http://example.com/x.tar.gz?v=1"] {
            assert!(is_file_link(yes), "{yes}");
        }
        for no in ["https://example.com/", "https://example.com/abc", "https://example.com/view.php?id=1.png", "https://example.com/.png", "file:///c:/a.png", "not a link"] {
            assert!(!is_file_link(no), "{no}");
        }
    }

    #[test]
    fn copying_links_leaves_no_entry_out() {
        let mut local = HistoryEntry::new(EntryKind::Image, "a.png");
        local.file_path = Some(PathBuf::from("a.png"));
        let mut uploaded = HistoryEntry::new(EntryKind::Image, "b.png");
        uploaded.file_path = Some(PathBuf::from("b.png"));
        uploaded.url = Some("https://example.com/b.png".into());
        let text = links_or_paths(&[local.clone(), uploaded, local]);
        assert_eq!(text.lines().collect::<Vec<_>>(), ["a.png", "https://example.com/b.png", "a.png"]);
    }

    #[test]
    fn an_action_goes_on_after_a_file_it_failed_on() {
        let files = ["a", "b", "c"].map(PathBuf::from);
        let tried = std::cell::RefCell::new(Vec::new());
        let e = for_each_file(files.iter(), |f| {
            tried.borrow_mut().push(f.to_path_buf());
            anyhow::ensure!(f == Path::new("b"), "no");
            Ok(())
        })
        .unwrap_err();
        assert_eq!(tried.into_inner(), files);
        assert_eq!(e.to_string(), "a: no; c: no");
        assert!(for_each_file(files.iter(), |_| Ok(())).is_ok());
    }

    #[test]
    fn only_what_applies_is_offered() {
        let t = tempfile::tempdir().unwrap();
        let file = |name: &str, kind| {
            let p = t.path().join(name);
            std::fs::write(&p, b"x").unwrap();
            let mut e = HistoryEntry::new(kind, name);
            e.file_path = Some(p);
            e
        };
        let (image, text) = (file("a.png", EntryKind::Image), file("b.txt", EntryKind::File));
        let mut uploaded = HistoryEntry::new(EntryKind::Image, "c.png");
        uploaded.url = Some("https://example.com/c.png".into());

        let on = |es: &[HistoryEntry]| {
            [Key::Open, Key::OpenFolder, Key::CopyImage, Key::CopyFile, Key::CopyPath, Key::Upload, Key::Download, Key::Edit, Key::Pin].into_iter().filter(|k| applies(*k, es)).collect::<Vec<_>>()
        };
        assert_eq!(on(std::slice::from_ref(&image)), [Key::Open, Key::OpenFolder, Key::CopyImage, Key::CopyFile, Key::CopyPath, Key::Upload, Key::Edit, Key::Pin]);
        assert_eq!(on(std::slice::from_ref(&text)), [Key::Open, Key::OpenFolder, Key::CopyFile, Key::CopyPath, Key::Upload]);
        // Kept only at its destination: opened there, or downloaded.
        assert_eq!(on(std::slice::from_ref(&uploaded)), [Key::Open, Key::Download]);
        assert_eq!(on(&[image.clone(), uploaded]), [Key::CopyFile, Key::CopyPath, Key::Upload, Key::Download]);
        assert_eq!(on(&[]), []);
        assert_eq!(pictures(&[image, text]).len(), 1);
    }
}
