//! What is copied, opened and shown after an upload (ShareX's clipboard content format,
//! open URL format and notification format), the ready-made link formats (Markdown,
//! HTML, forum code, wiki, linked thumbnails, local paths) and the rules applied to a
//! new link first (rewrite with a regular expression, force https).
//!
//! Variables, replaced in one pass so a value is never expanded again: `$result` (the
//! short link, else the link, else the file's path), `$url`, `$shorturl`,
//! `$thumbnailurl`, `$deletionurl`, `$filepath`, `$filename`, `$filenamenoext`,
//! `$folderpath`, `$foldername`, `$uploadtime`, `$$` for a dollar sign. The date and
//! name codes of file names (`%y`, `%mo`, `%d`, …) work too, and `%n` is a new line.

use std::path::{Path, PathBuf};

use chrono::{DateTime, Local};
use serde::{Deserialize, Serialize};

use crate::naming::{self, NameContext};

/// The values a format can use.
#[derive(Debug, Clone, Default)]
pub struct ResultVars {
    pub url: Option<String>,
    pub short_url: Option<String>,
    pub thumbnail_url: Option<String>,
    pub deletion_url: Option<String>,
    pub file: Option<PathBuf>,
    /// The name when there is no local file (a file kept only at a destination).
    pub file_name: Option<String>,
    pub upload_time: Option<DateTime<Local>>,
}

impl ResultVars {
    /// The short link, else the link, else the file's path.
    pub fn result(&self) -> String {
        self.short_url.clone().or_else(|| self.url.clone()).or_else(|| self.file.as_ref().map(|f| f.display().to_string())).unwrap_or_default()
    }

    fn file_name(&self) -> String {
        self.file.as_deref().and_then(Path::file_name).map(|n| n.to_string_lossy().into_owned()).or_else(|| self.file_name.clone()).unwrap_or_default()
    }

    fn get(&self, name: &str) -> Option<String> {
        let path = |p: Option<&Path>| p.map(|p| p.display().to_string()).unwrap_or_default();
        Some(match name {
            "result" => self.result(),
            "url" => self.url.clone().unwrap_or_default(),
            "shorturl" => self.short_url.clone().unwrap_or_default(),
            "thumbnailurl" => self.thumbnail_url.clone().unwrap_or_default(),
            "deletionurl" => self.deletion_url.clone().unwrap_or_default(),
            "filepath" => path(self.file.as_deref()),
            "filename" => self.file_name(),
            "filenamenoext" => {
                let n = self.file_name();
                match n.rsplit_once('.') {
                    Some((stem, _)) if !stem.is_empty() => stem.to_string(),
                    _ => n,
                }
            }
            "folderpath" => path(self.file.as_deref().and_then(Path::parent)),
            "foldername" => self.file.as_deref().and_then(Path::parent).and_then(Path::file_name).map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
            "uploadtime" => self.upload_time.unwrap_or_else(Local::now).format("%Y-%m-%d %H:%M:%S").to_string(),
            _ => return None,
        })
    }
}

/// Variable names, longest first (`$filenamenoext` before `$filename`).
pub const VARIABLES: &[&str] = &["filenamenoext", "thumbnailurl", "deletionurl", "foldername", "folderpath", "uploadtime", "shorturl", "filepath", "filename", "result", "url"];

/// Fill in `format`. Unknown `$names` stay as they are.
pub fn expand(format: &str, vars: &ResultVars) -> String {
    // Date codes first, on the format only (a value is never expanded): `%n` is kept
    // aside so the file-name expansion leaves it alone.
    const NL: char = '\u{1}';
    let mut t = String::with_capacity(format.len());
    let mut chars = format.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '%' {
            match chars.peek() {
                Some('%') => {
                    chars.next();
                    t.push_str("%%");
                    continue;
                }
                Some('n') => {
                    chars.next();
                    t.push(NL);
                    continue;
                }
                _ => {}
            }
        }
        t.push(c);
    }
    let t = if t.contains('%') { naming::expand(&t, &NameContext::default()) } else { t };
    let t = t.replace(NL, "\n");
    // Then the variables, in one pass.
    let mut out = String::with_capacity(t.len() + 64);
    let mut rest = t.as_str();
    'outer: while let Some(pos) = rest.find('$') {
        out.push_str(&rest[..pos]);
        rest = &rest[pos + 1..];
        if let Some(r) = rest.strip_prefix('$') {
            out.push('$');
            rest = r;
            continue;
        }
        let lower = rest.to_ascii_lowercase();
        for name in VARIABLES {
            if lower.starts_with(name) {
                out.push_str(&vars.get(name).unwrap_or_default());
                rest = &rest[name.len()..];
                continue 'outer;
            }
        }
        out.push('$');
    }
    out.push_str(rest);
    out
}

/// One of the ready-made link formats (ShareX's link formats, plus Markdown).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkFormat {
    Url,
    ShortUrl,
    ThumbnailUrl,
    DeletionUrl,
    MarkdownLink,
    MarkdownImage,
    MarkdownLinkedThumbnail,
    HtmlLink,
    HtmlImage,
    HtmlLinkedThumbnail,
    ForumLink,
    ForumImage,
    ForumLinkedThumbnail,
    WikiImage,
    WikiLinkedThumbnail,
    LocalPath,
    LocalPathUri,
}

impl LinkFormat {
    pub const ALL: [LinkFormat; 17] = [
        LinkFormat::Url,
        LinkFormat::ShortUrl,
        LinkFormat::ThumbnailUrl,
        LinkFormat::DeletionUrl,
        LinkFormat::MarkdownLink,
        LinkFormat::MarkdownImage,
        LinkFormat::MarkdownLinkedThumbnail,
        LinkFormat::HtmlLink,
        LinkFormat::HtmlImage,
        LinkFormat::HtmlLinkedThumbnail,
        LinkFormat::ForumLink,
        LinkFormat::ForumImage,
        LinkFormat::ForumLinkedThumbnail,
        LinkFormat::WikiImage,
        LinkFormat::WikiLinkedThumbnail,
        LinkFormat::LocalPath,
        LinkFormat::LocalPathUri,
    ];

    pub fn label(self) -> &'static str {
        match self {
            LinkFormat::Url => "Link",
            LinkFormat::ShortUrl => "Short Link",
            LinkFormat::ThumbnailUrl => "Thumbnail Link",
            LinkFormat::DeletionUrl => "Deletion Link",
            LinkFormat::MarkdownLink => "Markdown Link",
            LinkFormat::MarkdownImage => "Markdown Image",
            LinkFormat::MarkdownLinkedThumbnail => "Markdown Linked Thumbnail",
            LinkFormat::HtmlLink => "HTML Link",
            LinkFormat::HtmlImage => "HTML Image",
            LinkFormat::HtmlLinkedThumbnail => "HTML Linked Thumbnail",
            LinkFormat::ForumLink => "Forum (BBCode) Link",
            LinkFormat::ForumImage => "Forum (BBCode) Image",
            LinkFormat::ForumLinkedThumbnail => "Forum (BBCode) Linked Thumbnail",
            LinkFormat::WikiImage => "Wiki Image",
            LinkFormat::WikiLinkedThumbnail => "Wiki Linked Thumbnail",
            LinkFormat::LocalPath => "File Path",
            LinkFormat::LocalPathUri => "File URI",
        }
    }

    /// The text, or `None` when what it needs is missing (an image format for a file
    /// that is not an image, a thumbnail format without a thumbnail).
    pub fn render(self, v: &ResultVars, is_image: bool) -> Option<String> {
        let url = v.url.clone().filter(|s| !s.is_empty());
        let thumb = v.thumbnail_url.clone().filter(|s| !s.is_empty());
        let name = {
            let n = v.file_name();
            if n.is_empty() { url.as_deref().and_then(|u| u.rsplit('/').next()).unwrap_or("link").to_string() } else { n }
        };
        let md = name.replace('\\', "\\\\").replace('[', "\\[").replace(']', "\\]");
        let image = |u: Option<String>| u.filter(|_| is_image);
        Some(match self {
            LinkFormat::Url => url?,
            LinkFormat::ShortUrl => v.short_url.clone().filter(|s| !s.is_empty())?,
            LinkFormat::ThumbnailUrl => thumb?,
            LinkFormat::DeletionUrl => v.deletion_url.clone().filter(|s| !s.is_empty())?,
            LinkFormat::MarkdownLink => format!("[{md}]({})", url?),
            LinkFormat::MarkdownImage => format!("![{md}]({})", image(url)?),
            LinkFormat::MarkdownLinkedThumbnail => format!("[![{md}]({})]({})", thumb?, url?),
            LinkFormat::HtmlLink => format!("<a href=\"{}\">{}</a>", html(&url?), html(&name)),
            LinkFormat::HtmlImage => format!("<img src=\"{}\" alt=\"{}\">", html(&image(url)?), html(&name)),
            LinkFormat::HtmlLinkedThumbnail => format!("<a href=\"{}\"><img src=\"{}\" alt=\"{}\"></a>", html(&url?), html(&thumb?), html(&name)),
            LinkFormat::ForumLink => format!("[url={}]{name}[/url]", url?),
            LinkFormat::ForumImage => format!("[img]{}[/img]", image(url)?),
            LinkFormat::ForumLinkedThumbnail => format!("[url={}][img]{}[/img][/url]", url?, thumb?),
            LinkFormat::WikiImage => format!("[{}]", image(url)?),
            LinkFormat::WikiLinkedThumbnail => format!("[{} {}]", url?, thumb?),
            LinkFormat::LocalPath => v.file.as_ref()?.display().to_string(),
            LinkFormat::LocalPathUri => file_uri(v.file.as_ref()?),
        })
    }
}

fn html(s: &str) -> String {
    s.replace('&', "&amp;").replace('"', "&quot;").replace('<', "&lt;").replace('>', "&gt;")
}

/// `file:///C:/a%20b/c.png` / `file:///home/a/c.png`.
pub fn file_uri(p: &Path) -> String {
    let s = p.display().to_string().replace('\\', "/");
    let mut out = String::from("file://");
    if !s.starts_with('/') {
        out.push('/');
    }
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'/' | b':' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// A named format of the user's, offered beside the ready-made ones (ShareX's
/// clipboard content formats).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct CopyFormat {
    pub name: String,
    pub format: String,
}

/// What is copied, opened and shown after an upload, and the rules applied to the link.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ResultOutput {
    /// Copied by "Copy URL to clipboard".
    pub clipboard_format: String,
    /// Opened by "Open URL".
    pub open_url_format: String,
    /// The text of the "Uploaded" notification.
    pub notification_format: String,
    /// Rewrite the link with this regular expression (empty: off), e.g. to put a CDN's
    /// address in place of the storage's.
    pub url_replace_pattern: String,
    /// What the match becomes (`$1`, `${name}` for groups).
    pub url_replace_with: String,
    /// Make `http://` links `https://`.
    pub force_https: bool,
    /// Shorten links longer than this many characters even without the "Shorten URL" task
    /// (0: off).
    pub auto_shorten_length: u32,
}

impl Default for ResultOutput {
    fn default() -> Self {
        Self {
            clipboard_format: "$result".into(),
            open_url_format: "$result".into(),
            notification_format: "$result".into(),
            url_replace_pattern: String::new(),
            url_replace_with: String::new(),
            force_https: false,
            auto_shorten_length: 0,
        }
    }
}

impl ResultOutput {
    /// The link after the rewrite rule and force-https. A pattern that does not compile
    /// is an error (shown to the user); the link is then left as it was.
    pub fn apply_rules(&self, url: &str) -> Result<String, String> {
        let mut u = url.to_string();
        if !self.url_replace_pattern.trim().is_empty() {
            let re = regex::RegexBuilder::new(&self.url_replace_pattern).size_limit(1 << 20).dfa_size_limit(1 << 20).build().map_err(|e| e.to_string())?;
            u = re.replace_all(&u, self.url_replace_with.as_str()).into_owned();
        }
        if self.force_https
            && let Some(rest) = u.strip_prefix("http://")
        {
            u = format!("https://{rest}");
        }
        Ok(u)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vars() -> ResultVars {
        ResultVars {
            url: Some("https://x.invalid/a b.png".into()),
            short_url: None,
            thumbnail_url: Some("https://x.invalid/t.png".into()),
            deletion_url: None,
            file: Some(PathBuf::from("/tmp/shots/a b.png")),
            file_name: None,
            upload_time: None,
        }
    }

    #[test]
    fn variables_expand_once() {
        let mut v = vars();
        assert_eq!(expand("$result", &v), "https://x.invalid/a b.png");
        v.short_url = Some("https://s.invalid/1".into());
        assert_eq!(expand("$result|$URL|$filenamenoext|$filename|$foldername|$$url|$nope", &v), "https://s.invalid/1|https://x.invalid/a b.png|a b|a b.png|shots|$url|$nope");
        // A value holding a variable name is not expanded again.
        v.url = Some("$filename".into());
        assert_eq!(expand("$url", &v), "$filename");
        assert_eq!(expand("a%nb", &v), "a\nb");
        assert_eq!(expand("100%%", &v), "100%");
        assert!(expand("%y", &v).len() == 4);
    }

    #[test]
    fn link_formats() {
        let v = vars();
        assert_eq!(LinkFormat::MarkdownLinkedThumbnail.render(&v, true).unwrap(), "[![a b.png](https://x.invalid/t.png)](https://x.invalid/a b.png)");
        assert_eq!(LinkFormat::ForumLinkedThumbnail.render(&v, true).unwrap(), "[url=https://x.invalid/a b.png][img]https://x.invalid/t.png[/img][/url]");
        assert!(LinkFormat::HtmlImage.render(&v, false).is_none());
        assert!(LinkFormat::ShortUrl.render(&v, true).is_none());
        assert_eq!(file_uri(Path::new("C:\\a b\\c.png")), "file:///C:/a%20b/c.png");
        assert_eq!(file_uri(Path::new("/home/a/c.png")), "file:///home/a/c.png");
    }

    #[test]
    fn rules() {
        let o = ResultOutput { url_replace_pattern: r"^https?://bucket\.s3\.invalid/".into(), url_replace_with: "http://cdn.invalid/".into(), force_https: true, ..Default::default() };
        assert_eq!(o.apply_rules("https://bucket.s3.invalid/a.png").unwrap(), "https://cdn.invalid/a.png");
        let bad = ResultOutput { url_replace_pattern: "(".into(), ..Default::default() };
        assert!(bad.apply_rules("https://a").is_err());
    }
}
