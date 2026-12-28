//! Built-in destinations.

pub(crate) mod cloud;
pub(crate) mod ftp;
mod hosts;
mod hosts_extra;
mod mega;
mod network;
pub(crate) use network::smb_names;
pub(crate) mod selfhosted;
mod shorteners;
pub(crate) mod storage;
mod text;

#[cfg(test)]
mod mock_tests;

use std::sync::Arc;

use anyhow::{anyhow, Result};

use crate::http::Response;
use crate::{UploadResult, Uploader};

pub fn all() -> Vec<Arc<dyn Uploader>> {
    use shorteners::{Legacy, LegacyKind};
    vec![
        // Image / file hosts
        Arc::new(hosts::Imgur),
        Arc::new(hosts::Catbox),
        Arc::new(hosts::Litterbox),
        Arc::new(hosts::ZeroXZero),
        Arc::new(hosts::Uguu),
        Arc::new(hosts::Pomf),
        Arc::new(hosts::ImgBB),
        Arc::new(hosts_extra::ImageShack),
        Arc::new(hosts_extra::Flickr),
        Arc::new(hosts_extra::Vgyme),
        Arc::new(selfhosted::Chevereto),
        Arc::new(hosts_extra::Puush),
        Arc::new(hosts_extra::Streamable),
        Arc::new(hosts_extra::Sul),
        Arc::new(hosts_extra::ImgFish),
        Arc::new(hosts_extra::Lambda),
        Arc::new(hosts_extra::SendSpace),
        Arc::new(hosts_extra::Pushbullet),
        Arc::new(hosts_extra::TransferSh),
        // Cloud (OAuth)
        Arc::new(cloud::Dropbox),
        Arc::new(cloud::GoogleDrive),
        Arc::new(cloud::OneDrive),
        Arc::new(cloud::BoxCom),
        Arc::new(mega::Mega),
        Arc::new(cloud::YouTube),
        Arc::new(hosts_extra::MediaFire),
        // Object storage
        Arc::new(storage::S3),
        Arc::new(cloud::GoogleCloudStorage),
        Arc::new(selfhosted::Azure),
        Arc::new(selfhosted::BackblazeB2),
        // Self-hosted / network
        Arc::new(ftp::Ftp),
        Arc::new(network::Smb),
        Arc::new(network::shared_folder()),
        Arc::new(storage::localhost()),
        Arc::new(storage::WebDav),
        Arc::new(selfhosted::Seafile),
        Arc::new(selfhosted::Immich),
        Arc::new(selfhosted::Plik),
        Arc::new(network::Email),
        // Text
        Arc::new(text::Pastebin),
        Arc::new(text::Gist),
        Arc::new(text::PasteEe),
        Arc::new(text::PrivateBin),
        Arc::new(text::OneTimeSecret),
        Arc::new(text::Paste2),
        Arc::new(text::Upaste),
        Arc::new(text::Slexy),
        Arc::new(text::PasteRs),
        Arc::new(text::Dpaste),
        Arc::new(text::Hastebin),
        // URL shorteners
        Arc::new(shorteners::Bitly),
        Arc::new(shorteners::IsGd { id: "is_gd", host: "is.gd", name: "is.gd" }),
        Arc::new(shorteners::IsGd { id: "v_gd", host: "v.gd", name: "v.gd" }),
        Arc::new(shorteners::TinyUrl),
        Arc::new(shorteners::Dagd),
        Arc::new(shorteners::Kutt),
        Arc::new(shorteners::Yourls),
        Arc::new(shorteners::Shlink),
        Arc::new(shorteners::Polr),
        Arc::new(shorteners::ZeroWidth),
        Arc::new(Legacy { id: "turl", name: "turl.ca", endpoint: "http://turl.ca/api.php", param: "url", kind: LegacyKind::Turl }),
        Arc::new(Legacy { id: "qrnet", name: "qr.net", endpoint: "http://qr.net/api/short", param: "longurl", kind: LegacyKind::QrNetJson }),
        Arc::new(Legacy { id: "vurl", name: "vurl.com", endpoint: "http://vurl.com/api.php", param: "url", kind: LegacyKind::Plain }),
        Arc::new(Legacy { id: "2gp", name: "2.gp", endpoint: "http://2.gp/api/short", param: "longurl", kind: LegacyKind::QrNetJson }),
    ]
}

/// A response whose body is the URL (catbox, 0x0, paste.rs, …).
pub(crate) fn plain_url(host: &str, resp: Response) -> Result<UploadResult> {
    let resp = resp.error_for_status()?;
    let url = resp.body.trim().to_string();
    if !(url.starts_with("https://") || url.starts_with("http://")) {
        return Err(resp.unusable(format!("{host} returned an unexpected response")));
    }
    Ok(UploadResult::with_url(host, url, &resp.body))
}

/// Trim a configured instance URL (`https://kutt.example/` → `https://kutt.example`).
pub(crate) fn base(u: &str) -> String {
    u.trim().trim_end_matches('/').to_string()
}

pub(crate) fn json_str<'a>(v: &'a serde_json::Value, path: &[&str]) -> Option<&'a str> {
    let mut cur = v;
    for p in path {
        cur = match p.parse::<usize>() {
            Ok(i) => cur.get(i)?,
            Err(_) => cur.get(p)?,
        };
    }
    cur.as_str()
}

/// The stored copy must not be smaller than what was sent: a transfer that was cut short
/// (a full disk, a connection lost at the end) is an error, so it is sent again instead
/// of counting as uploaded. `stored`: the size the service reports (`None`: it doesn't).
/// Larger is fine: OneDrive adds its own data to Office files.
pub(crate) fn check_stored(service: &str, sent: Option<u64>, stored: Option<u64>) -> Result<()> {
    let (Some(sent), Some(stored)) = (sent, stored) else { return Ok(()) };
    if stored < sent {
        return Err(anyhow!("{service} kept only {stored} of {sent} bytes"));
    }
    log::debug!("{service}: the stored copy has all {sent} bytes");
    Ok(())
}

/// The error of a service that answered `status`: refusals (4xx) are final, a busy or broken
/// server is asked again (see [`crate::is_retryable`]).
pub(crate) fn failed(status: u16, message: String) -> anyhow::Error {
    crate::HttpStatus { status, message }.into()
}

/// A checksum in a service's JSON answer, in hex or base64.
pub(crate) fn json_hash(v: &serde_json::Value) -> Option<Vec<u8>> {
    use base64::Engine;
    let s = v.as_str()?;
    if s.len() >= 32 && s.len().is_multiple_of(2) && s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return hex::decode(s).ok();
    }
    base64::engine::general_purpose::STANDARD.decode(s).ok().filter(|h| !h.is_empty())
}

/// A size in a service's JSON answer: a number, or a number as text.
pub(crate) fn json_size(v: &serde_json::Value) -> Option<u64> {
    v.as_u64().or_else(|| v.as_str().and_then(|s| s.parse().ok()))
}

fn short_hash(parts: &[&str]) -> String {
    crate::sigv4::sha256_hex(parts.join("\0").as_bytes())[..16].to_string()
}

/// Remembers which login (server, username, password) a token was obtained with; kept as
/// the secret `<id>.login` next to the token.
pub(crate) fn login_mark(token: &str, login: &[&str]) -> String {
    format!("{}.{}", short_hash(&[token]), short_hash(login))
}

/// Whether `token` came from another login than `login`: the username or password was
/// changed since. A token the user typed in has no mark, or the mark of another token.
pub(crate) fn from_other_login(mark: Option<&str>, token: &str, login: &[&str]) -> bool {
    mark.and_then(|m| m.split_once('.')).is_some_and(|(t, l)| t == short_hash(&[token]) && l != short_hash(login))
}

pub(crate) fn need<'a>(v: Option<&'a str>, what: &str) -> Result<&'a str> {
    v.filter(|s| !s.trim().is_empty()).ok_or_else(|| anyhow!("{what} is not set"))
}
