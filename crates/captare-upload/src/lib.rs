//! Upload destinations for Captare: image/text/file hosts, URL shorteners, URL sharing
//! and ShareX custom uploaders (`.sxcu`).
//!
//! The API is blocking; call it from a background thread.

pub mod accounts;
pub mod ai;
pub mod browse;
pub mod builtin;
#[cfg(feature = "fuzzing")]
pub mod fuzzing {
    //! Ways in for the fuzz tests in `fuzz/` to what is private here.
    pub use crate::browse::xml_listing;
}
pub mod http;
pub mod multipart;
pub mod oauth;
pub mod remote;
pub mod share;
pub mod sigv4;
pub mod sxcu;
pub mod syntax;
pub(crate) mod transfer;

#[cfg(test)]
mod e2e;
/// Local HTTP server for end-to-end tests (also used by the app's CLI tests).
#[cfg(any(test, feature = "test-util"))]
#[doc(hidden)]
pub mod mock;
#[cfg(test)]
mod sxcu_samples;

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use anyhow::{anyhow, bail, Result};
use captare_core::config::{Secrets, UploadSettings};
use serde::{Deserialize, Serialize};

pub use share::share_url;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash, Serialize, Deserialize)]
pub enum DataKind {
    Image,
    Text,
    File,
    Url,
}

pub enum UploadData {
    File { path: PathBuf, name: String, mime: String },
    Bytes { data: Arc<Vec<u8>>, name: String, mime: String },
    Text { text: String, name: String },
    Url(String),
}

impl UploadData {
    /// Build from a file on disk, guessing the MIME type.
    pub fn from_path(path: impl Into<PathBuf>) -> UploadData {
        let path = path.into();
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "file".into());
        let mime = mime_for_path(&path).to_string();
        UploadData::File { path, name, mime }
    }

    pub fn kind(&self) -> DataKind {
        match self {
            UploadData::File { mime, .. } | UploadData::Bytes { mime, .. } if mime.starts_with("image/") => DataKind::Image,
            UploadData::File { mime, .. } | UploadData::Bytes { mime, .. } if mime.starts_with("text/") => DataKind::Text,
            UploadData::File { .. } | UploadData::Bytes { .. } => DataKind::File,
            UploadData::Text { .. } => DataKind::Text,
            UploadData::Url(_) => DataKind::Url,
        }
    }

    pub fn name(&self) -> &str {
        match self {
            UploadData::File { name, .. } | UploadData::Bytes { name, .. } | UploadData::Text { name, .. } => name,
            UploadData::Url(u) => u,
        }
    }

    pub fn mime(&self) -> &str {
        match self {
            UploadData::File { mime, .. } | UploadData::Bytes { mime, .. } => mime,
            UploadData::Text { .. } => "text/plain; charset=utf-8",
            UploadData::Url(_) => "text/uri-list",
        }
    }

    /// Size in bytes, if known.
    pub fn len(&self) -> Option<u64> {
        match self {
            UploadData::File { path, .. } => std::fs::metadata(path).ok().map(|m| m.len()),
            UploadData::Bytes { data, .. } => Some(data.len() as u64),
            UploadData::Text { text, .. } => Some(text.len() as u64),
            UploadData::Url(u) => Some(u.len() as u64),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == Some(0)
    }

    /// Text content for text uploaders (reads text files up to 16 MiB).
    pub fn text(&self) -> Result<String> {
        const MAX: u64 = 16 * 1024 * 1024;
        match self {
            UploadData::Text { text, .. } => Ok(text.clone()),
            UploadData::Url(u) => Ok(u.clone()),
            UploadData::Bytes { data, .. } => Ok(String::from_utf8_lossy(data).into_owned()),
            UploadData::File { path, .. } => {
                use std::io::Read;
                let f = std::fs::File::open(path)?;
                if f.metadata()?.len() > MAX {
                    bail!("text file too large");
                }
                let mut b = Vec::new();
                f.take(MAX).read_to_end(&mut b)?;
                decode_text(b)
            }
        }
    }

    /// The payload as an HTTP body (streamed for files).
    pub(crate) fn as_body(&self) -> http::Body {
        match self {
            UploadData::File { path, .. } => http::Body::File(path.clone(), 0),
            UploadData::Bytes { data, .. } => http::Body::Bytes(data.as_ref().clone()),
            UploadData::Text { text, .. } => http::Body::Bytes(text.as_bytes().to_vec()),
            UploadData::Url(u) => http::Body::Bytes(u.as_bytes().to_vec()),
        }
    }

    /// [`Self::as_body`] without the first `from` bytes.
    pub(crate) fn rest(&self, from: u64) -> Result<http::Body> {
        Ok(match self {
            UploadData::File { path, .. } => http::Body::File(path.clone(), from),
            _ if from == 0 => self.as_body(),
            _ => http::Body::Bytes(self.range(from, u64::MAX)?),
        })
    }

    /// The same data under a random name, as the "random file names" setting asks for (a
    /// link stays as it is). [`upload`] does this itself; who uploads again after an error
    /// does it once, and turns the setting off for the tries.
    pub fn with_random_name(&self) -> UploadData {
        self.renamed(random_name(self.name()))
    }

    /// The same data under another name.
    pub fn renamed(&self, name: String) -> UploadData {
        match self {
            UploadData::File { path, mime, .. } => UploadData::File { path: path.clone(), name, mime: mime.clone() },
            UploadData::Bytes { data, mime, .. } => UploadData::Bytes { data: data.clone(), name, mime: mime.clone() },
            UploadData::Text { text, .. } => UploadData::Text { text: text.clone(), name },
            UploadData::Url(u) => UploadData::Url(u.clone()),
        }
    }
}

/// The text of a file: UTF-8, UTF-16 with a byte order mark (Windows PowerShell's `>`),
/// else Windows-1252 ("ANSI"). Anything with NUL bytes is not text. A UTF-8 byte order
/// mark (Notepad's "UTF-8 with BOM") is left out, as the UTF-16 ones are.
pub fn decode_text(mut bytes: Vec<u8>) -> Result<String> {
    if bytes.starts_with(b"\xef\xbb\xbf") {
        bytes.drain(..3);
    }
    let utf16 = |unit: fn([u8; 2]) -> u16| {
        let units: Vec<u16> = bytes[2..].as_chunks().0.iter().map(|c| unit(*c)).collect();
        String::from_utf16_lossy(&units)
    };
    match bytes.get(..2) {
        Some([0xff, 0xfe]) => return Ok(utf16(u16::from_le_bytes)),
        Some([0xfe, 0xff]) => return Ok(utf16(u16::from_be_bytes)),
        _ => {}
    }
    match String::from_utf8(bytes) {
        Ok(s) => Ok(s),
        Err(e) if e.as_bytes().contains(&0) => bail!("not a text file"),
        Err(e) => {
            // 0x80-0x9F differ from Latin-1; the five unassigned ones stay control characters.
            const HIGH: [char; 32] = [
                '€', '\u{81}', '‚', 'ƒ', '„', '…', '†', '‡', 'ˆ', '‰', 'Š', '‹', 'Œ', '\u{8d}', 'Ž', '\u{8f}', '\u{90}', '‘', '’', '“', '”', '•', '–', '—', '˜', '™', 'š', '›',
                'œ', '\u{9d}', 'ž', 'Ÿ',
            ];
            Ok(e.as_bytes().iter().map(|&b| if (0x80..0xa0).contains(&b) { HIGH[b as usize - 0x80] } else { b as char }).collect())
        }
    }
}

/// The user cancelled (a custom uploader's question, a sign-in, "Stop all uploads"): not a
/// failure to retry, to work around with a fallback destination or to show as an error.
/// Find it with [`is_cancelled`].
#[derive(Debug)]
pub struct Cancelled(pub &'static str);

impl std::fmt::Display for Cancelled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for Cancelled {}

/// The error of an upload that can't work as things are set up; nothing was sent.
#[derive(Debug)]
pub(crate) struct Refused(pub(crate) String);

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Refused {}

/// Whether the upload was refused before anything was sent, so trying again is no use.
pub fn is_refused(e: &anyhow::Error) -> bool {
    e.is::<Refused>()
}

/// Whether the user cancelled, see [`Cancelled`].
pub fn is_cancelled(e: &anyhow::Error) -> bool {
    e.is::<Cancelled>()
}

/// The server took the upload (it answered 2xx) but its answer can't be used: it couldn't
/// be read, had no link, or the link isn't a web address. The file may well be stored by
/// now, so trying again, or sending it to a fallback destination, would store another
/// copy the user never gets a link to. Keeps the server's answer (shortened) so the user
/// sees what came back. Find it with [`is_unusable_answer`].
#[derive(Debug)]
pub struct UnusableAnswer {
    pub message: String,
    /// The server's answer, shortened to one line of at most 300 characters.
    pub response: String,
}

impl UnusableAnswer {
    pub fn new(message: impl Into<String>, response: &str) -> UnusableAnswer {
        UnusableAnswer { message: message.into(), response: http::snippet(response) }
    }
}

impl std::fmt::Display for UnusableAnswer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.response.is_empty() {
            f.write_str(&self.message)
        } else {
            write!(f, "{} (response: {})", self.message, self.response)
        }
    }
}

impl std::error::Error for UnusableAnswer {}

/// A server's answer with an error status (not 2xx), see [`is_retryable`].
#[derive(Debug)]
pub struct HttpStatus {
    pub status: u16,
    pub message: String,
}

impl std::fmt::Display for HttpStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for HttpStatus {}

/// Whether the server took the upload but answered with something unusable, see [`UnusableAnswer`].
pub fn is_unusable_answer(e: &anyhow::Error) -> bool {
    e.is::<UnusableAnswer>()
}

/// Whether another try could go better: after a network failure, a server error (5xx), a
/// timeout (408) or "too many requests" (429). Not after the user cancelled, a refusal
/// before sending, an unusable 2xx answer (the file may be stored already), or another
/// 4xx answer (the same request gets the same answer). Errors without a known status
/// (network failures, most built-in uploaders' own messages) are tried again.
pub fn is_retryable(e: &anyhow::Error) -> bool {
    if is_cancelled(e) || is_refused(e) || is_unusable_answer(e) || is_disabled(e) {
        return false;
    }
    match e.downcast_ref::<HttpStatus>() {
        Some(s) => s.status >= 500 || matches!(s.status, 408 | 429),
        None => true,
    }
}

/// Whether a fallback destination must not be tried after `e`: the user cancelled, or the
/// file may already be stored at the first one ([`UnusableAnswer`]).
pub fn stops_fallbacks(e: &anyhow::Error) -> bool {
    is_cancelled(e) || is_unusable_answer(e) || is_disabled(e)
}

/// "Disable Uploads" is on: nothing was sent.
#[derive(Debug)]
pub(crate) struct UploadsDisabled;

impl std::fmt::Display for UploadsDisabled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("uploading is turned off (Settings, Upload, Disable Uploads)")
    }
}

impl std::error::Error for UploadsDisabled {}

/// The uploader for this kind of upload is turned off (none is chosen): nothing was sent.
#[derive(Debug)]
pub struct NoUploader;

impl std::fmt::Display for NoUploader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("no uploader is turned on for this: choose one under Destinations")
    }
}

impl std::error::Error for NoUploader {}

/// Whether `e` is the refusal of an upload while "Disable Uploads" is on, or while its
/// uploader is turned off.
pub fn is_disabled(e: &anyhow::Error) -> bool {
    e.chain().any(|c| c.is::<UploadsDisabled>() || c.is::<NoUploader>())
}

/// Refuse when "Disable Uploads" is on. Every upload, shortening and sharing goes
/// through here, so nothing leaves even from a path the user interface missed.
fn check_enabled(id: &str, ctx: &UploadContext) -> Result<()> {
    if ctx.settings.off() {
        log::info!("{id}: not sent, uploading is turned off");
        return Err(UploadsDisabled.into());
    }
    Ok(())
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UploadResult {
    pub url: Option<String>,
    pub thumbnail_url: Option<String>,
    pub deletion_url: Option<String>,
    pub short_url: Option<String>,
    pub host: String,
    /// Raw response, truncated to 4 KiB.
    pub response: String,
    /// Secret values the uploader changed during the upload (refreshed OAuth tokens,
    /// a pinned SSH host key, …) as full `"<id>.<field>"` keys. The app must save them.
    #[serde(default)]
    pub updated_secrets: Vec<(String, String)>,
    /// The file's name on the destination (after renaming and sanitizing), so files
    /// uploaded without a link can still be found there (the archive matches on it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_name: Option<String>,
    /// The file is stored, but a later step failed (no share link, an unusable link).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
    /// The host took the file, but did not say yet that it could process it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unconfirmed: bool,
    /// The uploader that made it (its id, an extra account's own id), set by [`upload`].
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub uploader: String,
    /// What the uploader needs to manage the upload later (see [`remote`]).
    #[serde(default, skip_serializing_if = "remote::Handle::is_empty")]
    pub handle: remote::Handle,
}

impl UploadResult {
    /// The file is stored and nothing of it is missing: the local one may be deleted.
    pub fn is_complete(&self) -> bool {
        !self.unconfirmed && (self.url.is_some() || self.warning.is_none())
    }

    /// Note a problem after the file was stored; the first one is kept.
    pub(crate) fn warn(&mut self, what: &str, e: &anyhow::Error) {
        self.warning.get_or_insert_with(|| format!("{what}: {e:#}"));
    }

    pub fn with_url(host: &str, url: impl Into<String>, response: &str) -> UploadResult {
        UploadResult { url: Some(url.into()), host: host.to_string(), response: truncate(response, 4096), ..Default::default() }
    }
}

pub(crate) fn truncate(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_string()
}

pub struct UploadContext<'a> {
    pub options: &'a toml::Table,
    pub secrets: &'a Secrets,
    pub settings: &'a UploadSettings,
    pub progress: &'a (dyn Fn(u64, u64) + Sync),
    pub cancel: &'a AtomicBool,
    /// Dialogs for the interactive custom uploader functions (`{inputbox}`, `{select}`,
    /// `{outputbox}`); `None` where no user interface is available.
    pub interact: Option<syntax::InteractFn<'a>>,
}

impl UploadContext<'_> {
    /// Non-secret option as a string (`""` when unset).
    pub fn opt(&self, key: &str) -> String {
        option_str(self.options, key)
    }

    pub fn opt_or(&self, key: &str, default: &str) -> String {
        let v = self.opt(key);
        if v.trim().is_empty() { default.to_string() } else { v }
    }

    /// Like [`opt_or`](Self::opt_or), but an option that is present and empty stays
    /// empty (e.g. "no sub-folder") instead of falling back to the default.
    pub fn opt_explicit(&self, key: &str, default: &str) -> String {
        if self.options.contains_key(key) { self.opt(key) } else { default.to_string() }
    }

    pub fn opt_bool(&self, key: &str, default: bool) -> bool {
        match self.options.get(key) {
            Some(toml::Value::Boolean(b)) => *b,
            Some(toml::Value::String(s)) => matches!(s.as_str(), "true" | "1" | "yes" | "on"),
            Some(toml::Value::Integer(i)) => *i != 0,
            _ => default,
        }
    }

    pub fn secret(&self, uploader: &str, field: &str) -> Option<&str> {
        self.secrets.get(&format!("{uploader}.{field}"))
    }

    /// A saved account's `field`, for an upload: none while "Upload Anonymously" is on, so
    /// the upload goes out as a guest's. Managing older uploads still uses the account.
    pub(crate) fn account_secret(&self, uploader: &str, field: &str) -> Option<&str> {
        if self.anonymous() { None } else { self.secret(uploader, field) }
    }

    /// Whether to upload as a guest although an account is set.
    pub(crate) fn anonymous(&self) -> bool {
        self.opt_bool("anonymous", false)
    }

    pub(crate) fn http(&self) -> Result<http::Http> {
        http::Http::new(self.settings)
    }

    pub(crate) fn monitor(&self) -> http::Monitor<'_> {
        http::Monitor { progress: self.progress, cancel: self.cancel }
    }

    pub(crate) fn send(&self, req: http::Request) -> Result<http::Response> {
        self.http()?.send(req, &self.monitor())
    }

    /// API base URL: the hidden `api_base` option overrides a service's default host
    /// (self-hosted mirrors, and the local mock server in tests).
    pub(crate) fn api(&self, default: &str) -> String {
        let o = self.opt("api_base");
        if o.trim().is_empty() { default.trim_end_matches('/').to_string() } else { o.trim().trim_end_matches('/').to_string() }
    }

    pub(crate) fn check_cancel(&self) -> Result<()> {
        if self.cancel.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(Cancelled("upload cancelled").into());
        }
        Ok(())
    }
}

pub(crate) fn option_bool(options: &toml::Table, key: &str) -> bool {
    matches!(option_str(options, key).as_str(), "true" | "1" | "yes" | "on")
}

pub(crate) fn option_str(options: &toml::Table, key: &str) -> String {
    match options.get(key) {
        Some(toml::Value::String(s)) => s.clone(),
        Some(toml::Value::Integer(i)) => i.to_string(),
        Some(toml::Value::Float(f)) => f.to_string(),
        Some(toml::Value::Boolean(b)) => b.to_string(),
        _ => String::new(),
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum FieldKind {
    Text,
    Secret,
    Bool,
    Number,
    Choice(Vec<String>),
    Multiline,
    /// Rendered as a "Sign in" button that runs [`oauth::authorize`].
    OAuthSignIn,
    /// A local file path (e.g. an SFTP private key), rendered with a file picker.
    FilePath,
}

/// Grouping for the destinations UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Category {
    Popular,
    SelfHosted,
    Storage,
    Cloud,
    Paste,
    Shortener,
    Other,
}

/// Describes one setting of an uploader so the UI can render a form.
/// `Secret` fields are stored in [`Secrets`] as `"<id>.<key>"`; all others in
/// `Config.uploaders[id][key]`.
#[derive(Debug, Clone)]
pub struct SettingField {
    pub key: &'static str,
    pub label: &'static str,
    pub kind: FieldKind,
    pub default: &'static str,
    pub help: &'static str,
}

impl SettingField {
    pub const fn new(key: &'static str, label: &'static str, kind: FieldKind) -> SettingField {
        SettingField { key, label, kind, default: "", help: "" }
    }
    pub const fn default(mut self, d: &'static str) -> SettingField {
        self.default = d;
        self
    }
    pub const fn help(mut self, h: &'static str) -> SettingField {
        self.help = h;
        self
    }
}

pub trait Uploader: Send + Sync {
    fn id(&self) -> String;
    fn name(&self) -> String;
    fn kinds(&self) -> Vec<DataKind>;
    fn fields(&self) -> Vec<SettingField> {
        vec![]
    }
    fn is_configured(&self, _options: &toml::Table, _secrets: &Secrets) -> bool {
        true
    }
    fn upload(&self, ctx: &UploadContext, data: &UploadData) -> Result<UploadResult>;
    fn category(&self) -> Category {
        Category::Other
    }
    /// Where to sign up / read about the service.
    fn help_url(&self) -> Option<&'static str> {
        None
    }
    /// Browser sign-in flow, when the service uses one.
    fn oauth(&self) -> Option<oauth::Flow> {
        None
    }
    /// A share target for links (a custom uploader's `URLSharingService`).
    fn is_url_sharing(&self) -> bool {
        false
    }
    /// Send `url` to this share target; returns the server's answer (no link).
    fn share(&self, _ctx: &UploadContext, _url: &str) -> Result<String> {
        bail!("\"{}\" is not a URL sharing service", self.name())
    }
    /// For an extra account ([`accounts::AccountUploader`]): (base id, account name).
    fn account(&self) -> Option<(String, String)> {
        None
    }
    /// What can be done with an upload this uploader made (see [`remote`]).
    fn remote_actions(&self, _remote: &remote::Remote) -> Vec<remote::RemoteAction> {
        vec![]
    }
    /// Do `action` with an upload this uploader made; only called for one of
    /// [`remote_actions`](Self::remote_actions).
    fn remote_action(&self, _ctx: &UploadContext, _remote: &remote::Remote, action: remote::RemoteAction) -> Result<remote::Done> {
        bail!("\"{}\" cannot do {action:?}", self.name())
    }
}

/// A share target: a built-in service ([`share::services`]) or a custom uploader's
/// URL sharing service (id `custom:<name>`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShareTarget {
    pub id: String,
    pub name: String,
}

/// Helper for `is_configured`: every listed field is present (secret or option).
/// The switch of a destination that takes uploads both with and without an account.
/// `help`: what a guest's upload lacks there.
pub(crate) fn anonymous_field(help: &'static str) -> SettingField {
    SettingField::new("anonymous", "Upload Anonymously", FieldKind::Bool).default("false").help(help)
}

pub(crate) fn has_fields(id: &str, options: &toml::Table, secrets: &Secrets, secret_keys: &[&str], option_keys: &[&str]) -> bool {
    secret_keys.iter().all(|k| secrets.get(&format!("{id}.{k}")).is_some())
        && option_keys.iter().all(|k| !option_str(options, k).trim().is_empty())
}

pub struct Registry {
    uploaders: Vec<Arc<dyn Uploader>>,
}

impl Registry {
    pub fn new(custom: Vec<sxcu::CustomUploader>) -> Registry {
        let mut uploaders = builtin::all();
        for c in custom {
            let id = c.id();
            if uploaders.iter().any(|u| u.id() == id) {
                log::warn!("duplicate custom uploader {id:?} ignored");
                continue;
            }
            uploaders.push(Arc::new(c));
        }
        Registry { uploaders }
    }

    /// Built-ins plus every `*.sxcu` in the custom uploaders directory.
    pub fn load_default() -> Registry {
        Registry::new(sxcu::load_dir(&captare_core::paths::custom_uploaders_dir()))
    }

    /// [`load_default`](Self::load_default) plus the extra accounts kept in `config`
    /// (uploader tables named `<id>@<account>`, see [`accounts`]).
    pub fn load(config: &captare_core::config::Config) -> Registry {
        let mut r = Registry::load_default();
        r.add_accounts(config.uploaders.keys().map(String::as_str));
        r
    }

    /// Add an [`accounts::AccountUploader`] for every `<id>@<name>` whose base uploader
    /// exists and has settings (others are ignored).
    pub fn add_accounts<'a>(&mut self, ids: impl IntoIterator<Item = &'a str>) {
        for id in ids {
            let Some((base, name)) = accounts::split(id) else { continue };
            if self.get(id).is_some() {
                continue;
            }
            if let Err(e) = accounts::check_name(name) {
                log::warn!("account {id:?} ignored: {e:#}");
                continue;
            }
            if let Some(b) = self.uploaders.iter().find(|u| u.id() == base).cloned()
                && !b.fields().is_empty()
            {
                self.uploaders.push(Arc::new(accounts::AccountUploader { base: b, name: name.to_string() }));
            } else {
                log::debug!("account {id:?} ignored: no destination {base:?} with settings");
            }
        }
    }

    /// The extra accounts of `base`, as (account id, account name).
    pub fn accounts_of(&self, base: &str) -> Vec<(String, String)> {
        self.uploaders
            .iter()
            .filter_map(|u| {
                let (b, n) = u.account()?;
                (b == base).then(|| (u.id(), n))
            })
            .collect()
    }

    pub fn get(&self, id: &str) -> Option<Arc<dyn Uploader>> {
        self.uploaders.iter().find(|u| u.id() == id).cloned()
    }

    /// Every share target: the built-in services, then custom URL sharing services.
    pub fn share_targets(&self) -> Vec<ShareTarget> {
        let mut v: Vec<ShareTarget> = share::services().into_iter().map(|s| ShareTarget { id: s.id.to_string(), name: s.name.to_string() }).collect();
        v.extend(self.uploaders.iter().filter(|u| u.is_url_sharing()).map(|u| ShareTarget { id: u.id(), name: u.name() }));
        v
    }

    pub fn list(&self, kind: DataKind) -> Vec<Arc<dyn Uploader>> {
        self.uploaders.iter().filter(|u| u.kinds().contains(&kind)).cloned().collect()
    }

    pub fn all(&self) -> Vec<Arc<dyn Uploader>> {
        self.uploaders.clone()
    }
}

/// Upload `data` with the uploader `id`.
pub fn upload(registry: &Registry, id: &str, ctx: &UploadContext, data: &UploadData) -> Result<UploadResult> {
    check_enabled(id, ctx)?;
    let start = std::time::Instant::now();
    let kind = data.kind();
    let size = data.len().map_or("unknown size".to_string(), |n| format!("{n} bytes"));
    match data {
        // The "name" of a link is the link itself.
        UploadData::Url(_) => log::info!("{id}: starting with a link ({size})"),
        _ => log::info!("{id}: starting with {} ({kind:?}, {}, {size})", data.name(), data.mime()),
    }
    let r = upload_inner(registry, id, ctx, data).map_err(|e| after_cancel(e, ctx.cancel));
    let ms = start.elapsed().as_millis();
    match &r {
        Ok(r) => {
            let got: Vec<&str> = [("link", &r.url), ("thumbnail link", &r.thumbnail_url), ("deletion link", &r.deletion_url), ("short link", &r.short_url)]
                .into_iter()
                .filter_map(|(what, link)| link.as_deref().is_some_and(|l| !l.is_empty()).then_some(what))
                .collect();
            let got = if got.is_empty() { "no link".to_string() } else { got.join(", ") };
            let stored = r.remote_name.as_deref().map(|n| format!(", stored as {n}")).unwrap_or_default();
            log::info!("{id}: uploaded in {ms} ms, got {got}{stored}");
            if !r.updated_secrets.is_empty() {
                let keys: Vec<&str> = r.updated_secrets.iter().map(|(k, _)| k.as_str()).collect();
                log::debug!("{id}: changed values to save: {}", keys.join(", "));
            }
        }
        Err(e) if is_cancelled(e) || ctx.cancel.load(std::sync::atomic::Ordering::Relaxed) => log::info!("{id}: upload cancelled after {ms} ms"),
        // Also reported to the user by the caller (secrets already taken out).
        Err(e) => log::warn!("{id}: upload failed after {ms} ms: {e:#}"),
    }
    r
}

fn upload_inner(registry: &Registry, id: &str, ctx: &UploadContext, data: &UploadData) -> Result<UploadResult> {
    let up = registry.get(id).ok_or_else(|| Refused(format!("Captare has no destination {id:?}: choose another one where it is set (Destination Settings, or Task Settings for a file type or workflow)")))?;
    // "Allow Insecure HTTP" is for destinations without credentials (old shorteners):
    // a saved password, key or token never goes out over plain http to the internet
    // (local hosts are always allowed, see `http::is_local_host`).
    let strict;
    let guarded;
    let ctx = if ctx.settings.allow_insecure_http && ctx.secrets.has_any_for(id) {
        log::debug!("{id}: plain http is off despite \"Allow Insecure HTTP\", it has saved credentials");
        strict = UploadSettings { allow_insecure_http: false, ..ctx.settings.clone() };
        guarded = UploadContext { settings: &strict, ..*ctx };
        &guarded
    } else {
        ctx
    };
    if !up.is_configured(ctx.options, ctx.secrets) {
        return Err(Refused(format!("uploader \"{}\" is not configured - open its settings first", up.name())).into());
    }
    let kinds = up.kinds();
    let kind = data.kind();
    let ok = kinds.contains(&kind)
        || (matches!(kind, DataKind::Image | DataKind::Text) && kinds.contains(&DataKind::File));
    if !ok {
        return Err(Refused(format!("\"{}\" cannot upload {:?} data", up.name(), kind)).into());
    }
    if data.is_empty() {
        return Err(Refused("nothing to upload (empty data)".into()).into());
    }
    let renamed;
    let data = if ctx.settings.random_file_name && !matches!(data, UploadData::Url(_)) {
        renamed = data.with_random_name();
        log::debug!("{id}: random file name {}", renamed.name());
        &renamed
    } else {
        data
    };
    let mut r = up.upload(ctx, data).map_err(|e| hide_secrets(e, ctx.secrets, id))?;
    if r.host.is_empty() {
        r.host = up.name();
    }
    r.uploader = id.to_string();
    // Uploaders that pick another name (a free "name (2).png") say so themselves.
    if r.remote_name.is_none() && !matches!(data, UploadData::Url(_)) {
        r.remote_name = Some(captare_core::fsutil::sanitize_file_name(data.name()));
    }
    check_links(&mut r, up.as_ref(), kind)?;
    if let Some(w) = r.warning.take() {
        let w = format!("{:#}", hide_secrets(anyhow!(w), ctx.secrets, id));
        log::warn!("uploaded to {id}, but {w}");
        r.warning = Some(w);
    }
    Ok(r)
}

/// Keep only usable links. The main link is the upload's result, so a bad one is an error,
/// except where the file is stored for certain and the link is put together from the
/// user's settings. Any other bad link is dropped: the file is uploaded by now, and an
/// error would send it again.
fn check_links(r: &mut UploadResult, up: &dyn Uploader, kind: DataKind) -> Result<()> {
    let id = up.account().map(|(base, _)| base).unwrap_or_else(|| up.id());
    let storage = id == "smb" || browse::supports_browse(&id);
    let mut bad = Vec::new();
    for (what, link, required) in [
        ("link", &mut r.url, !storage),
        ("thumbnail link", &mut r.thumbnail_url, false),
        ("deletion link", &mut r.deletion_url, false),
        ("short link", &mut r.short_url, kind == DataKind::Url),
    ] {
        // "Browser protocol" of an FTP server can be ftp(s).
        let ftp = id == "ftp" && what == "link";
        match link.as_deref().map(|u| check_result_url(u, ftp)) {
            // The upload went through: this must not be tried again.
            Some(Err(e)) if required => return Err(UnusableAnswer::new(format!("{e:#}"), &r.response).into()),
            Some(Err(e)) => {
                *link = None;
                bad.push((what, e));
            }
            _ => {}
        }
    }
    for (what, e) in bad {
        r.warn(&format!("the {what} is unusable"), &e);
    }
    Ok(())
}

/// Share `url` with the custom URL sharing service `id`. Returns the server's answer.
pub fn share_custom(registry: &Registry, id: &str, ctx: &UploadContext, url: &str) -> Result<String> {
    check_enabled(id, ctx)?;
    http::check_url(url, true).map_err(|e| anyhow!("cannot share: {e}"))?;
    let up = registry.get(id).filter(|u| u.is_url_sharing()).ok_or_else(|| anyhow!("unknown share service {id:?}"))?;
    // Same rule as uploads: saved credentials never go out over plain http.
    let strict;
    let guarded;
    let ctx = if ctx.settings.allow_insecure_http && ctx.secrets.has_any_for(id) {
        log::debug!("{id}: plain http is off despite \"Allow Insecure HTTP\", it has saved credentials");
        strict = UploadSettings { allow_insecure_http: false, ..ctx.settings.clone() };
        guarded = UploadContext { settings: &strict, ..*ctx };
        &guarded
    } else {
        ctx
    };
    if !up.is_configured(ctx.options, ctx.secrets) {
        bail!("share service \"{}\" is not configured - open its settings first", up.name());
    }
    let start = std::time::Instant::now();
    log::info!("{id}: sharing a link ({} bytes)", url.len());
    let r = up.share(ctx, url).map_err(|e| hide_secrets(e, ctx.secrets, id));
    let ms = start.elapsed().as_millis();
    match &r {
        Ok(answer) => log::info!("{id}: link shared in {ms} ms ({} bytes of answer)", answer.len()),
        Err(e) => log::warn!("{id}: sharing failed after {ms} ms: {e:#}"),
    }
    r
}

/// A short link and what is needed to manage it later.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ShortLink {
    pub url: String,
    /// The shortener that made it.
    pub uploader: String,
    pub handle: remote::Handle,
}

/// Shorten `url` with the shortener `id`, keeping what it needs to delete the link or count its
/// clicks.
pub fn shorten_link(registry: &Registry, id: &str, ctx: &UploadContext, url: &str) -> Result<ShortLink> {
    http::check_url(url, true).map_err(|e| anyhow!("cannot shorten: {e}"))?;
    let r = upload(registry, id, ctx, &UploadData::Url(url.to_string()))?;
    let link = r.short_url.or(r.url).filter(|s| !s.is_empty()).ok_or_else(|| anyhow!("shortener returned no URL"))?;
    Ok(ShortLink { url: link, uploader: r.uploader, handle: r.handle })
}

/// An upload stopped by its cancel flag ("Stop all uploads") ends in whatever error the
/// interrupted step gives (a broken connection, an FTP or SMB write error, a half-read
/// answer): report it as [`Cancelled`], so it is neither tried again nor shown as a failure.
/// An unusable answer stays what it is: the file may be stored, and the user should know.
fn after_cancel(e: anyhow::Error, cancel: &std::sync::atomic::AtomicBool) -> anyhow::Error {
    if cancel.load(std::sync::atomic::Ordering::Relaxed) && !is_cancelled(&e) && !is_unusable_answer(&e) {
        log::debug!("error after the upload was stopped: {e:#}");
        return Cancelled("upload cancelled").into();
    }
    e
}

/// Some servers echo the request (tokens, passwords, form fields) in their error bodies,
/// which end up in notifications and logs: blank out the destination's own secrets.
pub(crate) fn hide_secrets(e: anyhow::Error, secrets: &Secrets, id: &str) -> anyhow::Error {
    if is_cancelled(&e) {
        return e;
    }
    let msg = format!("{e:#}");
    let mut out = msg.clone();
    for (k, v) in &secrets.values {
        if v.len() >= 4 && k.strip_prefix(id).is_some_and(|rest| rest.starts_with('.')) {
            out = out.replace(v.as_str(), "[hidden]");
        }
    }
    if out == msg {
        return e;
    }
    // Keep the kind of error, which decides about retries and fallbacks.
    if is_unusable_answer(&e) {
        return UnusableAnswer { message: out, response: String::new() }.into();
    }
    if is_refused(&e) {
        return Refused(out).into();
    }
    if e.is::<UploadsDisabled>() {
        return UploadsDisabled.into();
    }
    if e.is::<NoUploader>() {
        return NoUploader.into();
    }
    if let Some(s) = e.downcast_ref::<HttpStatus>() {
        return HttpStatus { status: s.status, message: out }.into();
    }
    anyhow!(out)
}

/// Returned URLs end up in the clipboard and the browser: only http(s) (and ftp(s) where
/// `ftp`), no control chars.
fn check_result_url(u: &str, ftp: bool) -> Result<()> {
    if u.is_empty() {
        return Ok(());
    }
    if u.chars().any(char::is_control) {
        bail!("server returned a malformed URL");
    }
    let parsed = url::Url::parse(u).map_err(|_| anyhow!("server returned an invalid URL: {}", http::snippet(u)))?;
    if !matches!(parsed.scheme(), "http" | "https") && !(ftp && matches!(parsed.scheme(), "ftp" | "ftps")) {
        bail!("server returned a non-web URL scheme {:?}", parsed.scheme());
    }
    Ok(())
}

fn random_name(original: &str) -> String {
    use rand::Rng;
    const ALNUM: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";
    let mut rng = rand::rng();
    let stem: String = (0..12).map(|_| ALNUM[rng.random_range(0..ALNUM.len())] as char).collect();
    match Path::new(original).extension() {
        Some(e) => format!("{stem}.{}", e.to_string_lossy()),
        None => stem,
    }
}

pub fn mime_for_path(path: &Path) -> &'static str {
    let ext = path.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    match ext.as_str() {
        "png" | "apng" => "image/png",
        "jpg" | "jpeg" | "jfif" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        "tif" | "tiff" => "image/tiff",
        "ico" => "image/x-icon",
        "svg" => "image/svg+xml",
        "avif" => "image/avif",
        "heic" => "image/heic",
        "jxl" => "image/jxl",
        "mp4" | "m4v" => "video/mp4",
        "webm" => "video/webm",
        "mkv" => "video/x-matroska",
        "mov" => "video/quicktime",
        "avi" => "video/x-msvideo",
        "mp3" => "audio/mpeg",
        "ogg" | "oga" => "audio/ogg",
        "opus" => "audio/opus",
        "wav" => "audio/wav",
        "flac" => "audio/flac",
        "m4a" => "audio/mp4",
        "txt" | "log" | "md" | "ini" | "cfg" | "conf" | "toml" | "yaml" | "yml" | "rs" | "py" | "sh" | "c" | "h"
        | "cpp" | "hpp" | "java" | "go" | "ts" | "tsx" | "jsx" => "text/plain",
        "csv" => "text/csv",
        "html" | "htm" => "text/html",
        "css" => "text/css",
        "js" | "mjs" => "text/javascript",
        "json" | "sxcu" => "application/json",
        "xml" => "application/xml",
        "pdf" => "application/pdf",
        "zip" => "application/zip",
        "7z" => "application/x-7z-compressed",
        "tar" => "application/x-tar",
        "gz" | "tgz" => "application/gzip",
        "xz" => "application/x-xz",
        "bz2" => "application/x-bzip2",
        "lz4" => "application/x-lz4",
        "lz" => "application/x-lzip",
        "zst" => "application/zstd",
        "rar" => "application/vnd.rar",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mime_and_kind() {
        assert_eq!(mime_for_path(Path::new("a/B.PNG")), "image/png");
        assert_eq!(UploadData::from_path("x.png").kind(), DataKind::Image);
        assert_eq!(UploadData::from_path("x.txt").kind(), DataKind::Text);
        assert_eq!(UploadData::from_path("x.zip").kind(), DataKind::File);
        assert!(random_name("a.png").ends_with(".png"));
    }

    #[test]
    fn result_url_check() {
        assert!(check_result_url("https://a.b/c", false).is_ok());
        let up = |id: &str| Registry::new(vec![]).get(id).unwrap();
        let res = |url: &str| UploadResult { url: Some(url.into()), deletion_url: Some("/delete/1".into()), ..Default::default() };
        // A bad deletion link never fails an upload that is stored by now.
        let mut r = res("https://a.b/c");
        check_links(&mut r, up("catbox").as_ref(), DataKind::File).unwrap();
        assert_eq!((r.url.as_deref(), &r.deletion_url), (Some("https://a.b/c"), &None));
        assert!(r.warning.is_some_and(|w| w.contains("deletion link")));
        // A host's bad main link does; one built from a storage's settings doesn't.
        assert!(check_links(&mut res("nope"), up("catbox").as_ref(), DataKind::File).is_err());
        let mut r = res("nope");
        check_links(&mut r, up("webdav").as_ref(), DataKind::File).unwrap();
        assert_eq!(r.url, None);
        let mut r = res("ftps://a.b/c");
        check_links(&mut r, up("ftp").as_ref(), DataKind::File).unwrap();
        assert_eq!(r.url.as_deref(), Some("ftps://a.b/c"));
        let mut short = UploadResult { short_url: Some("nope".into()), ..Default::default() };
        assert!(check_links(&mut short, up("is_gd").as_ref(), DataKind::Url).is_err(), "a shortener's link is its result");
        assert!(check_result_url("javascript:alert(1)", true).is_err());
        assert!(check_result_url("file:///etc/passwd", true).is_err());
        assert!(check_result_url("https://a.b/\nfoo", false).is_err());
        assert!(check_result_url("ftp://a.b/c", true).is_ok());
        assert!(check_result_url("ftp://a.b/c", false).is_err());
    }

    #[test]
    fn text_files_in_other_encodings() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("a.txt");
        let text = |b: &[u8]| {
            std::fs::write(&p, b).unwrap();
            UploadData::from_path(&p).text()
        };
        let utf16 = |bom: u16, f: fn(u16) -> [u8; 2]| std::iter::once(bom).chain("né €\r\n".encode_utf16()).flat_map(f).collect::<Vec<u8>>();
        assert_eq!(text("né €".as_bytes()).unwrap(), "né €");
        assert_eq!(text("\u{feff}né €".as_bytes()).unwrap(), "né €");
        assert_eq!(text(&utf16(0xfeff, u16::to_le_bytes)).unwrap(), "né €\r\n");
        assert_eq!(text(&utf16(0xfeff, u16::to_be_bytes)).unwrap(), "né €\r\n");
        assert_eq!(text(b"n\xe9 \x80 \x93x\x94").unwrap(), "né € “x”");
        assert!(text(b"\x89PNG\0\0\xff").is_err());
    }

    #[test]
    fn registry_contents() {
        let r = Registry::new(vec![]);
        for id in [
            "imgur", "catbox", "litterbox", "0x0", "uguu", "pomf", "imgbb", "s3", "webdav", "localhost", "gist",
            "pastebin", "paste_rs", "dpaste", "hastebin", "is_gd", "v_gd", "tinyurl", "dagd", "kutt", "yourls", "shlink",
            "imageshack", "flickr", "vgyme", "chevereto", "puush", "streamable", "sul", "imgfish",
            "pushbullet", "transfersh", "dropbox", "google_drive", "onedrive", "box", "mega", "youtube", "mediafire", "gcs", "azure",
            "b2", "ftp", "smb", "shared_folder", "seafile", "immich", "plik", "email", "paste_ee", "privatebin",
            "onetimesecret", "paste2", "upaste", "bitly", "polr", "zws", "turl", "qrnet", "vurl", "2gp",
        ] {
            assert!(r.get(id).is_some(), "missing {id}");
        }
        assert!(r.list(DataKind::Url).iter().any(|u| u.id() == "is_gd"));
        assert!(r.list(DataKind::Image).iter().any(|u| u.id() == "imgur"));
        // Ids are unique and every OAuth uploader exposes a sign-in field.
        let all = r.all();
        let mut ids: Vec<String> = all.iter().map(|u| u.id()).collect();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), all.len());
        for u in &all {
            if u.oauth().is_some() {
                assert!(u.fields().iter().any(|f| f.kind == FieldKind::OAuthSignIn), "{} lacks a sign-in field", u.id());
            }
        }
    }

    #[test]
    fn errors_hide_the_destinations_secrets() {
        let mut secrets = Secrets::default();
        secrets.set("imgur.token", "tok-123456");
        secrets.set("other.token", "zzz-999999");
        let e = super::hide_secrets(anyhow::anyhow!("HTTP 400: {{\"token\":\"tok-123456\",\"x\":\"zzz-999999\"}}"), &secrets, "imgur");
        let m = e.to_string();
        assert!(!m.contains("tok-123456") && m.contains("[hidden]"), "{m}");
        assert!(m.contains("zzz-999999"), "only this destination's secrets are known to be in the request");
    }

    #[test]
    fn redaction_preserves_non_retryable_error_kinds() {
        let mut secrets = Secrets::default();
        secrets.set("webdav.password", "pw-test");
        let e = super::hide_secrets(Refused("bad password pw-test".into()).into(), &secrets, "webdav");
        assert!(is_refused(&e) && !is_retryable(&e), "{e:#}");
        assert!(!e.to_string().contains("pw-test") && e.to_string().contains("[hidden]"), "{e}");
        let e = super::hide_secrets(UploadsDisabled.into(), &secrets, "webdav");
        assert!(is_disabled(&e) && !is_retryable(&e) && stops_fallbacks(&e), "{e:#}");
    }

    #[test]
    fn nothing_is_sent_while_uploads_are_disabled() {
        let (base, rx) = crate::mock::serve(1, |_| crate::mock::Reply { status: 201, headers: vec![], body: String::new() });
        let reg = Registry::new(vec![]);
        let options = toml::Table::from_iter([("url", base.as_str()), ("username", "bob"), ("path", "")].map(|(k, v)| (k.to_string(), v.into())));
        let mut secrets = Secrets::default();
        secrets.set("webdav.password", "pw-test");
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let progress = |_: u64, _: u64| {};
        let data = UploadData::Bytes { data: Arc::new(b"hello".to_vec()), name: "a.txt".into(), mime: "text/plain".into() };
        let off = UploadSettings { disabled: true, random_file_name: false, ..UploadSettings::default() };
        let ctx = UploadContext { options: &options, secrets: &secrets, settings: &off, progress: &progress, cancel: &cancel, interact: None };
        let e = upload(&reg, "webdav", &ctx, &data).unwrap_err();
        assert!(is_disabled(&e) && stops_fallbacks(&e), "{e:#}");
        assert!(is_disabled(&shorten_link(&reg, "isgd", &ctx, "https://example.com/").unwrap_err()));
        assert!(is_disabled(&share_custom(&reg, "anything", &ctx, "https://example.com/").unwrap_err()));
        assert!(is_disabled(&share::pushbullet_link(&off, "token", "https://example.com/", None).unwrap_err()));
        assert!(rx.recv_timeout(std::time::Duration::from_millis(200)).is_err(), "nothing reached the server");
        // Turned back on, the same upload goes out.
        let on = UploadSettings { disabled: false, ..off.clone() };
        let ctx = UploadContext { settings: &on, ..ctx };
        upload(&reg, "webdav", &ctx, &data).unwrap();
        assert!(rx.recv().unwrap().body == b"hello");
    }
}
