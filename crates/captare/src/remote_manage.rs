//! Deleting and managing uploads from History: removing an upload from its host, ending
//! its public link while keeping the file, counting a short link's clicks. What each
//! service can do is decided by its uploader (see `captare_upload::remote`); this module
//! asks first where something can't be undone, runs the action in the background with the
//! uploader's own settings, and updates the History entry.

use captare_core::history::HistoryEntry;
use captare_upload::remote::{self, Done, Remote, RemoteAction};
use gpui::{App, AppContext as _, AsyncApp};

use crate::i18n::tr;
use crate::state::AppState;

/// What can be done with one entry's upload.
#[derive(Debug, Clone, PartialEq)]
pub struct Offer {
    /// The uploader that made it.
    pub uploader: String,
    /// Its name, as History shows it.
    pub host: String,
    pub actions: Vec<RemoteAction>,
    /// The host's own delete page, where it has no way to delete from here.
    pub page: Option<String>,
}

/// What Captare kept of `e`'s upload.
pub fn remote_of(e: &HistoryEntry) -> Remote {
    Remote {
        url: e.url.clone(),
        short_url: e.short_url.clone(),
        deletion_url: e.deletion_url.clone(),
        remote_name: e.remote_name.clone(),
        handle: Remote::parse_handle(e.handle.as_deref()),
    }
}

/// What can be done with `e`'s upload (`None`: nothing, or it was never uploaded).
pub fn offer(e: &HistoryEntry, cx: &App) -> Option<Offer> {
    let registry = &AppState::get(cx).registry;
    offer_with(registry, e)
}

fn offer_with(registry: &captare_upload::Registry, e: &HistoryEntry) -> Option<Offer> {
    let page = e.deletion_url.clone().filter(|u| u.starts_with("https://") || u.starts_with("http://"));
    let Some(id) = remote::uploader_of(registry, e.uploader.as_deref(), e.host.as_deref()) else {
        // A destination that is gone (or a custom uploader's link): its delete page still works.
        return page.map(|p| Offer { uploader: String::new(), host: e.host.clone().unwrap_or_default(), actions: vec![], page: Some(p) });
    };
    let actions = remote::actions(registry, &id, &remote_of(e));
    let page = page.filter(|_| !actions.contains(&RemoteAction::Delete));
    if actions.is_empty() && page.is_none() {
        return None;
    }
    let host = e.host.clone().filter(|h| !h.is_empty()).unwrap_or_else(|| registry.get(&id).map(|u| u.name()).unwrap_or_else(|| id.clone()));
    Some(Offer { uploader: id, host, actions, page })
}

/// `e` after `action` was done: deleted from its host, nothing of the upload is left to
/// open or manage; with sharing stopped, its public link is gone but the file can still
/// be deleted. The local file, name and tags stay.
pub fn after(e: &mut HistoryEntry, action: RemoteAction) {
    match action {
        RemoteAction::Delete => {
            e.url = None;
            e.short_url = None;
            e.thumbnail_url = None;
            e.deletion_url = None;
            e.handle = None;
        }
        RemoteAction::StopSharing => {
            e.url = None;
            e.short_url = None;
            let mut h = Remote::parse_handle(e.handle.as_deref());
            for k in SHARE_KEYS {
                h.remove(*k);
            }
            e.handle = Remote::handle_json(&h);
        }
        RemoteAction::Clicks => {}
    }
}

/// Handle values that belong to a public link (and go with it).
const SHARE_KEYS: &[&str] = &["link", "link_id", "share_token", "permission_id", "public", "shared"];

/// Do `action` with `e`'s upload, asking first where it can't be undone.
pub fn start(e: HistoryEntry, action: RemoteAction, cx: &mut App) {
    let Some(o) = offer(&e, cx) else { return };
    let host = o.host.clone();
    cx.spawn(async move |cx| {
        let ask = match action {
            RemoteAction::Delete => Some((
                trf!("Delete this upload from {host}?", host = host),
                vec![tr("Its links stop working for everyone.").to_string()],
                tr("The entry stays in History, with its file on this computer.").to_string(),
                tr("Delete"),
            )),
            RemoteAction::StopSharing => Some((
                trf!("Stop sharing this upload on {host}?", host = host),
                vec![tr("Its public link stops working for everyone.").to_string()],
                trf!("The file stays in your {host} account.", host = host),
                tr("Stop Sharing"),
            )),
            RemoteAction::Clicks => None,
        };
        if let Some((heading, warning, message, confirm)) = ask
            && !confirm_it(heading, warning, message, confirm, vec![e.file_name.clone()], cx).await
        {
            return log::debug!("history: {action:?} of entry {} not confirmed", e.id);
        }
        let outcome = run(&o.uploader, &e, action, cx).await;
        cx.update(|cx| match outcome {
            Ok(done) => finished(e, action, &host, done, cx),
            Err(err) => crate::pipeline::error(&failed_title(action, &host), &err, cx),
        });
    })
    .detach();
}

/// Delete the uploads of `entries` from their hosts (the ones that can be), after one
/// question for all of them.
pub fn delete_all(entries: Vec<HistoryEntry>, cx: &mut App) {
    let can: Vec<(HistoryEntry, Offer)> = entries.into_iter().filter_map(|e| offer(&e, cx).filter(|o| o.actions.contains(&RemoteAction::Delete)).map(|o| (e, o))).collect();
    if can.is_empty() {
        return;
    }
    cx.spawn(async move |cx| {
        let mut hosts: Vec<String> = can.iter().map(|(_, o)| o.host.clone()).collect();
        hosts.sort();
        hosts.dedup();
        let heading = trn!("Delete {n} upload from its host?", "Delete {n} uploads from their hosts?", can.len());
        let details: Vec<String> = can.iter().map(|(e, o)| format!("{} - {}", e.file_name, o.host)).collect();
        if !confirm_it(heading, vec![tr("Their links stop working for everyone.").to_string()], tr("The entries stay in History, with their files on this computer.").to_string(), tr("Delete"), details, cx).await {
            return;
        }
        let (mut deleted, mut failed) = (0, Vec::new());
        for (e, o) in can {
            match run(&o.uploader, &e, RemoteAction::Delete, cx).await {
                Ok(_) => {
                    deleted += 1;
                    cx.update(|cx| keep(e, RemoteAction::Delete, cx));
                }
                Err(err) => failed.push(format!("{} ({}): {err:#}", e.file_name, o.host)),
            }
        }
        cx.update(|cx| {
            crate::ui::main_window::refresh_history(cx);
            if failed.is_empty() {
                crate::pipeline::notify(trn!("{n} upload deleted", "{n} uploads deleted", deleted), hosts.join(", "), None, vec![], cx);
            } else {
                let err = anyhow::anyhow!("{}", failed.join("\n"));
                crate::pipeline::error(&trn!("{n} upload could not be deleted", "{n} uploads could not be deleted", failed.len()), &err, cx);
            }
        });
    })
    .detach();
}

async fn confirm_it(heading: String, warning: Vec<String>, message: String, confirm: &str, details: Vec<String>, cx: &mut AsyncApp) -> bool {
    let spec = crate::ui::confirm::Confirm {
        title: tr("Manage Upload").into(),
        heading,
        warning,
        message,
        details,
        changes: Vec::new(),
        confirm: confirm.into(),
        cancel: tr("Cancel").into(),
        danger: true,
        checkbox: None,
        type_to_confirm: None,
    };
    crate::ui::confirm::ask(spec, cx).await.confirmed
}

/// Run `action` in the background with the uploader's settings; renewed tokens are saved.
async fn run(uploader: &str, e: &HistoryEntry, action: RemoteAction, cx: &mut AsyncApp) -> anyhow::Result<Done> {
    let env = cx.update(|cx| {
        let st = AppState::get(cx);
        crate::archiving_remote::Env { registry: st.registry.clone(), config: st.config.clone(), secrets: st.secrets.clone() }
    });
    let (id, r) = (uploader.to_string(), remote_of(e));
    let t = crate::trail::current();
    log::info!("{t}history: {action:?} of entry {} on {id}", e.id);
    let out = cx
        .background_spawn(async move {
            let cancel = std::sync::atomic::AtomicBool::new(false);
            env.with(&id, None, &cancel, |reg, ctx| remote::run(reg, &id, ctx, &r, action))
        })
        .await;
    cx.update(|cx| crate::ui::tools_remote::save_secrets(captare_upload::browse::take_updated_secrets(), cx));
    out
}

/// Say what came of an action and keep the entry up to date.
fn finished(e: HistoryEntry, action: RemoteAction, host: &str, done: Done, cx: &mut App) {
    match done {
        Done::Open(page) => {
            // Nothing is deleted yet: the host does it on its page.
            log::info!("history: {host} deletes on its own page, opening it");
            AppState::get(cx).commands.send(crate::command::Command::OpenUrl { url: page });
        }
        Done::Clicks(n) => {
            let link = e.short_url.clone().or(e.url.clone()).unwrap_or_default();
            crate::pipeline::notify(trn!("Opened {n} time", "Opened {n} times", n as usize), link, None, vec![], cx);
        }
        Done::Done => {
            let summary = match action {
                RemoteAction::StopSharing => trf!("No longer shared on {host}", host = host),
                _ => trf!("Deleted from {host}", host = host),
            };
            crate::pipeline::notify(summary, e.file_name.clone(), None, vec![], cx);
            keep(e, action, cx);
            crate::ui::main_window::refresh_history(cx);
        }
    }
}

/// Save `e` as it is after `action`.
fn keep(mut e: HistoryEntry, action: RemoteAction, cx: &mut App) {
    after(&mut e, action);
    let history = AppState::get(cx).history.clone();
    cx.background_spawn(async move {
        match history.lock() {
            Ok(h) => crate::trail::failed("cannot update the history entry", h.set_remote(&e).map_err(anyhow::Error::from)),
            Err(_) => log::error!("history: the database is unavailable, entry {} keeps its old links", e.id),
        }
    })
    .detach();
}

fn failed_title(action: RemoteAction, host: &str) -> String {
    match action {
        RemoteAction::Delete => trf!("Cannot delete from {host}", host = host),
        RemoteAction::StopSharing => trf!("Cannot stop sharing on {host}", host = host),
        RemoteAction::Clicks => trf!("Cannot count clicks on {host}", host = host),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use captare_core::history::EntryKind;

    fn entry(host: &str, uploader: Option<&str>, handle: Option<&str>) -> HistoryEntry {
        let mut e = HistoryEntry::new(EntryKind::Image, "shot.png");
        e.url = Some("https://i.example/shot.png".into());
        e.host = Some(host.into());
        e.uploader = uploader.map(str::to_string);
        e.handle = handle.map(str::to_string);
        e
    }

    #[test]
    fn what_is_offered_comes_from_the_uploader() {
        let reg = captare_upload::Registry::new(vec![]);
        // Imgur, with its delete hash kept.
        let o = offer_with(&reg, &entry("Imgur", Some("imgur"), Some(r#"{"deletehash":"abc"}"#))).unwrap();
        assert_eq!((o.uploader.as_str(), o.actions.as_slice(), o.page), ("imgur", &[RemoteAction::Delete][..], None));
        // An older Imgur entry: found by its host name, the hash read from its deletion link.
        let mut old = entry("Imgur", None, None);
        old.deletion_url = Some("https://imgur.com/delete/abc".into());
        assert_eq!(offer_with(&reg, &old).unwrap().actions, vec![RemoteAction::Delete]);
        // A host without a way to delete from here: its own page.
        let mut bb = entry("ImgBB", Some("imgbb"), None);
        bb.deletion_url = Some("https://ibb.co/x/del".into());
        let o = offer_with(&reg, &bb).unwrap();
        assert!(o.actions.is_empty());
        assert_eq!(o.page.as_deref(), Some("https://ibb.co/x/del"));
        // Nothing kept, nothing offered.
        assert_eq!(offer_with(&reg, &entry("Catbox", Some("catbox"), None)), None);
        // Short links: delete and count clicks.
        let k = offer_with(&reg, &entry("Kutt", Some("kutt"), Some(r#"{"id":"u-1"}"#))).unwrap();
        assert_eq!(k.actions, vec![RemoteAction::Delete, RemoteAction::Clicks]);
        // Storage the remote browser can delete from, by its path.
        let s3 = offer_with(&reg, &entry("S3", Some("s3"), Some(r#"{"path":"2026/12/shot.png"}"#))).unwrap();
        assert_eq!(s3.actions, vec![RemoteAction::Delete]);
    }

    #[test]
    fn after_deleting_nothing_of_the_upload_is_left_and_after_unsharing_the_file_is() {
        let mut e = entry("Dropbox", Some("dropbox"), Some(r#"{"path":"Captare/shot.png","link":"https://www.dropbox.com/s/x"}"#));
        e.short_url = Some("https://is.gd/x".into());
        e.file_path = Some("C:/shots/shot.png".into());
        let mut unshared = e.clone();
        after(&mut unshared, RemoteAction::StopSharing);
        assert_eq!((unshared.url.as_deref(), unshared.short_url.as_deref()), (None, None));
        assert_eq!(unshared.handle.as_deref(), Some(r#"{"path":"Captare/shot.png"}"#));
        let reg = captare_upload::Registry::new(vec![]);
        // It can still be deleted, but not unshared again.
        assert_eq!(offer_with(&reg, &unshared).unwrap().actions, vec![RemoteAction::Delete]);
        after(&mut e, RemoteAction::Delete);
        assert_eq!((e.url, e.short_url, e.thumbnail_url, e.deletion_url, e.handle), (None, None, None, None, None));
        // The local file and the host's name stay.
        assert!(e.file_path.is_some());
        assert_eq!(e.host.as_deref(), Some("Dropbox"));
    }
}
