//! URL sharing services (ShareX "URL sharing services").
//!
//! ShareX's StumbleUpon and Delicious services are omitted: both shut down.

use crate::http::pct;

/// A sharing service for menus.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShareService {
    pub id: &'static str,
    pub name: &'static str,
}

/// Every supported service. `pushbullet` pushes through the API (see [`pushbullet_link`]);
/// the rest open a share page in the browser via [`share_url`].
pub fn services() -> Vec<ShareService> {
    let mut v: Vec<ShareService> = SERVICES.iter().map(|(id, name)| ShareService { id, name }).collect();
    v.push(ShareService { id: "pushbullet", name: "Pushbullet" });
    v
}

/// Push a link to Pushbullet (ShareX's Pushbullet sharing service).
pub fn pushbullet_link(settings: &captare_core::config::UploadSettings, token: &str, url: &str, device_iden: Option<&str>) -> anyhow::Result<()> {
    if settings.off() {
        return Err(crate::UploadsDisabled.into());
    }
    let mut body = serde_json::json!({"type": "link", "title": "Captare", "url": url});
    if let Some(d) = device_iden.filter(|d| !d.trim().is_empty()) {
        body["device_iden"] = d.trim().into();
    }
    log::debug!("pushbullet: pushing a link to {}", if body.get("device_iden").is_some() { "one device" } else { "all devices" });
    let http = crate::http::Http::new(settings)?;
    static NOOP: fn(u64, u64) = |_, _| {};
    let cancel = std::sync::atomic::AtomicBool::new(false);
    http.send(
        crate::http::Request::post("https://api.pushbullet.com/v2/pushes").header("Access-Token", token).json(&body),
        &crate::http::Monitor { progress: &NOOP, cancel: &cancel },
    )?
    .error_for_status()?;
    log::info!("pushbullet: link pushed");
    Ok(())
}

/// All supported services, for menus. `mastodon:<instance>` takes an instance host.
pub const SERVICES: &[(&str, &str)] = &[
    ("email", "Email"),
    ("x", "X (Twitter)"),
    ("facebook", "Facebook"),
    ("reddit", "Reddit"),
    ("linkedin", "LinkedIn"),
    ("pinterest", "Pinterest"),
    ("tumblr", "Tumblr"),
    ("vk", "VK"),
    ("telegram", "Telegram"),
    ("whatsapp", "WhatsApp"),
    ("bluesky", "Bluesky"),
    ("mastodon:mastodon.social", "Mastodon"),
    ("google_lens", "Google Lens (search by image)"),
    ("bing_visual_search", "Bing Visual Search"),
];

/// Build a share-intent URL for `url` on `service`. Returns `None` for unknown services,
/// invalid Mastodon instances, or a `url` that is not http(s).
pub fn share_url(service: &str, url: &str) -> Option<String> {
    let parsed = url::Url::parse(url).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return None;
    }
    let u = pct(url);
    let s = service.trim().to_ascii_lowercase();
    if let Some(instance) = s.strip_prefix("mastodon:") {
        let host = instance.trim().trim_start_matches("https://").trim_end_matches('/');
        let valid = !host.is_empty()
            && host.len() <= 253
            && host.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.')
            && url::Url::parse(&format!("https://{host}/")).ok().and_then(|x| x.host_str().map(|h| h == host)) == Some(true);
        return valid.then(|| format!("https://{host}/share?text={u}"));
    }
    Some(match s.as_str() {
        "email" | "mail" => format!("mailto:?body={u}"),
        "twitter" | "x" => format!("https://x.com/intent/post?url={u}"),
        "facebook" => format!("https://www.facebook.com/sharer/sharer.php?u={u}"),
        "reddit" => format!("https://www.reddit.com/submit?url={u}"),
        "linkedin" => format!("https://www.linkedin.com/sharing/share-offsite/?url={u}"),
        "pinterest" => format!("https://pinterest.com/pin/create/button/?url={u}&media={u}"),
        "tumblr" => format!("https://www.tumblr.com/widgets/share/tool?canonicalUrl={u}"),
        "vk" => format!("https://vk.com/share.php?url={u}"),
        "telegram" => format!("https://t.me/share/url?url={u}"),
        "whatsapp" => format!("https://wa.me/?text={u}"),
        "bluesky" => format!("https://bsky.app/intent/compose?text={u}"),
        "google_lens" | "google_image_search" => format!("https://lens.google.com/uploadbyurl?url={u}"),
        "bing_visual_search" | "bing" => format!("https://www.bing.com/images/search?view=detailv2&iss=sbi&form=SBIVSP&sbisrc=UrlPaste&q=imgurl:{u}"),
        _ => return None,
    })
}

/// Build a share URL from a user-defined template (e.g. `https://example.com/share?u={url}`
/// or `https://example.com/share?u=$url$`). Both the template and `url` must use `http`/`https`.
pub fn share_custom(template: &str, url: &str) -> Option<String> {
    let tmpl = template.trim();
    if tmpl.is_empty() || (!tmpl.contains("{url}") && !tmpl.contains("$url$")) {
        return None;
    }
    let parsed_url = url::Url::parse(url).ok()?;
    if !matches!(parsed_url.scheme(), "http" | "https") {
        return None;
    }
    let encoded = pct(url);
    let out = tmpl.replace("{url}", &encoded).replace("$url$", &encoded);
    let parsed_out = url::Url::parse(&out).ok()?;
    matches!(parsed_out.scheme(), "http" | "https").then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn custom_share_template() {
        assert_eq!(
            share_custom("https://share.example/post?u={url}", "https://i.example/a b.png").unwrap(),
            "https://share.example/post?u=https%3A%2F%2Fi.example%2Fa%20b.png"
        );
        assert_eq!(
            share_custom("https://share.example/post?u=$url$", "https://i.example/x.png").unwrap(),
            "https://share.example/post?u=https%3A%2F%2Fi.example%2Fx.png"
        );
        assert!(share_custom("javascript:alert({url})", "https://i.example/x.png").is_none());
        assert!(share_custom("https://share.example/no-placeholder", "https://i.example/x.png").is_none());
        assert!(share_custom("https://share.example/?u={url}", "javascript:alert(1)").is_none());
    }

    #[test]
    fn encodes() {
        let u = "https://i.example/a b.png?x=1&y=2#f";
        assert_eq!(
            share_url("x", u).unwrap(),
            "https://x.com/intent/post?url=https%3A%2F%2Fi.example%2Fa%20b.png%3Fx%3D1%26y%3D2%23f"
        );
        assert_eq!(share_url("email", "https://a.b/").unwrap(), "mailto:?body=https%3A%2F%2Fa.b%2F");
        assert_eq!(share_url("mastodon:fosstodon.org", "https://a.b/").unwrap(), "https://fosstodon.org/share?text=https%3A%2F%2Fa.b%2F");
        assert!(share_url("mastodon:evil.com/phish?", "https://a.b/").is_none());
        assert!(share_url("mastodon:", "https://a.b/").is_none());
        assert!(share_url("myspace", "https://a.b/").is_none());
        assert!(share_url("x", "javascript:alert(1)").is_none());
        for (id, _) in SERVICES {
            assert!(share_url(id, "https://a.b/").is_some(), "{id}");
        }
    }
}
