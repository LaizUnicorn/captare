//! Uploads that failed, kept until they are sent: Try Again on the alert, Unsent Uploads
//! in Settings, and by themselves when the connection or the server was the problem.
//!
//! Each one is a small file in Captare's data folder (`unsent/ID.json`), so it survives a
//! restart; what was only in memory or in a temporary file is kept beside it (`ID.bin`).
//! One timer sleeps until the next try is due. Nothing runs while nothing is waiting.
//!
//! The user's own files are only ever read here: none is deleted, moved or changed, also
//! not by "Delete File After Upload" (by the time a late upload goes through, the file may
//! have been edited or be needed). A copy kept here can be the only one there is: it goes
//! once its upload is confirmed, or when the user discards it, and never by itself.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context as _, anyhow};
use captare_core::history::HistoryEntry;
use captare_core::{AfterUploadTask, TaskSettings, fsutil, paths};
use captare_upload::{DataKind, UploadData, UploadResult};
use gpui::{App, AppContext as _, AsyncApp};
use serde::{Deserialize, Serialize};

use crate::i18n::tr;
use crate::pipeline;
use crate::state::AppState;
use crate::trail::{self, Task};

/// Where the data of an unsent upload is.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Source {
    /// The user's own file, where it was.
    File(PathBuf),
    /// A copy beside the record.
    Copy,
    /// Text, beside the record.
    Text,
}

/// What an upload needs once it went through, wherever and whenever that is.
pub struct Afterwards {
    /// The settings its after-upload steps run with.
    pub task: TaskSettings,
    pub entry: HistoryEntry,
    /// Its file is only there for this upload: it needs a copy to be sent later.
    pub temporary: bool,
}

/// An upload that is still to be sent.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Unsent {
    id: String,
    /// When it failed first (Unix seconds).
    since: i64,
    /// When it was last tried.
    last: i64,
    /// When it is tried again by itself (`None`: only when the user says so).
    next: Option<i64>,
    /// How often it was tried by itself.
    tries: u32,
    kind: DataKind,
    /// The file's own name, for the user.
    shown: String,
    /// The name it is sent under: the same each time, so a copy that was stored although
    /// the answer got lost is replaced where the destination allows it.
    name: String,
    mime: String,
    source: Source,
    /// The settings it is sent with, and those its after-upload steps run with.
    task: TaskSettings,
    after: TaskSettings,
    entry: HistoryEntry,
    /// Why it failed the last time.
    #[serde(default)]
    error: String,
}

/// The most uploads kept: with more, the alert says that one failed, as it always did.
const MAX_KEPT: usize = 1000;
/// It isn't tried by itself any more after this long (Try Again still works).
const GIVE_UP: i64 = 3 * 24 * 3600;
/// Time for the network to come up when Captare starts with the computer.
const START_DELAY: i64 = 20;
/// While uploads are turned off: look again after this long.
const OFF_DELAY: i64 = 3600;

static LIST: Mutex<Vec<Unsent>> = Mutex::new(Vec::new());
/// The ones being sent now.
static SENDING: Mutex<Vec<String>> = Mutex::new(Vec::new());
/// The alerts on screen, by upload: closed when it is sent or discarded.
static ALERTS: Mutex<Option<HashMap<String, u64>>> = Mutex::new(None);
/// Bumped with each new plan: a timer that sees another number was replaced.
static PLAN: AtomicU64 = AtomicU64::new(0);
/// The due ones are being sent, one after another.
static RUNNING: AtomicBool = AtomicBool::new(false);

fn list() -> std::sync::MutexGuard<'static, Vec<Unsent>> {
    LIST.lock().unwrap_or_else(|p| p.into_inner())
}

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

fn dir() -> PathBuf {
    paths::data_dir().join("unsent")
}

/// How many uploads are still to be sent.
pub fn count() -> usize {
    list().len()
}

/// The uploads that are still to be sent and why they failed, for the user; only that of
/// History entry `id` when given. `None`: there are none.
pub fn errors(id: Option<i64>) -> Option<String> {
    let l = list();
    let time = |s: i64| chrono::DateTime::from_timestamp(s, 0).map(|t| t.with_timezone(&chrono::Local).format("%Y-%m-%d %H:%M").to_string()).unwrap_or_default();
    let texts: Vec<String> = l
        .iter()
        .filter(|u| id.is_none_or(|id| id > 0 && u.entry.id == id))
        .map(|u| format!("{}\n{}\n{}", u.shown, time(u.last), if u.error.is_empty() { tr("The reason wasn't kept") } else { &u.error }))
        .collect();
    (!texts.is_empty()).then(|| texts.join("\n\n"))
}

/// The wait after `tries` tries by itself: from a minute to an hour.
fn pause(tries: u32) -> i64 {
    [60, 120, 300, 600, 1800].get(tries as usize).copied().unwrap_or(3600)
}

/// When an upload that failed with `e` is tried again by itself (`None`: it isn't).
fn next_try(e: &anyhow::Error, tries: u32, since: i64, now: i64) -> Option<i64> {
    (captare_upload::is_retryable(e) && now - since < GIVE_UP).then(|| now + pause(tries))
}

/// Whether an upload that failed with `e` is kept: not when the user stopped it or uploads
/// are turned off. One that may be stored already is, but only the user tries it again.
fn worth_keeping(e: &anyhow::Error) -> bool {
    !captare_upload::is_cancelled(e) && !captare_upload::is_disabled(e)
}

fn write(dir: &Path, u: &Unsent) -> anyhow::Result<()> {
    fsutil::atomic_write(&dir.join(format!("{}.json", u.id)), &serde_json::to_vec(u)?, 0o600)?;
    Ok(())
}

fn erase(dir: &Path, id: &str) {
    for ext in ["json", "bin"] {
        let p = dir.join(format!("{id}.{ext}"));
        if let Err(e) = std::fs::remove_file(&p)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            log::warn!("{} stays behind: {e}", p.display());
        }
    }
}

/// The records in `dir`, oldest first. What can't be read, or has no record (Captare ended
/// in between), is left where it is: it may be the only copy.
fn load(dir: &Path) -> Vec<Unsent> {
    let Ok(files) = std::fs::read_dir(dir) else { return Vec::new() };
    let files: Vec<PathBuf> = files.flatten().map(|f| f.path()).collect();
    let mut out = Vec::new();
    for p in &files {
        let id = p.file_stem().unwrap_or_default().to_string_lossy().into_owned();
        match p.extension().and_then(|e| e.to_str()) {
            Some("json") => {}
            Some("bin") if !p.with_extension("json").exists() => {
                log::warn!("{} belongs to no unsent upload; it is left there", p.display());
                continue;
            }
            _ => continue,
        }
        let read = std::fs::read(p).map_err(anyhow::Error::from).and_then(|b| Ok(serde_json::from_slice::<Unsent>(&b)?));
        match read {
            Ok(u) if u.id != id => log::warn!("{} isn't an unsent upload of that name", p.display()),
            Ok(u) => out.push(u),
            Err(e) => log::warn!("unsent upload {} can't be read: {e:#}", p.display()),
        }
    }
    out.sort_by_key(|u| u.since);
    out
}

/// Keep `data` in `dir` for later: what the record's source is.
fn keep_data(dir: &Path, id: &str, data: &UploadData, temporary: bool) -> anyhow::Result<Source> {
    let bin = dir.join(format!("{id}.bin"));
    Ok(match data {
        UploadData::File { path, .. } if !temporary => Source::File(path.clone()),
        UploadData::File { path, .. } => {
            let mut to = fsutil::create_private_file(&bin)?;
            std::io::copy(&mut std::fs::File::open(path)?, &mut to)?;
            to.sync_all()?;
            Source::Copy
        }
        UploadData::Bytes { data, .. } => {
            fsutil::atomic_write(&bin, data, 0o600)?;
            Source::Copy
        }
        UploadData::Text { text, .. } => {
            fsutil::atomic_write(&bin, text.as_bytes(), 0o600)?;
            Source::Text
        }
        UploadData::Url(_) => return Err(anyhow!("links are not kept")),
    })
}

/// The data of `u` to send; `moved`: where its file is now, when it was renamed in History.
fn data_of(dir: &Path, u: &Unsent, moved: Option<&Path>) -> anyhow::Result<UploadData> {
    let bin = dir.join(format!("{}.bin", u.id));
    let (name, mime) = (u.name.clone(), u.mime.clone());
    let file = |p: &Path| p.is_file().then(|| UploadData::File { path: p.to_path_buf(), name: name.clone(), mime: mime.clone() });
    match &u.source {
        Source::File(p) => file(p).or_else(|| file(moved?)).with_context(|| p.display().to_string()),
        Source::Copy => file(&bin).with_context(|| bin.display().to_string()),
        Source::Text => Ok(UploadData::Text { text: std::fs::read_to_string(&bin)?, name }),
    }
}

/// Whether uploads with `task` go out under random names.
pub fn random_names(task: &TaskSettings, cx: &App) -> bool {
    task.upload.as_ref().map_or(AppState::config(cx).upload.random_file_name, |o| o.random_file_name)
}

/// [`upload_settled`], once the user chose another name if `data`'s is taken there.
pub async fn upload_or_keep(data: UploadData, kind: DataKind, task: &TaskSettings, then: Afterwards, cx: &mut AsyncApp) -> anyhow::Result<UploadResult> {
    let dest = crate::headless::destination_of(task, kind, data.name());
    if dest.is_empty() || matches!(data, UploadData::Url(_)) || cx.update(|cx| random_names(task, cx)) {
        return upload_settled(data, kind, task, then, cx).await;
    }
    let place = cx.update(|cx| crate::ui::same_names::Place::of(&dest, cx));
    match crate::ui::same_names::settle(place, vec![data.name().to_string()], cx).await.and_then(|mut v| v.pop()) {
        Some(name) => upload_settled(data.renamed(name), kind, task, then, cx).await,
        None => {
            log::info!("{}not uploaded: cancelled in the question about a taken name", trail::current());
            Err(captare_upload::Cancelled("upload cancelled").into())
        }
    }
}

/// Upload `data`, whose name is free, like [`pipeline::upload`]; when it fails, say so, and
/// keep it for Try Again and for sending it later. The error is shown already when this
/// returns it.
pub async fn upload_settled(data: UploadData, kind: DataKind, task: &TaskSettings, then: Afterwards, cx: &mut AsyncApp) -> anyhow::Result<UploadResult> {
    // One name for all tries, also the later ones.
    let shown = data.name().to_string();
    let mut task = task.clone();
    let global = cx.update(|cx| AppState::config(cx).upload.clone());
    let data = if cx.update(|cx| random_names(&task, cx)) {
        crate::headless::keep_typed_name(&mut task, &global);
        data.with_random_name()
    } else {
        data
    };
    let data = Arc::new(data);
    let t = Task::current_or_new();
    let e = match t.follow(pipeline::upload_now(data.clone(), kind, &task, &shown, true, true, cx)).await {
        Ok(r) => {
            cx.update(works_again);
            return Ok(r);
        }
        Err(e) => e,
    };
    if !worth_keeping(&e) {
        cx.update(|cx| pipeline::error(tr("Upload failed"), &e, cx));
        return Err(e);
    }
    log::error!("{t}upload failed: {e:#}");
    let at = now();
    let next = next_try(&e, 0, at, at);
    let why = format!("{e:#}");
    let kept = cx
        .background_spawn(async move {
            let dir = dir();
            fsutil::ensure_private_dir(&dir)?;
            if count() >= MAX_KEPT {
                return Err(anyhow!("{MAX_KEPT} uploads are waiting already"));
            }
            let id = format!("{:032x}", rand::random::<u128>());
            let r = keep_data(&dir, &id, &data, then.temporary).and_then(|source| {
                let u = Unsent {
                    id: id.clone(),
                    since: at,
                    last: at,
                    next,
                    tries: 0,
                    kind,
                    shown,
                    name: data.name().to_string(),
                    mime: data.mime().to_string(),
                    source,
                    task,
                    after: then.task,
                    entry: then.entry,
                    error: why,
                };
                write(&dir, &u)?;
                Ok(u)
            });
            if r.is_err() {
                erase(&dir, &id);
            }
            r
        })
        .await;
    cx.update(|cx| match kept {
        Ok(u) => {
            log::info!("{t}{} is kept to be sent later ({})", u.shown, if u.next.is_some() { "by itself" } else { "when asked" });
            list().push(u.clone());
            alert(&u, &e, cx);
            plan(cx);
            cx.refresh_windows();
        }
        Err(why) => {
            log::warn!("{t}the upload can't be kept for later: {why:#}");
            pipeline::show_error(tr("Upload failed"), &e, cx);
        }
    });
    Err(e)
}

/// Say that `u` failed, with Try Again.
fn alert(u: &Unsent, e: &anyhow::Error, cx: &mut App) {
    let later = if u.next.is_some() && AppState::config(cx).upload.send_later {
        tr("Captare keeps it and sends it by itself when that works again.")
    } else {
        tr("It is kept in Settings, under Unsent Uploads.")
    };
    close_alert(&u.id, cx);
    let pop = crate::ui::toast::busy_id();
    ALERTS.lock().unwrap_or_else(|p| p.into_inner()).get_or_insert_default().insert(u.id.clone(), pop);
    pipeline::alert_unsent(&u.id, format!("{}\n{e:#}\n{later}", u.shown), pop, u.after.notifications.as_ref(), cx);
}

fn close_alert(id: &str, cx: &mut App) {
    let pop = ALERTS.lock().unwrap_or_else(|p| p.into_inner()).as_mut().and_then(|a| a.remove(id));
    if let Some(pop) = pop {
        crate::ui::toast::done(pop, cx);
    }
}

/// Take `id` off the list and delete what was kept for it.
fn forget(id: &str, cx: &mut App) {
    list().retain(|u| u.id != id);
    erase(&dir(), id);
    close_alert(id, cx);
    cx.refresh_windows();
}

/// Change `id`'s record, here and on the disk.
fn change(id: &str, f: impl FnOnce(&mut Unsent)) -> Option<Unsent> {
    let u = {
        let mut l = list();
        let u = l.iter_mut().find(|u| u.id == id)?;
        f(u);
        u.clone()
    };
    if let Err(e) = write(&dir(), &u) {
        log::warn!("the unsent upload {} isn't up to date on the disk: {e:#}", u.shown);
    }
    Some(u)
}

/// Read what was left from the last time, and go on with it.
pub fn start(cx: &mut App) {
    cx.spawn(async move |cx| {
        let old = cx.background_spawn(async { load(&dir()) }).await;
        if old.is_empty() {
            return;
        }
        log::info!("{} upload(s) are still to be sent", old.len());
        cx.update(|cx| {
            {
                // One that failed meanwhile is on the list already.
                let mut l = list();
                let first = now() + START_DELAY;
                let new: Vec<Unsent> = old.into_iter().filter(|o| !l.iter().any(|u| u.id == o.id)).collect();
                l.splice(0..0, new.into_iter().map(|mut u| {
                    u.next = u.next.map(|n| n.max(first));
                    u
                }));
            }
            plan(cx);
            cx.refresh_windows();
        });
    })
    .detach();
}

/// Set the timer for the next upload that is due (also after Send Failed Uploads Later was
/// turned on or off).
pub fn plan(cx: &mut App) {
    let plan = PLAN.fetch_add(1, Ordering::SeqCst) + 1;
    if RUNNING.load(Ordering::SeqCst) || !AppState::config(cx).upload.send_later {
        // Planned again at the end of the run, or when it is turned on.
        return;
    }
    let Some(next) = list().iter().filter_map(|u| u.next).min() else { return };
    let wait = Duration::from_secs((next - now()).max(1) as u64);
    log::debug!("the next unsent upload is tried in {} s", wait.as_secs());
    cx.spawn(async move |cx| {
        cx.background_executor().timer(wait).await;
        if PLAN.load(Ordering::SeqCst) == plan {
            run_due(cx).await;
        }
    })
    .detach();
}

/// Send the uploads that are due, one after another.
async fn run_due(cx: &mut AsyncApp) {
    if RUNNING.swap(true, Ordering::SeqCst) {
        return;
    }
    let due: Vec<String> = list().iter().filter(|u| u.next.is_some_and(|n| n <= now())).map(|u| u.id.clone()).collect();
    if cx.update(|cx| AppState::config(cx).upload.off()) {
        put_off(&due);
    } else {
        let generation = pipeline::upload_generation();
        for (i, id) in due.iter().enumerate() {
            if put_off_if_stopped(send(id, How::Alone, generation, cx).await, generation, &due[i..]) {
                break;
            }
        }
    }
    RUNNING.store(false, Ordering::SeqCst);
    cx.update(plan);
}

/// After a try that ended with "Stop All Uploads", put it and those after it (`ids`) off, or one
/// that is due would start again a second later. Returns whether it ended that way, or was
/// stopped since `generation` while something else was done for it (its link was shortened).
fn put_off_if_stopped(sent: Sent, generation: u64, ids: &[String]) -> bool {
    let stopped = sent == Sent::Stopped || pipeline::upload_generation() != generation;
    if stopped {
        put_off(ids);
    }
    stopped
}

/// Uploads were stopped or are turned off: not now, then.
fn put_off(ids: &[String]) {
    let until = now() + OFF_DELAY;
    for id in ids {
        change(id, |u| u.next = u.next.map(|n| n.max(until)));
    }
}

/// An upload went through, so the connection works: the waiting ones needn't wait longer.
/// Not those tried within the last minute, whose own server may be the problem.
fn works_again(cx: &mut App) {
    let at = now();
    let mut any = false;
    for u in list().iter_mut().filter(|u| at - u.last >= 60) {
        if let Some(n) = u.next.as_mut().filter(|n| **n > at) {
            *n = at;
            any = true;
        }
    }
    if any {
        plan(cx);
    }
}

#[derive(Clone, Copy, PartialEq)]
enum How {
    /// By itself: nothing is asked, no window opens and the clipboard is left alone.
    Alone,
    /// Send Now in Settings: like by itself, for all of them.
    All,
    /// Try Again on its alert.
    Asked,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Sent {
    Yes,
    No,
    /// "Stop All Uploads".
    Stopped,
}

/// The after-upload steps of an upload the user isn't waiting for: a link that lands on the
/// clipboard, or a window that opens, minutes later would only be in the way. The
/// notification has the link.
fn quiet(task: &TaskSettings) -> TaskSettings {
    let mut t = task.clone();
    t.after_upload.retain(|a| *a == AfterUploadTask::ShortenUrl);
    t.after_upload.push(AfterUploadTask::ShowNotification);
    t
}

/// Try to send `id`. `generation`: the one it, or its batch, was begun in.
async fn send(id: &str, how: How, generation: u64, cx: &mut AsyncApp) -> Sent {
    let Some(u) = list().iter().find(|u| u.id == id).cloned() else { return Sent::No };
    {
        let mut s = SENDING.lock().unwrap_or_else(|p| p.into_inner());
        if s.iter().any(|x| x == id) {
            return Sent::No;
        }
        s.push(id.to_string());
    }
    let r = Task::start().follow(send_now(u, how, generation, cx)).await;
    SENDING.lock().unwrap_or_else(|p| p.into_inner()).retain(|x| x != id);
    r
}

async fn send_now(u: Unsent, how: How, generation: u64, cx: &mut AsyncApp) -> Sent {
    let t = trail::current();
    log::info!("{t}sending {} again", u.shown);
    let hist = cx.update(|cx| {
        close_alert(&u.id, cx);
        AppState::get(cx).history.clone()
    });
    let u2 = u.clone();
    let (entry, data) = cx
        .background_spawn(async move {
            // As it is in History now: it may have been renamed, or removed.
            let mut entry = u2.entry.clone();
            if entry.id > 0 {
                match hist.lock().ok().and_then(|h| h.get(entry.id).ok()) {
                    Some(Some(e)) => entry = e,
                    _ => entry.id = 0,
                }
            }
            let data = data_of(&dir(), &u2, entry.file_path.as_deref());
            (entry, data)
        })
        .await;
    let data = match data {
        Ok(d) => d,
        Err(e) => {
            // Perhaps only for now (a drive that isn't plugged in): kept, for Try Again.
            log::warn!("{t}{} can't be read: {e:#}", u.shown);
            if let Some(u) = change(&u.id, |u| u.next = None) {
                cx.update(|cx| alert(&u, &e.context(tr("Its file can't be found or read")), cx));
            }
            return Sent::No;
        }
    };
    // Stopped while its file was looked for (a slow drive); from here on the upload sees it.
    if pipeline::upload_generation() != generation {
        return Sent::Stopped;
    }
    let e = match pipeline::upload_now(Arc::new(data), u.kind, &u.task, &u.shown, how == How::Asked, false, cx).await {
        Ok(r) => {
            // First of all, so it can't be sent twice. A copy kept here stays when the
            // host didn't confirm that it could use the file.
            if r.is_complete() || matches!(u.source, Source::File(_)) {
                cx.update(|cx| forget(&u.id, cx));
            } else {
                log::warn!("{t}{} isn't confirmed by the host: its copy is kept", u.shown);
                change(&u.id, |u| u.next = None);
            }
            let task = if how == How::Asked { u.after.clone() } else { quiet(&u.after) };
            pipeline::after_upload(r, &task, entry, cx).await;
            cx.update(works_again);
            return Sent::Yes;
        }
        Err(e) => e,
    };
    if pipeline::upload_generation() != generation {
        return Sent::Stopped;
    }
    if captare_upload::is_cancelled(&e) {
        // A custom uploader has a question: only the user can send it.
        if how != How::Asked
            && let Some(u) = change(&u.id, |u| u.next = None)
        {
            cx.update(|cx| alert(&u, &anyhow!(tr("The custom uploader asks for something.")), cx));
        }
        return Sent::No;
    }
    if captare_upload::is_disabled(&e) {
        return Sent::Stopped;
    }
    let waited = u.next.is_some();
    let Some(u) = change(&u.id, |u| {
        u.last = now();
        u.tries += u32::from(how == How::Alone);
        u.next = next_try(&e, u.tries, u.since, u.last);
        u.error = format!("{e:#}");
    }) else {
        return Sent::No;
    };
    log::warn!("{t}{} is still not sent: {e:#}", u.shown);
    // The user was told already; only news is told again.
    if how == How::Asked || (how == How::Alone && waited && u.next.is_none()) {
        cx.update(|cx| alert(&u, &e, cx));
    }
    Sent::No
}

/// Try Again on the alert of `id`.
pub fn try_again(id: String, cx: &mut App) {
    if pipeline::uploads_off(cx) {
        return;
    }
    if !list().iter().any(|u| u.id == id) {
        return pipeline::notify_text(tr("Not available any more"), tr("The upload was sent or discarded already."), cx);
    }
    let generation = pipeline::upload_generation();
    cx.spawn(async move |cx| {
        let sent = send(&id, How::Asked, generation, cx).await;
        put_off_if_stopped(sent, generation, &[id]);
        cx.update(plan);
    })
    .detach();
}

/// Discard on the alert of `id`: don't send it any more. Asks first when Captare has the
/// only copy.
pub fn discard(id: &str, cx: &mut App) {
    let Some(u) = list().iter().find(|u| u.id == id).cloned() else { return };
    if matches!(u.source, Source::File(_)) {
        log::info!("an unsent upload is discarded; its file stays");
        forget(id, cx);
        return plan(cx);
    }
    discard_asking(vec![u], cx);
}

/// Send Now: all of them, one after another.
pub fn send_all(cx: &mut App) {
    if pipeline::uploads_off(cx) || RUNNING.swap(true, Ordering::SeqCst) {
        return;
    }
    let ids: Vec<String> = list().iter().map(|u| u.id.clone()).collect();
    let generation = pipeline::upload_generation();
    cx.spawn(async move |cx| {
        for (i, id) in ids.iter().enumerate() {
            if put_off_if_stopped(send(id, How::All, generation, cx).await, generation, &ids[i..]) {
                break;
            }
        }
        RUNNING.store(false, Ordering::SeqCst);
        cx.update(|cx| {
            plan(cx);
            let left = count();
            if left > 0 {
                pipeline::notify_text(crate::trn!("{n} upload is still not sent", "{n} uploads are still not sent", left), tr("The Debug Log says why."), cx);
            }
        });
    })
    .detach();
}

/// Discard All, once the user confirmed it.
pub fn discard_all(cx: &mut App) {
    let all = list().clone();
    discard_asking(all, cx);
}

fn discard_asking(which: Vec<Unsent>, cx: &mut App) {
    if which.is_empty() {
        return;
    }
    cx.spawn(async move |cx| {
        let (n, names) = (which.len(), which.iter().take(50).map(|u| u.shown.clone()).collect());
        let spec = crate::ui::confirm::Confirm {
            title: tr("Unsent Uploads").into(),
            heading: crate::trn!("Discard {n} unsent upload?", "Discard {n} unsent uploads?", n),
            warning: Vec::new(),
            message: tr("They are not sent any more. Your own files stay where they are; what was never saved as a file is lost.").into(),
            details: names,
            changes: Vec::new(),
            confirm: tr("Discard").into(),
            cancel: tr("Cancel").into(),
            danger: true,
            checkbox: None,
            type_to_confirm: None,
        };
        if crate::ui::confirm::ask(spec, cx).await.confirmed {
            cx.update(|cx| {
                log::info!("{} unsent upload(s) are discarded", which.len());
                which.iter().for_each(|u| forget(&u.id, cx));
                plan(cx);
            });
        }
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::*;
    use captare_core::history::EntryKind;

    fn unsent(id: &str, since: i64, source: Source) -> Unsent {
        Unsent {
            id: id.into(),
            since,
            last: since,
            next: Some(since + 60),
            tries: 0,
            kind: DataKind::Image,
            shown: "shot.png".into(),
            name: "x7k2.png".into(),
            mime: "image/png".into(),
            source,
            task: TaskSettings::default(),
            after: TaskSettings::default(),
            entry: HistoryEntry::new(EntryKind::Image, "shot.png"),
            error: String::new(),
        }
    }

    #[test]
    fn stopping_puts_a_due_upload_off() {
        let id = "stopped-while-tried-again".to_string();
        let due = || list().iter().find(|u| u.id == id).unwrap().next.unwrap() <= now();
        list().push(unsent(&id, now() - 600, Source::Copy));
        assert!(due());
        // It failed on its own: `send` has set the next try already.
        let generation = pipeline::upload_generation();
        assert!(!put_off_if_stopped(Sent::No, generation, std::slice::from_ref(&id)) && due());
        assert!(put_off_if_stopped(Sent::Stopped, generation, std::slice::from_ref(&id)));
        assert!(!due(), "Stop All Uploads would start it again at once");
        // Stopped after the one before it was sent, while its link was shortened.
        change(&id, |u| u.next = Some(now()));
        assert!(put_off_if_stopped(Sent::Yes, generation.wrapping_sub(1), std::slice::from_ref(&id)));
        assert!(!due(), "the batch would go on");
        list().retain(|u| u.id != id);
        erase(&dir(), &id);
    }

    #[test]
    fn waits_grow_and_end() {
        let down = anyhow!("connection refused");
        assert_eq!(next_try(&down, 0, 1000, 1000), Some(1060));
        let waits: Vec<i64> = (0..8).map(pause).collect();
        assert!(waits.is_sorted() && waits[7] == 3600, "{waits:?}");
        assert_eq!(next_try(&down, 9, 0, GIVE_UP), None, "given up");
        // The same request gets the same answer: only the user tries again.
        let refused = anyhow::Error::from(captare_upload::HttpStatus { status: 403, message: "no".into() });
        assert_eq!(next_try(&refused, 0, 1000, 1000), None);
        assert!(worth_keeping(&refused) && worth_keeping(&down));
        // Stored already, perhaps: another try could make a second copy, so only the user
        // decides, but what may be the only copy is kept.
        let unusable = captare_upload::UnusableAnswer::new("no link", "").into();
        assert!(worth_keeping(&unusable) && next_try(&unusable, 0, 1000, 1000).is_none());
        assert!(!worth_keeping(&captare_upload::Cancelled("upload cancelled").into()));
    }

    #[test]
    fn what_is_kept_survives_a_restart() {
        let tmp = tempfile::tempdir().unwrap();
        let (dir, now) = (tmp.path(), 1000 * 24 * 3600);
        let file = dir.join("shot.png");
        std::fs::write(&file, b"PNG").unwrap();
        let data = |temporary: bool, id: &str| keep_data(dir, id, &UploadData::from_path(&file), temporary).unwrap();
        let own = unsent("a", now - 10, data(false, "a"));
        let copy = unsent("b", now - 5, data(true, "b"));
        let text = unsent("c", now, keep_data(dir, "c", &UploadData::Text { text: "héllo".into(), name: "t.txt".into() }, false).unwrap());
        let old = unsent("d", now - 400 * 24 * 3600, data(true, "d"));
        for u in [&own, &copy, &text, &old] {
            write(dir, u).unwrap();
        }
        std::fs::write(dir.join("e.bin"), b"left over").unwrap();
        std::fs::write(dir.join("f.json"), b"{ damaged").unwrap();

        assert_eq!(load(dir), [old.clone(), own.clone(), copy.clone(), text.clone()], "however old");
        assert!(dir.join("d.bin").exists() && dir.join("e.bin").exists() && dir.join("f.json").exists(), "nothing is deleted by itself");

        let read = |u: &Unsent, moved: Option<&Path>| match data_of(dir, u, moved) {
            Ok(UploadData::File { path, name, .. }) => Some((std::fs::read(path).unwrap(), name)),
            Ok(UploadData::Text { text, name }) => Some((text.into_bytes(), name)),
            _ => None,
        };
        let sent = |b: &[u8]| Some((b.to_vec(), "x7k2.png".to_string()));
        assert_eq!(read(&text, None), sent("héllo".as_bytes()));
        // Its own file is renamed: found through History. The copy doesn't need it.
        let renamed = dir.join("better name.png");
        std::fs::rename(&file, &renamed).unwrap();
        assert_eq!(read(&own, None), None);
        assert_eq!(read(&own, Some(&renamed)), sent(b"PNG"));
        assert_eq!(read(&copy, None), sent(b"PNG"));

        erase(dir, "b");
        assert_eq!(load(dir), [old, own, text]);
        assert!(renamed.exists(), "the user's file stays");
    }

    #[test]
    fn late_uploads_leave_the_clipboard_alone() {
        use AfterUploadTask as U;
        let t = TaskSettings { after_upload: vec![U::ShortenUrl, U::CopyUrlToClipboard, U::OpenUrl, U::ShowNotification], ..TaskSettings::default() };
        assert_eq!(quiet(&t).after_upload, [U::ShortenUrl, U::ShowNotification]);
    }
}
