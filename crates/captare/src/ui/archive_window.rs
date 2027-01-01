//! The Archive window: browse the files packed away by archiving, like History.
//!
//! Lists every archived file (from the history database's archive index) with search,
//! a filter per archive, list and grid views, a preview panel and a right-click menu.
//! Files are taken out on demand into a private folder to open, or saved where the user
//! chooses; locked archives ask for their password or private key file.

use crate::ui::clicks::Click;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

use captare_core::history::{ArchivedFile, EntryKind, HistoryQuery, RemoteArchive};
use captare_tools::archive::{self, Locked, SecretString, Unlock};
use gpui::AppContext as _;
use gpui::Focusable as _;
use gpui::{App, Context, ElementId, Entity, FocusHandle, Global, KeyDownEvent, MouseButton, MouseDownEvent, ObjectFit, Subscription, Window, WindowHandle, div, img, prelude::*, px};
use gpui_ce_elements::editable_text::{EditableTextState, StringStorage, TextChanged, text_input};

use crate::command::Command;
use crate::i18n::tr;
use crate::state::AppState;
use crate::theme::{Theme, with_alpha};
use crate::ui::menu::{self, Anchor, MenuItem, MenuState};
use crate::ui::scroll::{bar as scroll_bar, scrolls};
use crate::ui::widgets::*;

/// Width of the preview section.
const PREVIEW_W: f32 = 320.0;

/// Grid cards built at once (the list view is virtualized).
const GRID_PAGE: usize = 400;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum View {
    List,
    Grid,
}

/// What to do once an archive is unlocked.
#[derive(Clone, Debug, PartialEq)]
enum Job {
    /// Open a file in its default app.
    Open(i64),
    /// Show a file inside the window.
    Preview(i64),
    SaveTo(i64, PathBuf),
    /// Copy a whole archive's files into a folder.
    ExtractAll(PathBuf, PathBuf),
}

/// What the window shows for a file.
#[derive(Clone, Debug)]
enum Preview {
    Loading,
    Image(PathBuf),
    /// A video, and a frame from its middle when there is one.
    Video(PathBuf, Option<PathBuf>),
    Text(String),
    /// No in-app view for this kind of file.
    Nothing,
    Failed(String),
}

#[derive(Clone, Debug, PartialEq)]
enum MenuKey {
    File(i64),
    Archive(PathBuf),
}

/// What a background job produced.
enum Done {
    Opened(PathBuf),
    Previewed(Preview, Option<PathBuf>),
    Saved(PathBuf),
    Extracted(PathBuf, usize),
}

/// Text shown in the window at most.
const TEXT_LIMIT: usize = 256 * 1024;

/// An archive in the sidebar.
#[derive(Clone, Debug)]
struct ArchiveInfo {
    path: PathBuf,
    files: usize,
    bytes: u64,
    exists: bool,
    /// Kept on a destination rather than on this computer.
    remote: Option<RemoteArchive>,
    /// Changed or damaged since it was made, by its recorded hash (a missing one is
    /// `exists` false).
    state: Option<crate::ui::main_window::FileState>,
}

pub struct ArchiveWindow {
    /// The pictures this window shows from files: bounded, freed when it closes.
    images: gpui::Entity<crate::ui::bounded_images::BoundedImageCache>,
    files: Vec<ArchivedFile>,
    archives: Vec<ArchiveInfo>,
    thumbs: HashMap<i64, PathBuf>,
    filter: Option<PathBuf>,
    kind: Option<EntryKind>,
    /// The files whose History entry is a favorite, and whether only they are shown.
    favorites: HashSet<i64>,
    favorites_only: bool,
    view: View,
    grid_limit: usize,
    selected: Option<i64>,
    error: Option<String>,
    notice: Option<(String, bool)>,
    busy: Option<String>,
    /// An archive waiting for its password or key, and what to do after.
    asking: Option<(PathBuf, Locked, Job)>,
    /// Passwords typed this session, per archive.
    passwords: HashMap<PathBuf, SecretString>,
    /// Private key files chosen this session, per archive (doesn't overwrite Settings).
    key_files: HashMap<PathBuf, PathBuf>,
    /// A History entry whose file to open once the list has loaded.
    open_after_load: Option<i64>,
    previews: HashMap<i64, Preview>,
    /// The file shown full size inside the window.
    viewing: Option<i64>,
    /// Tells a quick double click (open) from a slow one (side panel).
    clicks: crate::ui::clicks::Clicks,
    /// The side panel was put away with a slow double click.
    panel_hidden: bool,
    /// Plays the shown file when it moves.
    player: Option<Entity<crate::ui::player::Player>>,
    /// Thumbnails being made for the grid, and files already tried.
    thumbs_running: bool,
    thumbs_tried: HashSet<i64>,
    /// Those of them that failed only because their archive (its path) is locked.
    thumbs_locked: HashMap<i64, PathBuf>,
    /// How often a password or key was given.
    unlocks: u64,
    generation: u64,
    menu: MenuState<MenuKey>,
    list_scroll: gpui::UniformListScrollHandle,
    grid_scroll: gpui::ScrollHandle,
    search: Entity<EditableTextState>,
    password: Entity<EditableTextState>,
    focus: FocusHandle,
    _subs: Vec<Subscription>,
}

struct ArchiveHandle(Option<WindowHandle<ArchiveWindow>>);
impl Global for ArchiveHandle {}

fn window_title() -> String {
    crate::ui::window::title(tr("Archive"))
}

/// Whether the viewer is offered: archiving is on, or something was archived before.
pub fn available(cx: &App) -> bool {
    AppState::config(cx).archive.enabled || crate::archiving::has_archives()
}

/// Archiving finished: reload the open window.
pub fn refresh(cx: &mut App) {
    // What was archived changed: asked for again when next needed.
    *ARCHIVED_IDS.lock().unwrap_or_else(|e| e.into_inner()) = None;
    crate::history_sources::invalidate();
    cx.defer(|cx| {
        if let Some(h) = cx.try_global::<ArchiveHandle>().and_then(|g| g.0) {
            let _ = h.update(cx, |w, _, cx| w.reload(cx));
        }
    });
}

/// Open the file of a History entry that was archived (from the History window).
pub fn open_history_entry(history_id: i64, cx: &mut App) {
    open(cx);
    if let Some(h) = cx.try_global::<ArchiveHandle>().and_then(|g| g.0) {
        let _ = h.update(cx, |w, _, cx| {
            w.open_after_load = Some(history_id);
            w.filter = None;
            w.favorites_only = false;
            // A search left in the window could hide the file.
            w.search.update(cx, |s, cx| s.emplace("", cx));
            w.reload(cx);
        });
    }
}

/// The History entries whose files are in archives, and when that was read. Kept so that
/// menus and panels drawn on the UI thread never wait for the database, which a backup holds
/// while it copies it.
static ARCHIVED_IDS: std::sync::Mutex<Option<(std::time::Instant, HashSet<i64>)>> = std::sync::Mutex::new(None);
/// Read again after this, in case `captare archive` ran meanwhile.
const ARCHIVED_IDS_FOR: std::time::Duration = std::time::Duration::from_secs(60);
static ARCHIVED_IDS_LOADING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether a History entry's file is in an archive. Answered from what was read last; until
/// that is there, from the database only when it is free at once.
pub fn is_archived(history_id: i64, cx: &App) -> bool {
    if !crate::archiving::has_archives() {
        return false;
    }
    let known = ARCHIVED_IDS.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(|(at, ids)| (at.elapsed() < ARCHIVED_IDS_FOR, ids.contains(&history_id)));
    if known.is_none_or(|(fresh, _)| !fresh) {
        load_archived_ids(cx);
    }
    match known {
        Some((_, archived)) => archived,
        None => AppState::get(cx).history.try_lock().ok().and_then(|h| h.archived_for(history_id).ok().flatten()).is_some(),
    }
}

/// Read which History entries are archived, in the background.
fn load_archived_ids(cx: &App) {
    use std::sync::atomic::Ordering;
    if ARCHIVED_IDS_LOADING.swap(true, Ordering::SeqCst) {
        return;
    }
    let history = AppState::get(cx).history.clone();
    cx.background_spawn(async move {
        let ids = history.lock().map_err(|_| anyhow::anyhow!("the history database is unavailable")).and_then(|h| Ok(h.archived_files(None)?));
        match ids {
            Ok(files) => set_archived_ids(&files),
            Err(e) => log::debug!("cannot tell which History entries are archived: {e:#}"),
        }
        ARCHIVED_IDS_LOADING.store(false, Ordering::SeqCst);
    })
    .detach();
}

fn set_archived_ids(files: &[ArchivedFile]) {
    let ids = files.iter().filter_map(|f| f.history_id).collect();
    *ARCHIVED_IDS.lock().unwrap_or_else(|e| e.into_inner()) = Some((std::time::Instant::now(), ids));
}

/// One row per file in an archive: a file kept for several History entries has a record for
/// each. Returns the rows, and for the History entries whose rows were left out the row
/// shown in their place.
fn one_per_file(files: Vec<ArchivedFile>) -> (Vec<ArchivedFile>, HashMap<i64, i64>) {
    let mut seen: HashMap<(PathBuf, String), i64> = HashMap::new();
    let mut instead = HashMap::new();
    let mut out = Vec::with_capacity(files.len());
    for f in files {
        match seen.get(&(f.archive.clone(), f.member.clone())) {
            Some(&kept) => {
                if let Some(h) = f.history_id {
                    instead.insert(h, kept);
                }
            }
            None => {
                seen.insert((f.archive.clone(), f.member.clone()), f.id);
                out.push(f);
            }
        }
    }
    (out, instead)
}

/// The files that belong to a favorite, also where another entry's row stands for it.
fn favorite_files(files: &[ArchivedFile], instead: &HashMap<i64, i64>, favorites: &HashSet<i64>) -> HashSet<i64> {
    let own = files.iter().filter(|f| f.history_id.is_some_and(|h| favorites.contains(&h))).map(|f| f.id);
    own.chain(instead.iter().filter(|(h, _)| favorites.contains(h)).map(|(_, id)| *id)).collect()
}

pub fn open(cx: &mut App) {
    if let Some(h) = cx.try_global::<ArchiveHandle>().and_then(|g| g.0) {
        let ok = h
            .update(cx, |w, window, cx| {
                w.reload(cx);
                crate::ui::window::raise(window);
            })
            .is_ok();
        if ok {
            return;
        }
    }
    let bounds = crate::ui::window::centered_bounds(1100.0, 720.0, (120.0, 120.0), cx);
    let opts = crate::ui::window::app_window_options(window_title(), bounds, (760.0, 460.0));
    match crate::ui::window::open(cx, opts, move |window, cx| {
        cx.new(|cx| {
            let search = cx.new(|cx| EditableTextState::new(StringStorage::default(), cx));
            let password = cx.new(|cx| EditableTextState::new(StringStorage::default(), cx));
            let subs = vec![cx.subscribe(&search, |w: &mut ArchiveWindow, _, _: &TextChanged, cx| w.reload(cx)), cx.on_release(|_, cx| clean_up(cx))];
            let focus = cx.focus_handle();
            focus.focus(window, cx);
            let mut w = ArchiveWindow {
                images: crate::ui::bounded_images::BoundedImageCache::new(crate::ui::bounded_images::WINDOW_BUDGET, cx),
                files: vec![],
                archives: vec![],
                thumbs: HashMap::new(),
                filter: None,
                kind: None,
                favorites: HashSet::new(),
                favorites_only: false,
                view: View::List,
                grid_limit: GRID_PAGE,
                selected: None,
                error: None,
                notice: None,
                busy: None,
                asking: None,
                passwords: HashMap::new(),
                key_files: HashMap::new(),
                open_after_load: None,
                previews: HashMap::new(),
                viewing: None,
                clicks: Default::default(),
                panel_hidden: false,
                player: None,
                thumbs_running: false,
                thumbs_tried: HashSet::new(),
                thumbs_locked: HashMap::new(),
                unlocks: 0,
                generation: 0,
                menu: MenuState::new(),
                list_scroll: gpui::UniformListScrollHandle::new(),
                grid_scroll: gpui::ScrollHandle::new(),
                search,
                password,
                focus,
                _subs: subs,
            };
            w.reload(cx);
            w
        })
    }) {
        Ok(h) => cx.set_global(ArchiveHandle(Some(h))),
        Err(e) => log::error!("cannot open the archive window: {e:#}"),
    }
}

/// Files opened in other programs, which may still need them: they stay until Captare quits.
static OPENED: std::sync::Mutex<BTreeSet<i64>> = std::sync::Mutex::new(BTreeSet::new());

/// The window was closed: don't leave decrypted files behind.
fn clean_up(cx: &mut App) {
    cx.spawn(async move |cx| {
        // The player lets go of its file first.
        cx.background_executor().timer(std::time::Duration::from_secs(1)).await;
        let open_again = cx.update(|cx| cx.try_global::<ArchiveHandle>().and_then(|g| g.0).is_some_and(|h| h.update(cx, |_, _, _| ()).is_ok()));
        if !open_again {
            let opened = OPENED.lock().unwrap_or_else(|e| e.into_inner()).iter().copied().collect();
            cx.background_spawn(async move { crate::archiving::clean_viewed(&opened) }).await;
        }
    })
    .detach();
}

/// Let the thumbnails that failed because `archive` (`None`: any) was locked be tried again.
fn try_again(tried: &mut HashSet<i64>, locked: &mut HashMap<i64, PathBuf>, archive: Option<&Path>) {
    locked.retain(|id, a| {
        let again = archive.is_none_or(|x| x == a);
        if again {
            tried.remove(id);
        }
        !again
    });
}

impl ArchiveWindow {
    fn unlocked(&mut self, archive: Option<&Path>) {
        self.unlocks += 1;
        try_again(&mut self.thumbs_tried, &mut self.thumbs_locked, archive);
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        self.generation += 1;
        let generation = self.generation;
        let search = self.search.read(cx).as_str().trim().to_string();
        let hist = AppState::get(cx).history.clone();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_spawn(async move {
                    let h = hist.lock().map_err(|_| anyhow::anyhow!("the history database is unavailable"))?;
                    let all = h.archived_files(None)?;
                    let files = if search.is_empty() { all.clone() } else { h.archived_files(Some(&search))? };
                    let favorites = h.query(&HistoryQuery { favorites_only: true, limit: u32::MAX, ..Default::default() })?;
                    // The hashes recorded when the archives on this computer were made.
                    let local: HashSet<&PathBuf> = all.iter().filter(|f| f.remote.is_none()).map(|f| &f.archive).collect();
                    let records: HashMap<PathBuf, captare_core::integrity::Record> =
                        local.into_iter().filter_map(|p| Some((p.clone(), h.hash_record(p).ok().flatten()?))).collect();
                    drop(h);
                    set_archived_ids(&all);
                    let (all, _) = one_per_file(all);
                    let (files, instead) = one_per_file(files);
                    let favorites = favorite_files(&files, &instead, &favorites.iter().map(|e| e.id).collect());
                    let mut by: Vec<ArchiveInfo> = Vec::new();
                    let mut index: HashMap<PathBuf, usize> = HashMap::new();
                    for f in &all {
                        let i = *index.entry(f.archive.clone()).or_insert_with(|| {
                            let exists = reachable(f);
                            let state = (exists && f.remote.is_none())
                                .then(|| crate::ui::main_window::FileState::of(EntryKind::File, Some(&f.archive), false, records.get(&f.archive)))
                                .flatten();
                            by.push(ArchiveInfo { path: f.archive.clone(), files: 0, bytes: 0, exists, remote: f.remote.clone(), state });
                            by.len() - 1
                        });
                        by[i].files += 1;
                        by[i].bytes += f.size;
                    }
                    by.sort_by_key(|a| std::cmp::Reverse(archive_label(&a.path)));
                    let made = thumbs_dir();
                    let thumbs: HashMap<i64, PathBuf> = files
                        .iter()
                        .filter_map(|f| {
                            let own = made.join(format!("{}.png", f.id));
                            let from_history = f.history_id.map(crate::headless::thumbnail_path).filter(|p| p.is_file());
                            from_history.or_else(|| own.is_file().then_some(own)).map(|p| (f.id, p))
                        })
                        .collect();
                    anyhow::Ok((files, by, thumbs, instead, favorites))
                })
                .await;
            let _ = this.update(cx, |w, cx| {
                if w.generation != generation {
                    return;
                }
                match res {
                    Ok((files, archives, thumbs, instead, favorites)) => {
                        w.error = None;
                        w.favorites = favorites;
                        w.files = files;
                        w.archives = archives;
                        w.thumbs = thumbs;
                        if w.filter.as_ref().is_some_and(|f| !w.archives.iter().any(|a| &a.path == f)) {
                            w.filter = None;
                        }
                        if let Some(hid) = w.open_after_load.take()
                            && let Some(id) = instead.get(&hid).copied().or_else(|| w.files.iter().find(|f| f.history_id == Some(hid)).map(|f| f.id))
                        {
                            w.selected = Some(id);
                            w.view_file(id, cx);
                        }
                    }
                    Err(e) => {
                        crate::trail::error("cannot list the archives", &e);
                        w.error = Some(format!("{e:#}"))
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn shown(&self) -> Vec<&ArchivedFile> {
        self.files
            .iter()
            .filter(|f| self.filter.as_ref().is_none_or(|a| &f.archive == a))
            .filter(|f| self.kind.is_none_or(|k| f.kind == k))
            .filter(|f| !self.favorites_only || self.favorites.contains(&f.id))
            .collect()
    }

    /// The mark beside a file whose archive is missing, changed or damaged (its tooltip says
    /// which).
    fn archive_alert(&self, archive: &Path, size: f32, t: &Theme) -> Option<gpui::AnyElement> {
        use crate::ui::main_window::FileState;
        let a = self.archives.iter().find(|a| a.path == archive)?;
        let state = a.state.or((!a.exists && a.remote.is_none()).then_some(FileState::Missing))?;
        Some(
            div()
                .id(ElementId::Name(format!("arch-alert-{}", archive.display()).into()))
                .flex_none()
                .child(icon("alert", t.warning, size))
                .tooltip(text_tooltip(state.tip()))
                .into_any_element(),
        )
    }

    fn file(&self, id: i64) -> Option<&ArchivedFile> {
        self.files.iter().find(|f| f.id == id)
    }

    fn unlock_for(&self, archive: &Path, cx: &App) -> Unlock {
        let cfg = &AppState::config(cx).archive;
        let password = self
            .passwords
            .get(archive)
            .cloned()
            .or_else(|| AppState::get(cx).secrets.get(crate::archiving::PASSWORD_KEY).filter(|p| !p.is_empty()).map(|p| SecretString::from(p.to_string())));
        let key_file = self.key_files.get(archive).cloned().or_else(|| cfg.key_file.clone());
        Unlock { password, key_file }
    }

    /// Take a file (or a whole archive) out, then show, open or save it.
    fn run(&mut self, job: Job, cx: &mut Context<Self>) {
        let (archive_path, file) = match &job {
            Job::Open(id) | Job::Preview(id) | Job::SaveTo(id, _) => match self.file(*id).cloned() {
                Some(f) => (f.archive.clone(), Some(f)),
                None => return,
            },
            Job::ExtractAll(a, _) => (a.clone(), None),
        };
        if matches!(job, Job::Open(_))
            && let Some(f) = &file
            && !crate::history_sources::is_safe_to_open(Path::new(&f.member))
        {
            self.notice = Some((tr("This file type cannot be opened directly from an archive or backup.").to_string(), true));
            cx.notify();
            return;
        }
        let remote = match &file {
            Some(f) => f.remote.clone(),
            None => self.archives.iter().find(|a| a.path == archive_path).and_then(|a| a.remote.clone()),
        };
        let env = remote_env(cx);
        if let Job::Preview(id) = job {
            self.previews.insert(id, Preview::Loading);
        } else {
            if self.busy.is_some() {
                return;
            }
            self.busy = Some(match &file {
                Some(f) => trf!("Taking {name} out of the archive…", name = f.file_name()),
                None => trf!("Extracting {name}…", name = archive_label(&archive_path)),
            });
            self.notice = None;
        }
        let unlock = self.unlock_for(&archive_path, cx);
        cx.notify();
        cx.spawn(async move |this, cx| {
            let job2 = job.clone();
            let archive2 = archive_path.clone();
            let at = std::time::Instant::now();
            let what = match (&job, &file) {
                (Job::Preview(_), Some(f)) => format!("previewing {}", f.file_name()),
                (Job::Open(_), Some(f)) => format!("opening {}", f.file_name()),
                (_, Some(f)) => format!("saving {}", f.file_name()),
                (_, None) => "extracting everything".to_string(),
            };
            let what = format!("{what} from the archive {}", archive_path.display());
            let res = cx.background_spawn(async move { do_job(&job2, file.as_ref(), &archive2, remote.as_ref(), &env, &unlock) }).await;
            match &res {
                Ok(Done::Saved(p)) => log::info!("{what}: saved {} in {} ms", p.display(), crate::trail::ms(at)),
                Ok(Done::Extracted(p, n)) => log::info!("{what}: {n} files to {} in {} ms", p.display(), crate::trail::ms(at)),
                Ok(_) => log::debug!("{what}: done in {} ms", crate::trail::ms(at)),
                Err(_) => {}
            }
            let _ = this.update(cx, |w, cx| {
                if !matches!(job, Job::Preview(_)) {
                    w.busy = None;
                }
                match res {
                    Ok(Done::Opened(path)) => {
                        if !crate::history_sources::is_safe_to_open(&path) {
                            w.notice = Some((tr("This file type cannot be opened directly from an archive or backup.").to_string(), true));
                        } else {
                            AppState::get(cx).commands.send(Command::OpenPath { path });
                        }
                    }
                    Ok(Done::Previewed(p, thumb)) => {
                        // Unlocked: an earlier "wrong password" no longer applies.
                        if w.notice.as_ref().is_some_and(|n| n.1) {
                            w.notice = None;
                        }
                        if let Job::Preview(id) = job {
                            w.previews.insert(id, p);
                            if let Some(t) = thumb {
                                w.thumbs.entry(id).or_insert(t);
                            }
                        }
                    }
                    Ok(Done::Saved(path)) => w.notice = Some((trf!("Saved {path}", path = path.display().to_string()), false)),
                    Ok(Done::Extracted(folder, count)) => {
                        w.notice = Some((trn!("Extracted {n} file to {path}", "Extracted {n} files to {path}", count, path = folder.display()), false));
                        AppState::get(cx).commands.send(Command::OpenPath { path: folder });
                    }
                    Err(e) => {
                        let msg = format!("{e:#}");
                        if let Job::Preview(id) = job {
                            w.previews.insert(id, Preview::Failed(msg.clone()));
                        }
                        match archive::locked_out(&e) {
                            Some(l) => {
                                let wrong = w.passwords.remove(&archive_path).is_some() || msg.contains(archive::WRONG_PASSWORD);
                                let refused = wrong || l == Locked::Key && AppState::config(cx).archive.key_file.is_some();
                                log::log!(if refused { log::Level::Error } else { log::Level::Info }, "{what}: locked, asking for the {}: {msg}", if l == Locked::Key { "key" } else { "password" });
                                if refused {
                                    w.notice = Some((msg, true));
                                }
                                w.asking = Some((archive_path, l, job));
                            }
                            None => {
                                log::error!("{what}: {msg}");
                                w.notice = Some((msg, true))
                            }
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Show a file inside the window (making its preview first if needed).
    fn view_file(&mut self, id: i64, cx: &mut Context<Self>) {
        self.menu.close();
        self.selected = Some(id);
        self.viewing = Some(id);
        self.ensure_preview(id, cx);
        cx.notify();
    }

    fn ensure_preview(&mut self, id: i64, cx: &mut Context<Self>) {
        if !matches!(self.previews.get(&id), None | Some(Preview::Failed(_))) {
            return;
        }
        if self.file(id).is_some_and(reachable) {
            self.run(Job::Preview(id), cx);
        }
    }

    /// Step to the previous or next shown file in the full-size view.
    fn step(&mut self, by: isize, cx: &mut Context<Self>) {
        let ids: Vec<i64> = self.shown().iter().map(|f| f.id).collect();
        let Some(cur) = self.viewing.or(self.selected) else { return };
        let Some(i) = ids.iter().position(|x| *x == cur) else { return };
        let j = (i as isize + by).clamp(0, ids.len() as isize - 1) as usize;
        if j != i {
            self.view_file(ids[j], cx);
        }
    }

    fn on_key(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if ev.keystroke.key == "escape" {
            let in_search = self.search.read(cx).focus_handle(cx).is_focused(window);
            if in_search && crate::ui::widgets::clear_on_escape(&self.search, ev, cx) {
                return;
            }
            if self.asking.is_some() {
                self.password.update(cx, |s, cx| s.emplace("", cx));
                self.asking = None;
            } else if self.menu.is_open() {
                self.menu.close();
            } else if self.viewing.is_some() {
                self.viewing = None;
            }
            // The password box is gone, or the search box is left: keys are the window's again.
            self.focus.focus(window, cx);
            cx.notify();
            return;
        }
        // Keys typed into the password box are not commands.
        if self.asking.is_some() && !matches!(ev.keystroke.key.as_str(), "escape") {
            return;
        }
        // Nor are those typed into the search box.
        if ev.keystroke.key != "escape" && self.search.read(cx).focus_handle(cx).is_focused(window) {
            return;
        }
        match ev.keystroke.key.as_str() {
            k if self.viewing.is_some() && self.player.clone().is_some_and(|p| p.update(cx, |p, cx| p.key(k, cx))) => {}
            "left" | "up" if self.viewing.is_some() => self.step(-1, cx),
            "right" | "down" if self.viewing.is_some() => self.step(1, cx),
            "enter" | "space" if self.viewing.is_none() => {
                if let Some(id) = self.selected {
                    self.view_file(id, cx);
                }
            }
            _ => return,
        }
        cx.notify();
    }

    /// Make thumbnails for the grid's files that have none, a few at a time.
    fn fill_thumbs(&mut self, cx: &mut Context<Self>) {
        if self.thumbs_running {
            return;
        }
        // Archives on destinations aren't downloaded only for thumbnails: theirs come when a
        // file is viewed.
        let batch: Vec<(ArchivedFile, Unlock)> = self
            .shown()
            .into_iter()
            .take(self.grid_limit)
            .filter(|f| f.remote.is_none() && matches!(f.kind, EntryKind::Image | EntryKind::Video) && !self.thumbs.contains_key(&f.id) && !self.thumbs_tried.contains(&f.id))
            .take(32)
            .cloned()
            .collect::<Vec<_>>()
            .into_iter()
            .map(|f| {
                let u = self.unlock_for(&f.archive, cx);
                (f, u)
            })
            .collect();
        if batch.is_empty() {
            return;
        }
        self.thumbs_running = true;
        self.thumbs_tried.extend(batch.iter().map(|(f, _)| f.id));
        let unlocks = self.unlocks;
        cx.spawn(async move |this, cx| {
            let (made, locked) = cx
                .background_spawn(async move {
                    let (mut made, mut locked) = (Vec::new(), Vec::new());
                    // Each archive is read once for all of its files in the batch.
                    let mut by_archive: BTreeMap<PathBuf, (Unlock, Vec<ArchivedFile>)> = BTreeMap::new();
                    for (f, u) in batch.into_iter().filter(|(f, _)| reachable(f)) {
                        by_archive.entry(f.archive.clone()).or_insert_with(|| (u, Vec::new())).1.push(f);
                    }
                    for (archive_path, (u, files)) in by_archive {
                        match extract_batch(&archive_path, &files, &u) {
                            Ok(out) => {
                                for f in &files {
                                    match out.get(&f.id) {
                                        Some(file) => made.extend(make_thumb(f, file).map(|t| (f.id, t))),
                                        None => log::debug!("no thumbnail for the archived {}: it isn't in {}", f.file_name(), archive_path.display()),
                                    }
                                }
                            }
                            // Locked archives without their password or key are skipped quietly.
                            Err(e) => {
                                log::debug!("no thumbnails from {}: {e:#}", archive_path.display());
                                if archive::locked_out(&e).is_some() {
                                    locked.extend(files.into_iter().map(|f| (f.id, f.archive)));
                                }
                            }
                        }
                    }
                    (made, locked)
                })
                .await;
            let _ = this.update(cx, |w, cx| {
                w.thumbs_running = false;
                w.thumbs.extend(made);
                w.thumbs_locked.extend(locked);
                if w.unlocks != unlocks {
                    // A password or key was given meanwhile.
                    try_again(&mut w.thumbs_tried, &mut w.thumbs_locked, None);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn extract_all_to(&mut self, archive: PathBuf, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let r = cx.background_spawn(async move { crate::ui::dialogs::open_file_dialog(tr("Extract To"), false, true, &[]) }).await;
            let _ = this.update(cx, |w, cx| match r {
                Ok(dirs) => {
                    if let Some(dir) = dirs.into_iter().next() {
                        w.run(Job::ExtractAll(archive, dir), cx);
                    }
                }
                Err(e) => {
                    crate::trail::error("file dialog failed", &e);
                    w.notice = Some((format!("{e:#}"), true));
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn save_to(&mut self, id: i64, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let r = cx.background_spawn(async move { crate::ui::dialogs::open_file_dialog(tr("Save To"), false, true, &[]) }).await;
            let _ = this.update(cx, |w, cx| match r {
                Ok(dirs) => {
                    if let Some(dir) = dirs.into_iter().next() {
                        w.run(Job::SaveTo(id, dir), cx);
                    }
                }
                Err(e) => {
                    crate::trail::error("file dialog failed", &e);
                    w.notice = Some((format!("{e:#}"), true));
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn choose_key(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let r = cx.background_spawn(async move { crate::ui::dialogs::open_file_dialog(tr("Choose Your Private Key File"), false, false, &[]) }).await;
            let _ = this.update(cx, |w, cx| {
                match r.map(|f| f.into_iter().next()) {
                    Ok(Some(file)) => {
                        if let Some((archive, _, job)) = w.asking.take() {
                            w.key_files.insert(archive.clone(), file);
                            w.unlocked(Some(&archive));
                            w.run(job, cx);
                        }
                    }
                    Ok(None) => {}
                    Err(e) => {
                        crate::trail::error("file dialog failed", &e);
                        w.notice = Some((format!("{e:#}"), true));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn submit_password(&mut self, cx: &mut Context<Self>) {
        let pw = self.password.read(cx).as_str().to_string();
        if pw.is_empty() {
            return;
        }
        self.password.update(cx, |s, cx| s.emplace("", cx));
        if let Some((archive, _, job)) = self.asking.take() {
            self.unlocked(Some(&archive));
            self.passwords.insert(archive, SecretString::from(pw));
            self.run(job, cx);
        }
    }

    fn forget(&mut self, archive: PathBuf, cx: &mut Context<Self>) {
        let hist = AppState::get(cx).history.clone();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_spawn(async move {
                    hist.lock().map_err(|_| anyhow::anyhow!("the history database is unavailable"))?.forget_archive(&archive)?;
                    anyhow::Ok(())
                })
                .await;
            let _ = this.update(cx, |aw, cx| {
                if let Err(e) = res {
                    crate::trail::error("cannot take the archive off the list", &e);
                    aw.notice = Some((format!("{e:#}"), true));
                }
                aw.reload(cx);
            });
        })
        .detach();
    }

    fn menu_items(&self, key: &MenuKey, cx: &mut Context<Self>) -> Vec<MenuItem> {
        let ent = cx.entity();
        match key {
            MenuKey::File(id) => {
                let id = *id;
                let Some(f) = self.file(id).cloned() else { return vec![] };
                let (e0, e1, e2) = (ent.clone(), ent.clone(), ent.clone());
                let archive = f.archive.clone();
                let member = f.member.clone();
                vec![
                    MenuItem::action(tr("View"), move |_, cx| e0.update(cx, |w, cx| w.view_file(id, cx))).icon("zoom-in"),
                    MenuItem::action(tr("Open With Default App"), move |_, cx| e1.update(cx, |w, cx| w.run(Job::Open(id), cx))).icon("open"),
                    MenuItem::action(tr("Save To…"), move |_, cx| e2.update(cx, |w, cx| w.save_to(id, cx))).icon("save"),
                    MenuItem::Separator,
                ]
                .into_iter()
                .chain(f.remote.is_none().then(|| MenuItem::action(tr("Show Archive in Folder"), move |_, cx| AppState::get(cx).commands.send(Command::RevealPath { path: archive.clone() })).icon("folder")))
                .chain([MenuItem::action(tr("Copy Name"), move |_, cx| AppState::get(cx).commands.send(Command::CopyText { text: member.clone() })).icon("copy")])
                .collect()
            }
            MenuKey::Archive(path) => {
                let info = self.archives.iter().find(|a| &a.path == path);
                let exists = info.is_some_and(|a| a.exists);
                let is_remote = info.is_some_and(|a| a.remote.is_some());
                let (p1, p2, p3) = (path.clone(), path.clone(), path.clone());
                let (e1, e2) = (ent.clone(), ent.clone());
                let mut items = Vec::new();
                if exists {
                    items.push(MenuItem::action(tr("Extract All To…"), move |_, cx| e1.update(cx, |w, cx| w.extract_all_to(p1.clone(), cx))).icon("save"));
                    if !is_remote {
                        items.push(MenuItem::action(tr("Show in Folder"), move |_, cx| AppState::get(cx).commands.send(Command::RevealPath { path: p2.clone() })).icon("folder"));
                    }
                }
                if !exists || is_remote {
                    items.push(MenuItem::action(tr("Forget This Archive"), move |_, cx| e2.update(cx, |w, cx| w.forget(p3.clone(), cx))).icon("trash"));
                }
                items
            }
        }
    }
}

/// Folder of thumbnails made for archived files that History has none for.
fn thumbs_dir() -> PathBuf {
    crate::archiving::scratch_dir().join("thumbs")
}

/// Whether a file's archive can be reached (on this computer, or on a destination).
fn reachable(f: &ArchivedFile) -> bool {
    f.remote.is_some() || f.archive.exists()
}

fn remote_env(cx: &App) -> crate::archiving_remote::Env {
    let st = AppState::get(cx);
    crate::archiving_remote::Env { registry: st.registry.clone(), config: st.config.clone(), secrets: st.secrets.clone() }
}

/// A file taken out of its archive into a private folder of its own, once per session.
fn extract_cached(f: &ArchivedFile, env: &crate::archiving_remote::Env, unlock: &Unlock) -> anyhow::Result<PathBuf> {
    let scratch = crate::archiving::scratch_dir();
    once(&scratch.join("open").join(f.id.to_string()), |d| {
        let archive = crate::archiving_remote::local_copy(&f.archive, f.remote.as_ref(), env)?;
        archive::extract(&archive, &f.member, unlock, &scratch, d)
    })
}

/// Files of one archive on this computer taken out as [`extract_cached`] does, in one pass
/// over the archive. Returns the files by id.
fn extract_batch(archive_path: &Path, files: &[ArchivedFile], unlock: &Unlock) -> anyhow::Result<HashMap<i64, PathBuf>> {
    let scratch = crate::archiving::scratch_dir();
    let mut out = HashMap::new();
    let mut need: HashMap<String, PathBuf> = HashMap::new();
    let mut ids: HashMap<String, i64> = HashMap::new();
    // Held until the files are out, as `once` holds one.
    let locks: Vec<_> = files.iter().map(|f| archive::making(&scratch.join("open").join(f.id.to_string()))).collect();
    let _held: Vec<_> = locks.iter().map(|l| l.lock().unwrap_or_else(|e| e.into_inner())).collect();
    for f in files {
        let d = scratch.join("open").join(f.id.to_string());
        captare_core::fsutil::ensure_private_dir(&d)?;
        if let Some(existing) = std::fs::read_dir(&d)?.flatten().map(|e| e.path()).find(|p| p.is_file()) {
            out.insert(f.id, existing);
        } else if !need.contains_key(&f.member) {
            need.insert(f.member.clone(), d);
            ids.insert(f.member.clone(), f.id);
        }
    }
    for (member, path) in archive::extract_each(archive_path, &need, unlock, &scratch)? {
        if let Some(&id) = ids.get(&member) {
            out.insert(id, path);
        }
    }
    Ok(out)
}

/// The file in folder `d`, put there by `take_out` if there is none. A second job for the same
/// file waits until it is complete.
fn once(d: &Path, take_out: impl FnOnce(&Path) -> anyhow::Result<PathBuf>) -> anyhow::Result<PathBuf> {
    let one = archive::making(d);
    let _one = one.lock().unwrap_or_else(|e| e.into_inner());
    captare_core::fsutil::ensure_private_dir(d)?;
    if let Some(existing) = std::fs::read_dir(d)?.flatten().map(|e| e.path()).find(|p| p.is_file()) {
        return Ok(existing);
    }
    take_out(d)
}

/// A small picture of an image or video (saved with the other made thumbnails).
fn make_thumb(f: &ArchivedFile, file: &Path) -> Option<PathBuf> {
    let pic = match f.kind {
        // Weighs colours by their alpha: no dark edge around a freehand or ellipse capture.
        EntryKind::Image => captare_image::encode::thumbnail(&image::open(file).ok()?.to_rgba8(), 360, 360),
        EntryKind::Video => {
            let frame = crate::headless::video_frame(file)?;
            image::DynamicImage::ImageRgba8(frame).thumbnail(360, 360).to_rgba8()
        }
        _ => return None,
    };
    let dir = thumbs_dir();
    captare_core::fsutil::ensure_private_dir(&dir).ok()?;
    let out = dir.join(format!("{}.png", f.id));
    pic.save(&out).ok()?;
    Some(out)
}

fn do_job(job: &Job, file: Option<&ArchivedFile>, archive: &Path, remote: Option<&RemoteArchive>, env: &crate::archiving_remote::Env, unlock: &Unlock) -> anyhow::Result<Done> {
    let scratch = crate::archiving::scratch_dir();
    let f = || file.ok_or_else(|| anyhow::anyhow!("the file is gone from the list"));
    Ok(match job {
        Job::Open(id) => {
            OPENED.lock().unwrap_or_else(|e| e.into_inner()).insert(*id);
            Done::Opened(extract_cached(f()?, env, unlock)?)
        }
        Job::Preview(_) => {
            let f = f()?;
            let path = extract_cached(f, env, unlock)?;
            match f.kind {
                EntryKind::Image => {
                    let thumb = make_thumb(f, &path);
                    Done::Previewed(Preview::Image(path), thumb)
                }
                EntryKind::Video => match make_thumb(f, &path) {
                    // The frame at full width for the big view; the thumbnail is from it.
                    Some(t) => match crate::headless::video_frame(&path) {
                        Some(frame) => {
                            let big = thumbs_dir().join(format!("{}-frame.png", f.id));
                            frame.save(&big)?;
                            Done::Previewed(Preview::Video(path, Some(big)), Some(t))
                        }
                        None => Done::Previewed(Preview::Video(path, Some(t.clone())), Some(t)),
                    },
                    None => Done::Previewed(Preview::Video(path, None), None),
                },
                EntryKind::Text => {
                    let mut buf = Vec::new();
                    use std::io::Read as _;
                    std::fs::File::open(&path)?.take(TEXT_LIMIT as u64).read_to_end(&mut buf)?;
                    Done::Previewed(Preview::Text(String::from_utf8_lossy(&buf).into_owned()), None)
                }
                _ => Done::Previewed(Preview::Nothing, None),
            }
        }
        Job::SaveTo(_, dir) => {
            let f = f()?;
            let local = crate::archiving_remote::local_copy(&f.archive, f.remote.as_ref(), env)?;
            Done::Saved(archive::extract(&local, &f.member, unlock, &scratch, dir)?)
        }
        Job::ExtractAll(_, dir) => {
            let local = crate::archiving_remote::local_copy(archive, remote, env)?;
            let (folder, n) = archive::extract_all(&local, unlock, &scratch, dir)?;
            Done::Extracted(folder, n)
        }
    })
}

/// An archive's name for display, with its destination when it is kept on one.
fn label_of(p: &Path, remote: Option<&RemoteArchive>, cx: &App) -> String {
    match remote {
        Some(r) => {
            let dest = AppState::get(cx).registry.get(&r.dest).map(|u| u.name()).unwrap_or_else(|| r.dest.clone());
            format!("{} ({dest})", archive_label(p))
        }
        None => archive_label(p),
    }
}

/// An archive's name for display: `2026-11.7z` under its folder.
fn archive_label(p: &Path) -> String {
    let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    match p.parent().and_then(|d| d.file_name()) {
        Some(parent) => format!("{} / {name}", parent.to_string_lossy()),
        None => name,
    }
}

fn kind_icon(k: EntryKind) -> &'static str {
    match k {
        EntryKind::Image => "image",
        EntryKind::Video => "video",
        EntryKind::Text => "text",
        EntryKind::Url => "link",
        EntryKind::File => "file",
    }
}

impl Render for ArchiveWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = Theme::get(cx).clone();
        self.sync_player(cx);
        let width = f32::from(window.viewport_size().width);
        let selected = self.selected.and_then(|id| self.file(id).cloned());
        let shown = self.shown().len();
        let body = if self.files.is_empty() && self.error.is_none() {
            self.empty(&t, cx).into_any_element()
        } else if shown == 0 && self.favorites_only {
            div().size_full().flex().items_center().justify_center().child(muted(tr("No entries match the search or filter."), &t)).into_any_element()
        } else if self.view == View::List {
            self.list(&t, width, cx)
        } else {
            self.grid(&t, cx)
        };
        if self.view == View::Grid {
            self.fill_thumbs(cx);
        }
        let viewer = self.viewing.and_then(|id| self.file(id).cloned()).map(|f| self.full_view(&f, &t, cx));
        let menu_items = self.menu.open.clone().map(|k| self.menu_items(&k, cx));
        let ent = cx.entity();
        let menu_el = menu_items.map(|items| menu::render(&items, &self.menu, 0.0, window, &ent, |w: &mut ArchiveWindow| &mut w.menu, &t)).unwrap_or_default();
        let root = div()
            .image_cache(self.images.clone())
            .id("archive-window")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|w, ev: &KeyDownEvent, window, cx| w.on_key(ev, window, cx)))
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(t.bg)
            .text_color(t.text)
            .theme_font(&t)
            .text_size(px(t.font_size))
            .child(
                // Below the title bar (the frame pads the root): the full view covers this.
                div()
                    .relative()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .child(self.toolbar(&t, shown, cx))
                    .children(self.banner(&t, cx))
                    .child(
                        div()
                            .flex()
                            .flex_1()
                            .min_h_0()
                            .when(width >= 820.0 && !self.archives.is_empty(), |d| d.child(self.sidebar(&t, cx)))
                            .child(div().flex_1().min_w_0().h_full().child(body))
                            .when(width >= 700.0 && !self.files.is_empty() && !self.panel_hidden, |d| {
                                d.child(match &selected {
                                    Some(f) => self.preview(f, &t, cx),
                                    None => self.no_preview(&t),
                                })
                            }),
                    )
                    .children(viewer),
            )
            .children(menu_el);
        crate::ui::csd::frame(root, window, cx)
    }
}

impl ArchiveWindow {
    fn toolbar(&self, t: &Theme, shown: usize, cx: &mut Context<Self>) -> gpui::AnyElement {
        let ent = cx.entity();
        let search = search_input("archive-search-field", &self.search, tr("Search file and archive names"), cx);
        // Text files (shown in the window too) have a choice of their own, as in History.
        let kinds: [(Option<EntryKind>, &'static str); 5] =
            [(None, tr("All")), (Some(EntryKind::Image), tr("Images")), (Some(EntryKind::Video), tr("Videos")), (Some(EntryKind::File), tr("Files")), (Some(EntryKind::Text), tr("Text"))];
        let running = crate::archiving::is_running();
        div()
            .flex()
            .flex_col()
            .gap_2()
            .px_4()
            .py_3()
            .border_b_1()
            .border_color(t.border)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().flex_1().min_w_0().child(search))
                    .child(search_help("archive-search-help", self.search.read(cx).as_str(), t))
                    .child(
                        icon_text_button("arch-now", "archive", if running { tr("Archiving…") } else { tr("Archive Now") }, ButtonKind::Normal, t).when(!running, |b| {
                            b.on_click(cx.listener(|w, _, _, cx| {
                                crate::archiving::run(true, cx);
                                w.notice = Some((tr("Archiving files older than the set age…").to_string(), false));
                                cx.notify();
                            }))
                        }),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(segmented(
                        "arch-kind",
                        &kinds,
                        &self.kind,
                        {
                            let ent = ent.clone();
                            move |k, cx| {
                                ent.update(cx, |w, cx| {
                                    w.kind = k;
                                    cx.notify();
                                })
                            }
                        },
                        t,
                    ))
                    .child(tool_button("star", tr("Favorites Only"), self.favorites_only, t).on_click(cx.listener(|w, _, _, cx| {
                        w.favorites_only = !w.favorites_only;
                        w.grid_limit = GRID_PAGE;
                        // They may have changed in Home or History since.
                        w.reload(cx);
                        cx.notify();
                    })))
                    .child(segmented(
                        "arch-view",
                        &[(View::List, tr("List")), (View::Grid, tr("Grid"))],
                        &self.view,
                        move |v, cx| {
                            ent.update(cx, |w, cx| {
                                w.view = v;
                                w.grid_limit = GRID_PAGE;
                                cx.notify();
                            })
                        },
                        t,
                    ))
                    .child(div().flex_1())
                    .child(muted(trn!("{n} file", "{n} files", shown), t).text_xs()),
            )
            .into_any_element()
    }

    fn banner(&self, t: &Theme, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        let bar = |color: gpui::Rgba| div().flex().flex_none().items_center().gap_2().px_4().py_2().bg(with_alpha(color, 0.12)).border_b_1().border_color(with_alpha(color, 0.5));
        if let Some((archive, locked, _)) = &self.asking {
            let name = archive.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let cancel = icon_button("close", tr("Cancel"), t).size(px(22.0)).on_click(cx.listener(|w, _, _, cx| {
                w.password.update(cx, |s, cx| s.emplace("", cx));
                w.asking = None;
                cx.notify();
            }));
            return Some(match locked {
                Locked::Password => bar(t.accent)
                    .child(icon("lock", t.text_muted, 14.0))
                    .child(div().flex_1().min_w_0().text_sm().child(soft_wrap(&trf!("{name} is locked with a password", name = name))))
                    .child(
                        div()
                            .relative()
                            .w(px(240.0))
                            .flex_none()
                            .on_key_down(cx.listener(|w, ev: &gpui::KeyDownEvent, _, cx| {
                                if ev.keystroke.key == "enter" {
                                    cx.stop_propagation();
                                    w.submit_password(cx);
                                }
                            }))
                            .child(
                                text_input("archive-password")
                                    .state(self.password.downgrade())
                                    .placeholder(tr("Password"))
                                    .placeholder_color(t.text_muted)
                                    .caret_color(hsla(t.accent))
                                    .w_full()
                                    .whitespace_nowrap()
                                    .overflow_x_scroll()
                                    .px_2()
                                    .py(px(4.0))
                                    .rounded(px(t.radius))
                                    .border_1()
                                    .border_color(t.border)
                                    .bg(t.surface)
                                    .text_sm()
                                    // The typed text stays hidden: dots are drawn over it.
                                    .text_color(gpui::transparent_black()),
                            )
                            .child(
                                div()
                                    .absolute()
                                    .top_0()
                                    .bottom_0()
                                    .left(px(9.0))
                                    .right(px(9.0))
                                    .overflow_hidden()
                                    .flex()
                                    .items_center()
                                    .text_sm()
                                    .text_color(t.text)
                                    .child("•".repeat(self.password.read(cx).as_str().chars().count().min(40))),
                            ),
                    )
                    .child(button("arch-unlock", tr("Unlock"), ButtonKind::Primary, t).on_click(cx.listener(|w, _, _, cx| w.submit_password(cx))))
                    .children(self.notice.as_ref().filter(|n| n.1).map(|n| div().flex_1().min_w_0().text_xs().text_color(t.danger).child(soft_wrap(&n.0))))
                    .child(cancel)
                    .into_any_element(),
                _ => bar(t.accent)
                    .child(icon("lock", t.text_muted, 14.0))
                    .child(div().flex_1().min_w_0().text_sm().child(soft_wrap(&trf!("{name} is locked with a key: choose your private key file", name = name))))
                    .children(self.notice.as_ref().filter(|n| n.1).map(|n| div().flex_1().min_w_0().text_xs().text_color(t.danger).child(soft_wrap(&n.0))))
                    .child(button("arch-key", tr("Choose Key File…"), ButtonKind::Primary, t).on_click(cx.listener(|w, _, _, cx| w.choose_key(cx))))
                    .child(cancel)
                    .into_any_element(),
            });
        }
        if let Some(b) = &self.busy {
            return Some(bar(t.accent).child(div().flex_1().min_w_0().text_sm().child(soft_wrap(b))).into_any_element());
        }
        let (text, error) = self.notice.clone().or_else(|| self.error.clone().map(|e| (e, true)))?;
        Some(
            bar(if error { t.danger } else { t.success })
                .child(div().flex_1().min_w_0().text_sm().child(soft_wrap(&text)))
                .child(icon_button("close", tr("Dismiss"), t).size(px(22.0)).on_click(cx.listener(|w, _, _, cx| {
                    w.notice = None;
                    w.error = None;
                    cx.notify();
                })))
                .into_any_element(),
        )
    }

    fn empty(&self, t: &Theme, cx: &mut Context<Self>) -> gpui::AnyElement {
        let typed = self.search.read(cx).as_str();
        if !typed.trim().is_empty() {
            let msg = search_problem(typed).unwrap_or_else(|| tr("No files match the search.").into());
            return div().size_full().flex().items_center().justify_center().child(muted(msg, t)).into_any_element();
        }
        let days = AppState::config(cx).archive.older_than_days;
        div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_2()
            .child(icon("archive", t.text_muted, 40.0))
            .child(div().text_color(t.text_muted).child(tr("Nothing has been archived yet")))
            .child(muted(trf!("Files older than {days} days (as set in Settings → Archive) are packed here", days = days), t).text_xs())
            .into_any_element()
    }

    fn sidebar(&self, t: &Theme, cx: &mut Context<Self>) -> gpui::AnyElement {
        let row = |id: ElementId, label: String, detail: String, selected: bool, missing: bool, alert: Option<crate::ui::main_window::FileState>| {
            let label = div()
                .flex()
                .items_center()
                .gap_1()
                .min_w_0()
                .children(alert.map(|_| div().flex_none().child(icon("alert", t.warning, 13.0))))
                .child(div().min_w_0().truncate().child(label));
            div()
                .id(id)
                .flex()
                .flex_col()
                .px_3()
                .py_1p5()
                .rounded(px(t.radius))
                .cursor_pointer()
                .when(selected, |d| d.bg(with_alpha(t.accent, 0.15)))
                .hover(|d| d.bg(with_alpha(t.text, 0.06)))
                .child(div().text_sm().truncate().when(missing, |d| d.text_color(t.text_muted)).child(label))
                .child(div().text_xs().text_color(if missing { t.warning } else { t.text_muted }).child(detail))
        };
        let total: usize = self.archives.iter().map(|a| a.files).sum();
        let mut list = div().id("arch-side").flex().flex_col().gap_1().p_2().w(px(250.0)).flex_none().h_full().border_r_1().border_color(t.border).child(
            row("arch-all".into(), tr("All Archives").to_string(), trn!("{n} file", "{n} files", total), self.filter.is_none(), false, None).on_click(cx.listener(|w, _, _, cx| {
                w.filter = None;
                cx.notify();
            })),
        );
        for (i, a) in self.archives.iter().enumerate() {
            let path = a.path.clone();
            let path2 = a.path.clone();
            let detail = if a.exists { format!("{} · {}", trn!("{n} file", "{n} files", a.files), human_size(a.bytes)) } else { tr("Missing: moved or deleted").to_string() };
            let alert = a.state.or((!a.exists && a.remote.is_none()).then_some(crate::ui::main_window::FileState::Missing));
            list = list.child(
                row(ElementId::Name(format!("arch-{i}").into()), label_of(&a.path, a.remote.as_ref(), cx), detail, self.filter.as_ref() == Some(&a.path), !a.exists, alert)
                    .when_some(a.state, |d, s| d.tooltip(text_tooltip(s.tip())))
                    .on_click(cx.listener(move |w, _, _, cx| {
                        w.filter = Some(path.clone());
                        cx.notify();
                    }))
                    .when(!a.exists, |d| d.tooltip(text_tooltip(tr("Right-click to forget this archive"))))
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |w, ev: &MouseDownEvent, _, cx| {
                            w.menu.show(MenuKey::Archive(path2.clone()), Anchor::Point(ev.position));
                            cx.notify();
                        }),
                    ),
            );
        }
        scrolls("arch-side", list).into_any_element()
    }

    fn click(&mut self, id: i64, ev: &gpui::ClickEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.menu.close();
        self.focus.focus(window, cx);
        self.selected = Some(id);
        match self.clicks.classify(id, ev.click_count(), !ev.modifiers().modified(), std::time::Instant::now()) {
            Click::Double => self.run(Job::Open(id), cx),
            Click::Slow => self.panel_hidden = !self.panel_hidden,
            Click::Single => self.ensure_preview(id, cx),
        }
        cx.notify();
    }

    fn right_click(&mut self, id: i64, ev: &MouseDownEvent, cx: &mut Context<Self>) {
        self.selected = Some(id);
        self.menu.show(MenuKey::File(id), Anchor::Point(ev.position));
        cx.notify();
    }

    fn list(&self, t: &Theme, width: f32, cx: &mut Context<Self>) -> gpui::AnyElement {
        // Room left for the list beside the archives and the preview section.
        let side = if width >= 820.0 && !self.archives.is_empty() { 250.0 } else { 0.0 };
        let preview = if width >= 700.0 && !self.panel_hidden { PREVIEW_W } else { 0.0 };
        let show_archive = width - side - preview >= 620.0;
        let ids: Vec<i64> = self.shown().iter().map(|f| f.id).collect();
        let header = div()
            .flex()
            .items_center()
            .gap_3()
            .px_3()
            .h(px(30.0))
            .border_b_1()
            .border_color(t.border)
            .text_xs()
            .font_weight(gpui::FontWeight::SEMIBOLD)
            .text_color(t.text_muted)
            .child(div().w(px(18.0)))
            .child(div().w(px(124.0)).flex_none().child(tr("Date").to_uppercase()))
            .child(div().flex_1().min_w_0().child(tr("Name").to_uppercase()))
            .child(div().w(px(72.0)).flex_none().child(tr("Size").to_uppercase()))
            .when(show_archive, |d| d.child(div().w(px(200.0)).flex_none().child(tr("Archive").to_uppercase())));
        let rows = gpui::uniform_list(
            "arch-list",
            ids.len(),
            cx.processor(move |w: &mut ArchiveWindow, range: std::ops::Range<usize>, _window, cx| {
                let t = Theme::get(cx).clone();
                range
                    .filter_map(|i| ids.get(i).and_then(|id| w.file(*id).cloned()))
                    .map(|f| {
                        let id = f.id;
                        let sel = w.selected == Some(id);
                        let starred = w.favorites.contains(&id);
                        div()
                            .id(ElementId::Name(format!("arch-row-{id}").into()))
                            .w_full()
                            .flex()
                            .items_center()
                            .gap_3()
                            .px_3()
                            .h(px(32.0))
                            .cursor_pointer()
                            .when(sel, |d| d.bg(with_alpha(t.accent, 0.15)))
                            .hover(|d| d.bg(with_alpha(t.text, 0.05)))
                            .on_click(cx.listener(move |w, ev: &gpui::ClickEvent, window, cx| w.click(id, ev, window, cx)))
                            .on_mouse_down(MouseButton::Right, cx.listener(move |w, ev: &MouseDownEvent, _, cx| w.right_click(id, ev, cx)))
                            .child(div().relative().flex_none().child(icon(kind_icon(f.kind), t.text_muted, 16.0)).children(w.archive_alert(&f.archive, 12.0, &t).map(|a| crate::ui::main_window::alert_corner(a, 5.0, 13.0, &t))))
                            .child(div().w(px(124.0)).flex_none().text_xs().text_color(t.text_muted).child(f.modified.format("%Y-%m-%d %H:%M").to_string()))
                            .child(div().flex_1().min_w_0().truncate().text_sm().child(f.member.clone()))
                            .when(starred, |d| d.child(div().flex_none().child(icon("star", t.warning, 12.0))))
                            .child(div().w(px(72.0)).flex_none().text_xs().text_color(t.text_muted).child(human_size(f.size)))
                            .when(show_archive, |d| d.child(div().w(px(200.0)).flex_none().truncate().text_xs().text_color(t.text_muted).child(label_of(&f.archive, f.remote.as_ref(), cx))))
                            .into_any_element()
                    })
                    .collect::<Vec<_>>()
            }),
        )
        .track_scroll(&self.list_scroll)
        .size_full();
        div().flex().flex_col().size_full().child(header).child(div().flex_1().min_h_0().child(rows).child(scroll_bar("arch-list", &self.list_scroll.0.borrow().base_handle))).into_any_element()
    }

    fn grid(&self, t: &Theme, cx: &mut Context<Self>) -> gpui::AnyElement {
        let w = 180.0;
        let shown = self.shown();
        let more = shown.len() > self.grid_limit;
        let mut grid = div().id("arch-grid").size_full().overflow_y_scroll().track_scroll(&self.grid_scroll).flex().flex_wrap().content_start().gap_3().p_4();
        for f in shown.into_iter().take(self.grid_limit) {
            let id = f.id;
            let sel = self.selected == Some(id);
            let has_thumb = self.thumbs.contains_key(&id);
            let is_video = crate::ui::player::is_video_entry(f.kind, f.file_name());
            let preview: gpui::AnyElement = match self.thumbs.get(&id) {
                Some(p) => img(p.clone()).size_full().object_fit(ObjectFit::Contain).into_any_element(),
                None => icon(kind_icon(f.kind), t.text_muted, 32.0).into_any_element(),
            };
            grid = grid.child(
                div()
                    .id(ElementId::Name(format!("arch-card-{id}").into()))
                    .w(px(w))
                    .flex()
                    .flex_col()
                    .rounded(px(t.radius + 4.0))
                    .overflow_hidden()
                    .bg(t.surface)
                    .border_2()
                    .border_color(if sel { t.accent } else { with_alpha(t.border, 0.5) })
                    .cursor_pointer()
                    .on_click(cx.listener(move |w, ev: &gpui::ClickEvent, window, cx| w.click(id, ev, window, cx)))
                    .on_mouse_down(MouseButton::Right, cx.listener(move |w, ev: &MouseDownEvent, _, cx| w.right_click(id, ev, cx)))
                    .child(
                        div()
                            .relative()
                            .h(px(w * 0.62))
                            .w_full()
                            .flex()
                            .items_center()
                            .justify_center()
                            .bg(t.bg_alt)
                            .child(preview)
                            .when(has_thumb && is_video, |d| d.child(crate::ui::player::video_watermark(22.0)))
                            .children(type_badge(f.file_name(), false, cx))
                            .children(self.archive_alert(&f.archive, 14.0, t).map(|a| crate::ui::main_window::alert_disc(a, 5.0, 20.0))),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .px_2()
                            .py_1p5()
                            .text_xs()
                            .child(div().min_w_0().truncate().child(f.file_name().to_string()))
                            .when(self.favorites.contains(&id), |d| d.child(div().flex_none().child(icon("star", t.warning, 12.0)))),
                    ),
            );
        }
        if more {
            grid = grid.child(div().w_full().flex().justify_center().child(button("arch-more", tr("Show More"), ButtonKind::Normal, t).on_click(cx.listener(|w, _, _, cx| {
                w.grid_limit += GRID_PAGE;
                cx.notify();
            }))));
        }
        grid.child(scroll_bar("arch-grid", &self.grid_scroll)).into_any_element()
    }

    /// What is shown of a file: its picture, a video frame, its text, or a note.
    fn shown_content(&self, f: &ArchivedFile, t: &Theme, big: bool, cx: &App) -> gpui::AnyElement {
        let fit = |p: &PathBuf| img(p.clone()).size_full().object_fit(ObjectFit::Contain).into_any_element();
        // The player's picture, when it plays this file.
        let player = self.player_of(f.id, cx);
        if let Some(p) = player
            && let Some(picture) = p.picture()
        {
            return div()
                .relative()
                .size_full()
                .child(img(picture).size_full().object_fit(ObjectFit::Contain))
                .when(p.has_controls() && !p.is_playing(), |d| d.child(crate::ui::player::play_badge(if big { 36.0 } else { 22.0 })))
                .into_any_element();
        }
        if let Some(e) = player.and_then(|p| p.error()) {
            return div().p_4().text_sm().text_color(t.danger).child(e.to_string()).into_any_element();
        }
        if player.is_some_and(|p| p.is_starting()) {
            return div().into_any_element();
        }
        let note = |text: String, color: gpui::Rgba| div().p_4().text_sm().text_color(color).child(text).into_any_element();
        match self.previews.get(&f.id) {
            Some(Preview::Image(p)) => fit(p),
            Some(Preview::Video(_, frame)) => div()
                .relative()
                .size_full()
                .children(frame.as_ref().map(fit))
                .when(player.is_none(), |d| d.child(crate::ui::player::play_badge(if big { 36.0 } else { 22.0 })))
                .into_any_element(),
            Some(Preview::Text(text)) => div()
                .id(if big { "arch-text-big" } else { "arch-text" })
                .size_full()
                .p_3()
                .rounded(px(t.radius))
                .bg(t.surface)
                .font_family(crate::theme::mono_font())
                .text_xs()
                .child(soft_wrap(text))
                .map(|d| scrolls("arch-text", d))
                .into_any_element(),
            Some(Preview::Loading) => note(tr("Opening…").to_string(), t.text_muted),
            Some(Preview::Failed(_)) if self.asking.as_ref().is_some_and(|(a, _, _)| *a == f.archive) => div()
                .flex()
                .flex_col()
                .items_center()
                .gap_2()
                .child(icon("lock", t.text_muted, if big { 48.0 } else { 32.0 }))
                .child(muted(
                    match self.asking.as_ref().map(|(_, l, _)| *l) {
                        Some(Locked::Password) => tr("Locked: enter its password above"),
                        _ => tr("Locked: choose your private key file above"),
                    },
                    t,
                ).text_xs().text_center())
                .into_any_element(),
            Some(Preview::Failed(e)) => note(e.clone(), t.danger),
            Some(Preview::Nothing) => div()
                .flex()
                .flex_col()
                .items_center()
                .gap_2()
                .child(icon(kind_icon(f.kind), t.text_muted, if big { 64.0 } else { 48.0 }))
                .child(muted(tr("No preview for this kind of file"), t).text_xs())
                .into_any_element(),
            None => match self.thumbs.get(&f.id) {
                Some(p) => fit(p),
                None => icon(kind_icon(f.kind), t.text_muted, 48.0).into_any_element(),
            },
        }
    }

    fn player_of<'a>(&self, id: i64, cx: &'a App) -> Option<&'a crate::ui::player::Player> {
        let file = match self.previews.get(&id)? {
            Preview::Image(p) | Preview::Video(p, _) => p,
            _ => return None,
        };
        self.player.as_ref().map(|p| p.read(cx)).filter(move |p| p.path() == file)
    }

    /// Keep the player on the file that is shown: animated images play wherever they are
    /// shown, videos in the full-size view.
    fn sync_player(&mut self, cx: &mut Context<Self>) {
        let file = self.viewing.or(self.selected).and_then(|id| self.previews.get(&id)).and_then(|p| match p {
            Preview::Image(p) => Some(p),
            Preview::Video(p, _) if self.viewing.is_some() => Some(p),
            _ => None,
        });
        let file = file.filter(|p| crate::ui::player::plays(p)).cloned();
        if self.player.as_ref().map(|p| p.read(cx).path().to_path_buf()) != file {
            self.player = file.map(|f| crate::ui::player::Player::open(f, false, cx));
        }
    }

    /// The file full size over the window, with previous/next.
    fn full_view(&self, f: &ArchivedFile, t: &Theme, cx: &mut Context<Self>) -> gpui::AnyElement {
        let id = f.id;
        let ids: Vec<i64> = self.shown().iter().map(|f| f.id).collect();
        let pos = ids.iter().position(|x| *x == id);
        let count = match pos {
            Some(i) => format!("{} / {}", i + 1, ids.len()),
            None => String::new(),
        };
        let moves = self.player_of(id, cx).is_some_and(|p| p.has_controls());
        div()
            .id("arch-full")
            .absolute()
            .inset_0()
            .flex()
            .flex_col()
            .bg(t.bg)
            .occlude()
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_4()
                    .py_2()
                    .border_b_1()
                    .border_color(t.border)
                    .child(icon(kind_icon(f.kind), t.text_muted, 16.0))
                    .child(div().flex_1().min_w_0().truncate().text_sm().font_weight(gpui::FontWeight::SEMIBOLD).child(f.member.clone()))
                    .child(muted(count, t).text_xs())
                    .child(icon_button("chevron-left", tr("Previous"), t).on_click(cx.listener(|w, _, _, cx| w.step(-1, cx))))
                    .child(icon_button("chevron-right", tr("Next"), t).on_click(cx.listener(|w, _, _, cx| w.step(1, cx))))
                    .child(
                        icon_text_button("arch-full-open", "open", tr("Open With Default App"), ButtonKind::Normal, t)
                            .on_click(cx.listener(move |w, _, _, cx| w.run(Job::Open(id), cx))),
                    )
                    .child(icon_text_button("arch-full-save", "save", tr("Save To…"), ButtonKind::Normal, t).on_click(cx.listener(move |w, _, _, cx| w.save_to(id, cx))))
                    .child(icon_button("close", tr("Close (Esc)"), t).on_click(cx.listener(|w, _, _, cx| {
                        w.viewing = None;
                        cx.notify();
                    }))),
            )
            .children(self.banner(t, cx))
            .child(
                div()
                    .id("arch-full-body")
                    .flex_1()
                    .min_h_0()
                    .relative()
                    .overflow_hidden()
                    .when(moves, |d| {
                        d.cursor_pointer().on_click(cx.listener(|w, _, _, cx| {
                            if let Some(p) = &w.player {
                                p.update(cx, |p, cx| p.toggle(cx));
                            }
                        }))
                    })
                    // Absolutely placed so the picture fits the space instead of sizing it.
                    .child(div().absolute().inset_0().p_4().flex().items_center().justify_center().child(self.shown_content(f, t, true, cx))),
            )
            .children(self.player.clone().filter(|_| moves).map(|p| div().flex_none().px_4().py_1().border_t_1().border_color(t.border).child(p)))
            .child(
                div()
                    .flex_none()
                    .px_4()
                    .py_1p5()
                    .border_t_1()
                    .border_color(t.border)
                    .flex()
                    .gap_4()
                    .text_xs()
                    .text_color(t.text_muted)
                    .child(human_size(f.size))
                    .child(f.modified.format("%Y-%m-%d %H:%M").to_string())
                    .child(div().flex_1().min_w_0().truncate().child(label_of(&f.archive, f.remote.as_ref(), cx))),
            )
            .into_any_element()
    }

    /// The preview section with nothing selected.
    fn no_preview(&self, t: &Theme) -> gpui::AnyElement {
        div()
            .w(px(PREVIEW_W))
            .flex_none()
            .h_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_2()
            .p_4()
            .border_l_1()
            .border_color(t.border)
            .child(icon("image", t.text_muted, 40.0))
            .child(div().text_sm().text_color(t.text_muted).child(tr("Preview")))
            .child(muted(tr("Select a file to see it here. Double-click to open it in its program; click it again more slowly to hide this panel"), t).text_xs().text_center())
            .into_any_element()
    }

    fn preview(&self, f: &ArchivedFile, t: &Theme, cx: &mut Context<Self>) -> gpui::AnyElement {
        let id = f.id;
        let archive = f.archive.clone();
        let exists = reachable(f);
        let local = f.remote.is_none();
        let info = |label: &'static str, value: String| div().flex().flex_col().child(div().text_xs().text_color(t.text_muted).child(label)).child(div().text_sm().child(value));
        div()
            .id("arch-preview")
            .w(px(PREVIEW_W))
            .flex_none()
            .h_full()
            .flex()
            .flex_col()
            .gap_3()
            .p_4()
            .border_l_1()
            .border_color(t.border)
            .child(
                div()
                    .id("arch-preview-pic")
                    .flex()
                    .justify_center()
                    .items_center()
                    .h(px(240.0))
                    .flex_none()
                    .relative()
                    .rounded(px(t.radius))
                    .bg(t.bg_alt)
                    .overflow_hidden()
                    .when(exists, |d| d.cursor_pointer().on_click(cx.listener(move |w, _, _, cx| w.view_file(id, cx))))
                    .child(div().absolute().inset_0().p_2().flex().items_center().justify_center().child(self.shown_content(f, t, false, cx))),
            )
            .child(div().text_sm().font_weight(gpui::FontWeight::SEMIBOLD).child(soft_wrap(f.file_name())))
            .child(info(tr("Archive"), soft_wrap(&if f.remote.is_some() { label_of(&f.archive, f.remote.as_ref(), cx) } else { f.archive.display().to_string() })))
            .when(f.member.contains('/'), |d| d.child(info(tr("Inside the Archive"), soft_wrap(&f.member))))
            .child(info(tr("Size"), human_size(f.size)))
            .child(info(tr("Modified"), f.modified.format("%Y-%m-%d %H:%M").to_string()))
            .when(!exists, |d| d.child(div().text_xs().text_color(t.warning).child(tr("The archive was moved or deleted"))))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(button("arch-view", tr("View"), ButtonKind::Primary, t).on_click(cx.listener(move |w, _, _, cx| w.view_file(id, cx))))
                    .child(button("arch-open", tr("Open With Default App"), ButtonKind::Normal, t).on_click(cx.listener(move |w, _, _, cx| w.run(Job::Open(id), cx))))
                    .child(button("arch-save", tr("Save To…"), ButtonKind::Normal, t).on_click(cx.listener(move |w, _, _, cx| w.save_to(id, cx))))
                    .when(local, |d| d.child(button("arch-reveal", tr("Show Archive"), ButtonKind::Normal, t).on_click(move |_, _, cx| AppState::get(cx).commands.send(Command::RevealPath { path: archive.clone() })))),
            )
            .map(|d| scrolls("arch-preview", d))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_is_not_used_before_it_is_complete() {
        let t = tempfile::tempdir().unwrap();
        let d = t.path().join("7");
        let (started, wait) = std::sync::mpsc::channel();
        std::thread::scope(|s| {
            s.spawn(|| {
                once(&d, |d| {
                    let p = d.join("a.mp4");
                    std::fs::write(&p, b"ha")?;
                    started.send(()).unwrap();
                    std::thread::sleep(std::time::Duration::from_millis(300));
                    std::fs::write(&p, b"half no more")?;
                    Ok(p)
                })
                .unwrap()
            });
            wait.recv().unwrap();
            let p = once(&d, |_| anyhow::bail!("taken out twice")).unwrap();
            assert_eq!(std::fs::read(p).unwrap(), b"half no more");
        });
    }

    #[test]
    fn a_file_kept_for_several_entries_is_listed_once() {
        let f = |id, member: &str, history_id| ArchivedFile {
            id,
            archive: PathBuf::from("a.7z"),
            member: member.into(),
            kind: EntryKind::Image,
            size: 1,
            modified: chrono::Local::now(),
            history_id,
            remote: None,
        };
        let (rows, instead) = one_per_file(vec![f(1, "x.png", Some(10)), f(2, "x.png", Some(11)), f(3, "y.png", None), f(4, "x.png", None)]);
        assert_eq!(rows.iter().map(|r| r.id).collect::<Vec<_>>(), [1, 3]);
        assert_eq!(instead, HashMap::from([(11, 1)]));
    }

    #[test]
    fn a_file_of_several_entries_is_a_favorite_when_one_of_them_is() {
        let f = |id, member: &str, history_id| ArchivedFile {
            id,
            archive: PathBuf::from("a.zip"),
            member: member.into(),
            kind: EntryKind::Image,
            size: 1,
            modified: chrono::Local::now(),
            history_id,
            remote: None,
        };
        let (files, instead) = one_per_file(vec![f(1, "x.png", Some(10)), f(2, "x.png", Some(11)), f(3, "y.png", Some(12)), f(4, "z.png", None)]);
        assert_eq!(favorite_files(&files, &instead, &HashSet::from([11])), HashSet::from([1]));
        assert_eq!(favorite_files(&files, &instead, &HashSet::from([12, 99])), HashSet::from([3]));
        assert!(favorite_files(&files, &instead, &HashSet::new()).is_empty());
    }

    #[test]
    fn thumbnails_are_tried_again_after_unlocking() {
        let mut tried = HashSet::from([1, 2, 3]);
        let mut locked = HashMap::from([(1, PathBuf::from("a.7z")), (2, PathBuf::from("b.7z"))]);
        try_again(&mut tried, &mut locked, Some(Path::new("a.7z")));
        assert_eq!(tried, HashSet::from([2, 3]));
        try_again(&mut tried, &mut locked, None);
        // The third one wasn't locked: it has no picture.
        assert_eq!(tried, HashSet::from([3]));
        assert!(locked.is_empty());
    }
}
