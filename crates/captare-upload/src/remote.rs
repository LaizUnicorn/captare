//! Managing what was uploaded, after the upload: deleting it from the service, ending its
//! public link while keeping the file, and reading how often a short link was opened.
//!
//! An uploader that can do any of this keeps what it needs in its result's
//! [`UploadResult::handle`](crate::UploadResult::handle) (ids, per-upload delete tokens),
//! which the app stores with the History entry. Account credentials are never kept there:
//! they are read from the uploader's settings when the action runs. Entries saved before
//! handles existed still work where the needed id is in one of their links (an Imgur
//! deletion link, a 0x0.st token, a PrivateBin delete token, a file name).

use anyhow::{anyhow, bail, Result};
use serde::{Deserialize, Serialize};

use crate::{Registry, UploadContext};

/// What an uploader kept of one upload to manage it later: plain values by name.
pub type Handle = serde_json::Map<String, serde_json::Value>;

/// Something that can be done with an upload after the fact.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum RemoteAction {
    /// Remove the upload from the service.
    Delete,
    /// End the public link; the file stays in the account.
    StopSharing,
    /// How often the (short) link was opened.
    Clicks,
}

/// What an action did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Done {
    /// It was done.
    Done,
    /// How often the link was opened.
    Clicks(u64),
    /// The service does it on a page of its own: open this link in the browser. Nothing is
    /// done yet.
    Open(String),
}

/// What the app kept of one upload: its links, its name on the destination and its handle.
#[derive(Debug, Clone, Default)]
pub struct Remote {
    pub url: Option<String>,
    pub short_url: Option<String>,
    pub deletion_url: Option<String>,
    pub remote_name: Option<String>,
    pub handle: Handle,
}

impl Remote {
    /// A text value of the handle.
    pub fn get(&self, key: &str) -> Option<&str> {
        self.handle.get(key).and_then(|v| v.as_str()).filter(|s| !s.is_empty())
    }

    /// A value of the handle, or an error naming what is missing.
    pub fn need(&self, key: &str) -> Result<&str> {
        self.get(key).ok_or_else(|| anyhow!("this upload was made before Captare kept its {key}"))
    }

    /// The handle as stored in History (JSON), `None` when empty.
    pub fn handle_json(handle: &Handle) -> Option<String> {
        (!handle.is_empty()).then(|| serde_json::Value::Object(handle.clone()).to_string())
    }

    /// A handle read back from History; broken or missing JSON is an empty handle.
    pub fn parse_handle(json: Option<&str>) -> Handle {
        json.and_then(|j| serde_json::from_str::<serde_json::Value>(j).ok())
            .and_then(|v| match v {
                serde_json::Value::Object(m) => Some(m),
                _ => None,
            })
            .unwrap_or_default()
    }
}

/// Build a handle from pairs; empty values are left out.
pub fn handle<'a>(pairs: impl IntoIterator<Item = (&'a str, Option<String>)>) -> Handle {
    pairs.into_iter().filter_map(|(k, v)| v.filter(|v| !v.is_empty()).map(|v| (k.to_string(), serde_json::Value::String(v)))).collect()
}

/// The uploader that made an entry: its stored id, else (older entries) the uploader whose
/// name is the entry's host.
pub fn uploader_of(registry: &Registry, id: Option<&str>, host: Option<&str>) -> Option<String> {
    if let Some(id) = id.filter(|i| registry.get(i).is_some()) {
        return Some(id.to_string());
    }
    let host = host?.trim();
    let all = registry.all();
    all.iter().find(|u| u.name() == host).or_else(|| all.iter().find(|u| u.id() == host)).map(|u| u.id())
}

/// What `id` can do with `remote`.
pub fn actions(registry: &Registry, id: &str, remote: &Remote) -> Vec<RemoteAction> {
    let Some(up) = registry.get(id) else { return vec![] };
    let mut v = up.remote_actions(remote);
    if by_browser(id, remote) && !v.contains(&RemoteAction::Delete) {
        v.insert(0, RemoteAction::Delete);
    }
    v
}

/// Storage the remote browser can delete from, with the upload's path there kept.
fn by_browser(id: &str, remote: &Remote) -> bool {
    crate::browse::supports_browse(id) && remote.get("path").is_some()
}

/// Run `action` on `remote` with the uploader `id`. Tokens renewed on the way are queued
/// for the app to save (see [`crate::browse::take_updated_secrets`]).
pub fn run(registry: &Registry, id: &str, ctx: &UploadContext, remote: &Remote, action: RemoteAction) -> Result<Done> {
    let up = registry.get(id).ok_or_else(|| anyhow!("the destination {id:?} is no longer set up"))?;
    if !actions(registry, id, remote).contains(&action) {
        bail!("\"{}\" cannot do that with this upload", up.name());
    }
    if action == RemoteAction::Delete && by_browser(id, remote) {
        crate::browse::delete(registry, id, ctx, remote.need("path")?)?;
        return Ok(Done::Done);
    }
    log::info!("{id}: {action:?} of {}", remote.url.as_deref().or(remote.remote_name.as_deref()).map(crate::http::redact_url).unwrap_or_default());
    crate::oauth::take_refreshed();
    let r = up.remote_action(ctx, remote, action);
    let fresh = crate::oauth::take_refreshed();
    crate::browse::queue_updated_secrets(match up.account() {
        Some((base, _)) => crate::accounts::unmap(fresh, &base, id),
        None => fresh,
    });
    match &r {
        Ok(_) => log::info!("{id}: {action:?} done"),
        Err(e) => log::warn!("{id}: {action:?} failed: {e:#}"),
    }
    r.map_err(|e| crate::hide_secrets(e, ctx.secrets, id))
}

/// Fail with the service's answer unless it is a success (2xx). A 404 means the upload is
/// gone already: deleting it again counts as done.
pub(crate) fn ok_or_gone(what: &str, resp: &crate::http::Response, gone_is_ok: bool) -> Result<()> {
    if resp.is_success() || (gone_is_ok && resp.status == 404) {
        if resp.status == 404 {
            log::debug!("{what}: already gone (HTTP 404)");
        }
        return Ok(());
    }
    bail!("{what} refused it (HTTP {}): {}", resp.status, crate::http::snippet(&resp.body))
}

pub(crate) fn clicks(n: u64) -> Done {
    Done::Clicks(n)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handles_round_trip_and_bad_ones_are_empty() {
        let h = handle([("id", Some("abc".into())), ("token", None), ("empty", Some(String::new()))]);
        assert_eq!(h.len(), 1);
        let json = Remote::handle_json(&h).unwrap();
        assert_eq!(Remote::parse_handle(Some(&json)), h);
        assert!(Remote::parse_handle(Some("not json")).is_empty());
        assert!(Remote::parse_handle(Some("[1]")).is_empty());
        assert!(Remote::parse_handle(None).is_empty());
        assert_eq!(Remote::handle_json(&Handle::new()), None);
    }

    #[test]
    fn older_entries_find_their_uploader_by_name() {
        let reg = Registry::new(vec![]);
        assert_eq!(uploader_of(&reg, Some("imgur"), Some("whatever")).as_deref(), Some("imgur"));
        assert_eq!(uploader_of(&reg, None, Some("Imgur")).as_deref(), Some("imgur"));
        assert_eq!(uploader_of(&reg, None, Some("is_gd")).as_deref(), Some("is_gd"));
        assert_eq!(uploader_of(&reg, Some("gone"), Some("nothing like it")), None);
    }
}
