//! The browser extension: its files, telling the browsers about Captare, and the messages it
//! sends. The browser starts Captare itself for each one (native messaging), which hands it
//! to the running app; nothing listens for the browser, and only this extension may ask.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use serde::{Deserialize, Serialize};

use crate::command::Command;
use crate::i18n::tr;

/// Captare's name among the programs an extension may talk to.
#[cfg_attr(not(any(windows, target_os = "linux")), allow(dead_code))]
const HOST: &str = "io.github.captare.captare";
/// From the public key in the manifest.
const CHROMIUM_ID: &str = "omnhlbgopmbippenggdcngiohmjdiikn";
const FIREFOX_ID: &str = "browser@captare";
const MANIFEST: &str = include_str!("../../../packaging/browser/manifest.json");
const SCRIPT: &str = include_str!("../../../packaging/browser/background.js");
/// Browsers send no more than this in one message.
const MAX_MESSAGE: u32 = 64 << 20;

/// What the extension asks for.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "do", content = "value")]
pub enum Ask {
    /// Download the link and upload the file.
    UploadLink(String),
    UploadText(String),
    Shorten(String),
}

#[derive(Serialize)]
struct Answer {
    ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

/// Whether a browser started this program for the extension, going by its arguments.
pub fn asked(args: &[std::ffi::OsString]) -> bool {
    let is = |i: usize, s: &str| args.get(i).is_some_and(|a| a == s);
    is(1, &format!("chrome-extension://{CHROMIUM_ID}/")) || is(2, FIREFOX_ID)
}

/// Answer the browser until it closes the connection.
pub fn answer() -> anyhow::Result<()> {
    crate::i18n::set_language(&captare_core::Config::load().general.language);
    let (mut input, mut output) = (std::io::stdin().lock(), std::io::stdout().lock());
    while let Some(bytes) = read_message(&mut input)? {
        let r = serde_json::from_slice(&bytes).map_err(|_| anyhow::anyhow!("a message that isn't understood")).and_then(hand_over);
        if let Err(e) = &r {
            log::error!("from the browser: {e:#}");
        }
        let a = serde_json::to_vec(&Answer { ok: r.is_ok(), error: r.err().map(|e| format!("{e:#}")) })?;
        output.write_all(&(a.len() as u32).to_ne_bytes())?;
        output.write_all(&a)?;
        output.flush()?;
    }
    Ok(())
}

/// One message: its length in 4 bytes, then JSON. `None` at the end.
fn read_message(r: &mut impl Read) -> anyhow::Result<Option<Vec<u8>>> {
    let mut len = [0u8; 4];
    match r.read_exact(&mut len) {
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        r => r?,
    }
    let len = u32::from_ne_bytes(len);
    if len > MAX_MESSAGE {
        bail!("a message of {len} bytes from the browser is too long");
    }
    let mut bytes = Vec::new();
    if r.take(len as u64).read_to_end(&mut bytes)? < len as usize {
        bail!("the browser's message was cut off");
    }
    Ok(Some(bytes))
}

fn hand_over(ask: Ask) -> anyhow::Result<()> {
    let command = match ask {
        // A picture that is part of the page's own text.
        Ask::UploadLink(u) if u.get(..5).is_some_and(|p| p.eq_ignore_ascii_case("data:")) => {
            if captare_core::Config::load().upload.off() {
                bail!("{}", tr("Uploads are turned off"));
            }
            let (bytes, mime) = data_url(&u)?;
            if !mime.to_ascii_lowercase().starts_with("image/") {
                bail!("{}", tr("Only pictures can be sent from a data: link"));
            }
            Command::UploadPaths { paths: vec![crate::ui::tools::keep_download("image", &bytes, Some(&mime))?], workflow: None }
        }
        Ask::UploadLink(u) | Ask::Shorten(u) if !crate::pipeline::url_like(&u) => bail!("{}", tr("Only web links (http and https) can be sent to Captare")),
        ask => Command::FromBrowser { ask },
    };
    crate::ipc::send_starting(&command, false).map(|_| ())
}

/// The content of a `data:` address, and its type.
fn data_url(u: &str) -> anyhow::Result<(Vec<u8>, String)> {
    use base64::Engine;
    let rest = u.get(5..).filter(|_| u.get(..5).is_some_and(|p| p.eq_ignore_ascii_case("data:"))).context("not a data: address")?;
    let (head, body) = rest.split_once(',').context("not a data: address")?;
    let Some(mime) = head.len().checked_sub(7).filter(|&i| head.is_char_boundary(i) && head[i..].eq_ignore_ascii_case(";base64")).map(|i| &head[..i]) else {
        bail!("{}", tr("This picture can't be read from the page"));
    };
    let body: String = body.replace("%2B", "+").replace("%2F", "/").replace("%3D", "=").chars().filter(|c| !c.is_ascii_whitespace()).collect();
    let bytes = base64::engine::general_purpose::STANDARD.decode(body).context("the page's picture can't be read")?;
    Ok((bytes, mime.split(';').next().unwrap_or_default().to_string()))
}

/// The folder of the extension, which the browser loads it from.
pub fn folder() -> PathBuf {
    captare_core::paths::data_dir().join("browser-extension")
}

/// Whether this copy of Captare can be started by a browser (a Flatpak can't).
pub fn supported() -> bool {
    cfg!(any(windows, target_os = "linux")) && !captare_capture::portal::sandboxed()
}

/// Write the extension's files, where they changed.
fn write_extension(dir: &Path) -> anyhow::Result<()> {
    captare_core::fsutil::ensure_private_dir(&dir.join("_locales/en"))?;
    let texts = [
        ("about", tr("Upload pictures, links and text with the Captare app")),
        ("upload_media", tr("Upload with Captare")),
        ("upload_text", tr("Upload Text with Captare")),
        ("upload_link", tr("Upload Linked File with Captare")),
        ("shorten_link", tr("Shorten Link with Captare")),
        ("shorten_page", tr("Shorten Page Link with Captare")),
        ("not_found", tr("Captare was not found. Turn on Browser Extension in its settings again.")),
    ];
    let messages: serde_json::Map<_, _> = texts.into_iter().map(|(k, v)| (k.to_string(), serde_json::json!({"message": v}))).collect();
    let mut files = vec![
        ("manifest.json".to_string(), MANIFEST.as_bytes().to_vec()),
        ("background.js".into(), SCRIPT.as_bytes().to_vec()),
        ("_locales/en/messages.json".into(), serde_json::to_vec_pretty(&messages)?),
    ];
    for size in [16, 48, 128] {
        files.push((format!("icon-{size}.png"), captare_image::encode::encode_png(&crate::icon::draw(size, false))?));
    }
    for (name, bytes) in files {
        let path = dir.join(name);
        if std::fs::read(&path).ok().as_deref() != Some(&bytes) {
            captare_core::fsutil::atomic_write(&path, &bytes, 0o600)?;
        }
    }
    Ok(())
}

/// What tells a browser where Captare is, for the Chromium ones or Firefox.
#[cfg_attr(not(any(windows, target_os = "linux")), allow(dead_code))]
fn host_manifest(exe: &Path, firefox: bool) -> serde_json::Value {
    let mut m = serde_json::json!({ "name": HOST, "description": "Captare", "path": exe, "type": "stdio" });
    if firefox {
        m["allowed_extensions"] = serde_json::json!([FIREFOX_ID]);
    } else {
        m["allowed_origins"] = serde_json::json!([format!("chrome-extension://{CHROMIUM_ID}/")]);
    }
    m
}

/// Write the extension and tell the browsers where Captare is; or take that back.
pub fn set(on: bool) -> anyhow::Result<()> {
    let exe = captare_core::programs::current_exe()?;
    if on {
        write_extension(&folder()).with_context(|| format!("writing {}", folder().display()))?;
    }
    tell_browsers(on.then_some(exe.as_path()))
}

/// In the registry, under a scratch key for a copy with a test home.
#[cfg(windows)]
fn tell_browsers(exe: Option<&Path>) -> anyhow::Result<()> {
    let root = if captare_core::paths::is_test_copy() { "Software\\CaptareTest\\Browsers" } else { "Software" };
    for (browser, firefox) in [("Google\\Chrome", false), ("Chromium", false), ("Microsoft\\Edge", false), ("Mozilla", true)] {
        let key = format!("{root}\\{browser}\\NativeMessagingHosts\\{HOST}");
        let file = folder().with_file_name(if firefox { "browser-firefox.json" } else { "browser-chromium.json" });
        match exe {
            Some(exe) => {
                captare_core::fsutil::atomic_write(&file, &serde_json::to_vec_pretty(&host_manifest(exe, firefox))?, 0o600)?;
                captare_capture::shell::write_key(&key, &file.to_string_lossy())?;
            }
            None => captare_capture::shell::delete_key(&key)?,
        }
    }
    Ok(())
}

/// As a file in the folder of each browser that is there.
#[cfg(target_os = "linux")]
fn tell_browsers(exe: Option<&Path>) -> anyhow::Result<()> {
    let (config, home) = if captare_core::paths::is_test_copy() {
        let d = captare_core::paths::data_dir().join("browsers");
        (d.clone(), d)
    } else {
        let home = captare_core::fsutil::expand_home("~");
        (std::env::var_os("XDG_CONFIG_HOME").filter(|d| !d.is_empty()).map_or_else(|| home.join(".config"), PathBuf::from), home)
    };
    let chromium = ["google-chrome", "google-chrome-beta", "google-chrome-unstable", "chromium", "microsoft-edge", "BraveSoftware/Brave-Browser", "vivaldi", "opera"];
    let places = chromium.iter().map(|b| (config.join(b), "NativeMessagingHosts", false)).chain([(home.join(".mozilla"), "native-messaging-hosts", true)]);
    for (browser, sub, firefox) in places {
        let file = browser.join(sub).join(format!("{HOST}.json"));
        match exe {
            Some(exe) if browser.is_dir() => {
                captare_core::fsutil::ensure_dir(&browser.join(sub), 0o700)?;
                captare_core::fsutil::atomic_write(&file, &serde_json::to_vec_pretty(&host_manifest(exe, firefox))?, 0o600)?;
            }
            Some(_) => {}
            None => match std::fs::remove_file(&file) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e).with_context(|| format!("removing {}", file.display())),
                _ => {}
            },
        }
    }
    Ok(())
}

#[cfg(not(any(windows, target_os = "linux")))]
fn tell_browsers(_: Option<&Path>) -> anyhow::Result<()> {
    bail!("not on this system")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_id_is_the_keys() {
        use base64::Engine;
        use sha2::Digest;
        let m: serde_json::Value = serde_json::from_str(MANIFEST).unwrap();
        let key = base64::engine::general_purpose::STANDARD.decode(m["key"].as_str().unwrap()).unwrap();
        let id: String = sha2::Sha256::digest(key)[..16].iter().flat_map(|b| [b >> 4, b & 15]).map(|n| (b'a' + n) as char).collect();
        assert_eq!(id, CHROMIUM_ID);
        assert_eq!(m["browser_specific_settings"]["gecko"]["id"], FIREFOX_ID);
        assert!(SCRIPT.contains(HOST));
    }

    #[test]
    fn messages_are_read_whole() {
        let msg = br#"{"do":"shorten","value":"https://a.example/"}"#;
        let mut bytes = (msg.len() as u32).to_ne_bytes().to_vec();
        bytes.extend(msg);
        let mut r = &bytes[..];
        let got = read_message(&mut r).unwrap().unwrap();
        assert_eq!(serde_json::from_slice::<Ask>(&got).unwrap(), Ask::Shorten("https://a.example/".into()));
        assert!(read_message(&mut r).unwrap().is_none());
        assert!(read_message(&mut &bytes[..20]).is_err());
        assert!(read_message(&mut &u32::MAX.to_ne_bytes()[..]).is_err());
    }

    #[test]
    fn only_the_extension_is_answered() {
        let args = |v: &[&str]| v.iter().map(|s| s.into()).collect::<Vec<std::ffi::OsString>>();
        assert!(asked(&args(&["captare", "chrome-extension://omnhlbgopmbippenggdcngiohmjdiikn/", "--parent-window=0"])));
        assert!(asked(&args(&["captare", "/home/a/host.json", "browser@captare"])));
        assert!(!asked(&args(&["captare", "chrome-extension://aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa/"])));
        assert!(!asked(&args(&["captare", "upload", "a.png"])) && !asked(&args(&["captare"])));
    }

    #[test]
    fn pictures_in_the_page() {
        assert_eq!(data_url("data:image/png;base64,aGk%3D").unwrap(), (b"hi".to_vec(), "image/png".into()));
        assert!(data_url("data:text/plain,hi").is_err() && data_url("https://a.example").is_err());
        assert!(hand_over(Ask::Shorten("javascript:alert(1)".into())).is_err());
        assert!(hand_over(Ask::UploadLink("file:///etc/passwd".into())).is_err());
    }

    #[test]
    fn the_extension_is_written() {
        let d = tempfile::tempdir().unwrap();
        write_extension(d.path()).unwrap();
        write_extension(d.path()).unwrap();
        let m: serde_json::Value = serde_json::from_slice(&std::fs::read(d.path().join("_locales/en/messages.json")).unwrap()).unwrap();
        for key in ["upload_media", "upload_text", "upload_link", "shorten_link", "shorten_page", "not_found", "about"] {
            assert!(m[key]["message"].is_string(), "{key}");
        }
        assert!(d.path().join("icon-128.png").is_file());
    }
}
