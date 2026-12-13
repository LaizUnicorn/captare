//! ShareX custom uploaders (`.sxcu`) - Captare's custom uploader format *is* ShareX's.
//!
//! Reading accepts every file ShareX accepts, and more: modern files (ShareX 13.7.2 and
//! later, `{json:…}` syntax), files from ShareX 12.4-13.7.1 (`$json:…$` syntax), and
//! even pre-12.4 files (`RequestType`, `ResponseType`, `RegexList`, `$regex:1,1$`),
//! which current ShareX rejects. Old syntax is converted on load, the way ShareX's
//! `CheckBackwardCompatibility` does it.
//!
//! Writing ([`export`], also used for the files Captare saves) produces exactly what
//! ShareX itself writes: ShareX field names and enum spellings, modern syntax, a
//! `Version` of [`EXPORT_VERSION`] (newer than 13.7.1, so ShareX does not migrate it
//! again), and only the fields ShareX serialises for the chosen body. Captare adds no
//! keys of its own. Should it ever need some, they belong in one optional `"Captare"`
//! object: ShareX deserialises with Newtonsoft.Json's defaults
//! (`MissingMemberHandling.Ignore`, plus an error handler that skips bad members), so it
//! ignores unknown keys.
//!
//! See `docs/custom-uploaders.md` for the full reference.

use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use ureq::http::Method;

use crate::http::{self as h, Body, Request};
use crate::multipart::Multipart;
use crate::syntax::{self, Ctx};
use crate::{DataKind, UploadContext, UploadData, UploadResult, Uploader};

pub const MAX_SXCU_SIZE: u64 = 1024 * 1024;
const MAX_STRING: usize = 64 * 1024;
const MAX_MAP: usize = 64;

/// `Version` written to new and converted files. The syntax Captare writes is the one
/// of ShareX 13.7.2 and later (verified unchanged up to ShareX 22.5.0); 17.0.0 is the
/// version ShareX's own documentation uses in its example.
pub const EXPORT_VERSION: &str = "17.0.0";
/// Files with this `Version` or older (or none) use the old `$…$` syntax.
const LAST_LEGACY_VERSION: [u32; 3] = [13, 7, 1];

/// ShareX's `CustomUploaderDestinationType` flags, in declaration order.
pub const DESTINATION_TYPES: &[&str] = &["ImageUploader", "TextUploader", "FileUploader", "URLShortener", "URLSharingService"];
/// ShareX's `HttpMethod`.
pub const METHODS: &[&str] = &["GET", "POST", "PUT", "PATCH", "DELETE"];
/// ShareX's `CustomUploaderBody`.
pub const BODY_TYPES: &[&str] = &["None", "MultipartFormData", "FormURLEncoded", "JSON", "XML", "Binary"];

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct CustomUploader {
    #[serde(rename = "Version", default, skip_serializing_if = "String::is_empty")]
    pub version: String,
    #[serde(rename = "Name", default)]
    pub name: String,
    #[serde(rename = "DestinationType", default)]
    pub destination_type: String,
    #[serde(rename = "RequestMethod", default, alias = "RequestType", skip_serializing_if = "String::is_empty")]
    pub request_method: String,
    #[serde(rename = "RequestURL", default)]
    pub request_url: String,
    #[serde(rename = "Parameters", default, skip_serializing_if = "BTreeMap::is_empty")]
    pub parameters: BTreeMap<String, String>,
    #[serde(rename = "Headers", default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    #[serde(rename = "Body", default, skip_serializing_if = "String::is_empty")]
    pub body: String,
    #[serde(rename = "Arguments", default, skip_serializing_if = "BTreeMap::is_empty")]
    pub arguments: BTreeMap<String, String>,
    #[serde(rename = "FileFormName", default, skip_serializing_if = "String::is_empty")]
    pub file_form_name: String,
    #[serde(rename = "Data", default, skip_serializing_if = "String::is_empty")]
    pub data: String,
    #[serde(rename = "URL", default, skip_serializing_if = "String::is_empty")]
    pub url: String,
    #[serde(rename = "ThumbnailURL", default, skip_serializing_if = "String::is_empty")]
    pub thumbnail_url: String,
    #[serde(rename = "DeletionURL", default, skip_serializing_if = "String::is_empty")]
    pub deletion_url: String,
    #[serde(rename = "ErrorMessage", default, skip_serializing_if = "String::is_empty")]
    pub error_message: String,
    /// Pre-12.4 only (read, never written): `Text`, `RedirectionURL`, `Headers`, `LocationHeader`.
    #[serde(rename = "ResponseType", default, skip_serializing)]
    pub response_type: String,
    /// Pre-12.4 only (read, never written): patterns referenced by `$regex:N,G$`; they are
    /// inlined into `{regex:…}` on load.
    #[serde(rename = "RegexList", default, skip_serializing)]
    pub regex_list: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BodyType {
    None,
    MultipartFormData,
    FormUrlEncoded,
    Json,
    Xml,
    Binary,
}

impl BodyType {
    /// The ShareX spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            BodyType::None => "None",
            BodyType::MultipartFormData => "MultipartFormData",
            BodyType::FormUrlEncoded => "FormURLEncoded",
            BodyType::Json => "JSON",
            BodyType::Xml => "XML",
            BodyType::Binary => "Binary",
        }
    }
}

/// Compare dotted version numbers (`"13.7.1"`), missing parts counting as 0.
fn version_le(v: &str, max: [u32; 3]) -> bool {
    let parts: Vec<u32> = v.trim().split('.').map(|p| p.trim().parse().unwrap_or(0)).collect();
    let get = |i: usize| parts.get(i).copied().unwrap_or(0);
    [get(0), get(1), get(2)] <= max
}

impl CustomUploader {
    pub fn id(&self) -> String {
        format!("custom:{}", self.name)
    }

    pub fn body_type(&self) -> BodyType {
        match self.body.trim().to_ascii_lowercase().as_str() {
            "multipartformdata" => BodyType::MultipartFormData,
            "formurlencoded" => BodyType::FormUrlEncoded,
            "json" => BodyType::Json,
            "xml" => BodyType::Xml,
            "binary" => BodyType::Binary,
            "none" => BodyType::None,
            // Unset in a hand-written file: a file form name ⇒ multipart, arguments ⇒
            // urlencoded. (ShareX would send no body; export writes the inferred type.)
            _ if !self.file_form_name.is_empty() => BodyType::MultipartFormData,
            _ if !self.arguments.is_empty() => BodyType::FormUrlEncoded,
            _ => BodyType::None,
        }
    }

    pub fn method(&self) -> Method {
        match self.request_method.to_ascii_uppercase().as_str() {
            "GET" => Method::GET,
            "PUT" => Method::PUT,
            "PATCH" => Method::PATCH,
            "DELETE" => Method::DELETE,
            _ => Method::POST,
        }
    }

    /// ShareX destination type names in this file (canonical spelling, ShareX order).
    pub fn destination_names(&self) -> Vec<&'static str> {
        let parts: Vec<String> = self.destination_type.split([',', '|']).map(|p| p.trim().to_ascii_lowercase()).collect();
        DESTINATION_TYPES.iter().copied().filter(|d| parts.iter().any(|p| *p == d.to_ascii_lowercase())).collect()
    }

    pub fn destination_kinds(&self) -> Vec<DataKind> {
        let mut v = Vec::new();
        for d in self.destination_names() {
            let k = match d {
                "ImageUploader" => DataKind::Image,
                "TextUploader" => DataKind::Text,
                "FileUploader" => DataKind::File,
                "URLShortener" => DataKind::Url,
                // A URL sharing service sends a link somewhere and returns none: it is
                // listed with the share services, never used as a shortener.
                _ => continue,
            };
            if !v.contains(&k) {
                v.push(k);
            }
        }
        v
    }

    /// ShareX's `URLSharingService`: a share target for links (see [`crate::share_custom`]).
    pub fn is_sharing_service(&self) -> bool {
        self.destination_names().contains(&"URLSharingService")
    }

    fn is_legacy(&self) -> bool {
        version_le(&self.version, LAST_LEGACY_VERSION)
    }

    /// Fields that hold custom uploader syntax (all but `Data`, which ShareX only
    /// scans for `{input}` and `{filename}`).
    fn syntax_fields_mut(&mut self) -> Vec<&mut String> {
        let mut v: Vec<&mut String> = vec![&mut self.request_url, &mut self.url, &mut self.thumbnail_url, &mut self.deletion_url, &mut self.error_message];
        v.extend(self.parameters.values_mut());
        v.extend(self.headers.values_mut());
        v.extend(self.arguments.values_mut());
        v
    }

    /// `(field, value)` for every syntax field, for display and checks.
    pub fn syntax_fields(&self) -> Vec<(String, &str)> {
        let mut v: Vec<(String, &str)> = vec![
            ("RequestURL".into(), self.request_url.as_str()),
            ("URL".into(), self.url.as_str()),
            ("ThumbnailURL".into(), self.thumbnail_url.as_str()),
            ("DeletionURL".into(), self.deletion_url.as_str()),
            ("ErrorMessage".into(), self.error_message.as_str()),
        ];
        v.extend(self.parameters.iter().map(|(k, val)| (format!("Parameters.{k}"), val.as_str())));
        v.extend(self.headers.iter().map(|(k, val)| (format!("Headers.{k}"), val.as_str())));
        v.extend(self.arguments.iter().map(|(k, val)| (format!("Arguments.{k}"), val.as_str())));
        v
    }

    /// Validate untrusted fields and normalise legacy syntax.
    fn normalize(mut self) -> Result<CustomUploader> {
        for m in [&self.parameters, &self.headers, &self.arguments] {
            if m.len() > MAX_MAP {
                bail!("too many entries in custom uploader");
            }
        }
        if self.regex_list.len() > MAX_MAP {
            bail!("too many regex patterns");
        }
        let mut strings = vec![&self.name, &self.request_url, &self.data, &self.url, &self.file_form_name, &self.thumbnail_url, &self.deletion_url, &self.error_message];
        strings.extend(self.parameters.keys().chain(self.parameters.values()));
        strings.extend(self.headers.keys().chain(self.headers.values()));
        strings.extend(self.arguments.keys().chain(self.arguments.values()));
        strings.extend(self.regex_list.iter());
        if strings.iter().any(|s| s.len() > MAX_STRING) {
            bail!("custom uploader field too long");
        }
        for k in self.headers.keys() {
            if k.is_empty() || !k.bytes().all(|b| b.is_ascii_graphic() && b != b':') {
                bail!("invalid header name {k:?}");
            }
        }
        let m = self.request_method.trim().to_ascii_uppercase();
        if !m.is_empty() && !METHODS.contains(&m.as_str()) {
            bail!("unsupported request method {m:?}");
        }
        self.request_method = if m.is_empty() { "POST".into() } else { m };
        let body = self.body.trim().to_ascii_lowercase();
        if !body.is_empty() && !BODY_TYPES.iter().any(|b| b.to_ascii_lowercase() == body) {
            bail!("unknown Body {:?} (expected one of {})", self.body, BODY_TYPES.join(", "));
        }

        if self.is_legacy() {
            // Pre-12.4 `ResponseType` ⇒ modern equivalents.
            match self.response_type.to_ascii_lowercase().as_str() {
                "redirectionurl" if self.url.is_empty() => self.url = "$responseurl$".into(),
                "locationheader" if self.url.is_empty() => self.url = "$header:Location$".into(),
                _ => {}
            }
            let regex_list = std::mem::take(&mut self.regex_list);
            for s in self.syntax_fields_mut() {
                // Many hand-written files omit `Version` but already use modern syntax;
                // only rewrite strings that are not already in the modern format.
                if syntax::has_legacy_syntax(s) || !syntax::has_modern_syntax(s) {
                    *s = syntax::convert_legacy(s, &regex_list);
                }
            }
            // ShareX migrates only these two tokens in `Data`.
            self.data = replace_ci(&replace_ci(&self.data, "$input$", "{input}"), "$filename$", "{filename}");
            if self.body.is_empty() {
                // Same migration as ShareX 12.4: POST requests were always sent as
                // multipart/form-data; other methods had no body and their arguments
                // went into the query string.
                if self.request_method == "POST" {
                    self.body = "MultipartFormData".into();
                } else {
                    self.body = "None".into();
                    let args = std::mem::take(&mut self.arguments);
                    for (k, v) in args {
                        self.parameters.entry(k).or_insert(v);
                    }
                }
            }
            self.response_type.clear();
            self.version = EXPORT_VERSION.into();
        }
        self.regex_list.clear();

        let name = self.name.trim().to_string();
        self.name = if name.is_empty() {
            // ShareX shows the request URL's host when there is no name.
            url::Url::parse(&self.request_url).ok().and_then(|u| u.host_str().map(str::to_string)).unwrap_or_else(|| "Custom uploader".into())
        } else {
            name.chars().filter(|c| !c.is_control()).take(100).collect()
        };

        let req = self.request_url.trim();
        if !(req.starts_with("https://") || req.starts_with("http://") || req.starts_with('{')) {
            bail!("RequestURL must be an http(s) URL");
        }
        if self.destination_kinds().is_empty() && !self.is_sharing_service() {
            bail!("DestinationType is missing or unknown");
        }
        Ok(self)
    }

    /// The file as ShareX writes it: canonical enum spellings, only the fields that
    /// apply to the body type, and a modern `Version`.
    pub fn to_sharex(&self) -> CustomUploader {
        let mut u = self.clone();
        if u.version.trim().is_empty() || u.is_legacy() {
            u.version = EXPORT_VERSION.into();
        }
        u.destination_type = u.destination_names().join(", ");
        let m = u.request_method.trim().to_ascii_uppercase();
        u.request_method = if METHODS.contains(&m.as_str()) { m } else { "POST".into() };
        let body = u.body_type();
        u.body = body.as_str().into();
        // ShareX's ShouldSerialize* rules.
        if !matches!(body, BodyType::MultipartFormData | BodyType::FormUrlEncoded) {
            u.arguments.clear();
        }
        if body != BodyType::MultipartFormData {
            u.file_form_name.clear();
        }
        if !matches!(body, BodyType::Json | BodyType::Xml) {
            u.data.clear();
        }
        u.response_type.clear();
        u.regex_list.clear();
        u
    }

    /// Request header / argument / parameter value: name-parser tokens (`%y`, `%mo`,
    /// `%guid`, `%n`…) first, as ShareX does, then the syntax.
    fn eval_value(&self, template: &str, ctx: &Ctx) -> Result<String> {
        syntax::eval(&name_parse(template), ctx)
    }

    /// The `Data` body as ShareX builds it: name-parser tokens, then `{input}` and
    /// `{filename}` (JSON- or XML-escaped). Nothing else in `Data` is interpreted.
    pub fn render_data(&self, input: Option<&str>, filename: &str) -> String {
        let body = self.body_type();
        let enc = |v: &str| match body {
            BodyType::Json => json_escape(v),
            BodyType::Xml => xml_escape(v),
            _ => v.to_string(),
        };
        let data = name_parse(&self.data);
        let (inp, file) = (enc(input.unwrap_or_default()), enc(filename));
        let mut out = String::with_capacity(data.len());
        let mut rest = data.as_str();
        while !rest.is_empty() {
            if rest.len() >= 7 && rest.is_char_boundary(7) && rest[..7].eq_ignore_ascii_case("{input}") {
                out.push_str(&inp);
                rest = &rest[7..];
            } else if rest.len() >= 10 && rest.is_char_boundary(10) && rest[..10].eq_ignore_ascii_case("{filename}") {
                out.push_str(&file);
                rest = &rest[10..];
            } else {
                let c = rest.chars().next().expect("not empty");
                out.push(c);
                rest = &rest[c.len_utf8()..];
            }
        }
        out
    }
}

/// Case-insensitive replace of an ASCII `needle`.
fn replace_ci(s: &str, needle: &str, with: &str) -> String {
    let lower = s.to_ascii_lowercase();
    let n = needle.to_ascii_lowercase();
    let mut out = String::with_capacity(s.len());
    let mut last = 0;
    for (i, _) in lower.match_indices(&n) {
        out.push_str(&s[last..i]);
        out.push_str(with);
        last = i + n.len();
    }
    out.push_str(&s[last..]);
    out
}

fn json_escape(v: &str) -> String {
    let s = serde_json::to_string(v).unwrap_or_default();
    s[1..s.len() - 1].to_string()
}

fn xml_escape(v: &str) -> String {
    v.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&apos;")
}

/// ShareX's name parser on a request value: `%y`, `%mo`, `%d`, `%h`, `%mi`, `%s`, `%ms`,
/// `%rn`, `%ra`, `%guid`, `%un`, `%cn`, `%n` (new line)… Text after a backslash is left
/// alone (the escape is kept for the syntax parser).
pub fn name_parse(s: &str) -> String {
    if !s.contains('%') {
        return s.to_string();
    }
    let ctx = captare_core::naming::NameContext::default();
    let expand = |seg: &str| captare_core::naming::expand(seg, &ctx).replace("%n", "\n");
    let mut out = String::with_capacity(s.len());
    let mut seg = String::new();
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            out.push_str(&expand(&std::mem::take(&mut seg)));
            out.push(c);
            if let Some(n) = chars.next() {
                out.push(n);
            }
        } else {
            seg.push(c);
        }
    }
    out.push_str(&expand(&seg));
    out
}

pub fn parse(json: &str) -> Result<CustomUploader> {
    if json.len() as u64 > MAX_SXCU_SIZE {
        bail!("custom uploader file too large");
    }
    let json = json.trim_start_matches('\u{feff}');
    let u: CustomUploader = serde_json::from_str(json).context("not a valid ShareX custom uploader (.sxcu) file")?;
    u.normalize()
}

fn read_limited(path: &Path) -> Result<String> {
    let f = std::fs::File::open(path).with_context(|| format!("cannot open {}", path.display()))?;
    let meta = f.metadata()?;
    if !meta.is_file() {
        bail!("{} is not a regular file", path.display());
    }
    if meta.len() > MAX_SXCU_SIZE {
        bail!("{} is larger than 1 MiB", path.display());
    }
    let mut s = String::new();
    f.take(MAX_SXCU_SIZE + 1).read_to_string(&mut s).context("custom uploader is not valid UTF-8")?;
    Ok(s)
}

/// Validate a `.sxcu` file and copy it (normalised) into the custom uploaders directory.
pub fn import_file(path: &Path) -> Result<PathBuf> {
    import_into(path, &captare_core::paths::custom_uploaders_dir())
}

/// Import every file that can be: returns how many were, and an error naming the others.
pub fn import_files(paths: &[PathBuf]) -> (usize, Option<anyhow::Error>) {
    import_all(paths, &captare_core::paths::custom_uploaders_dir())
}

fn import_all(paths: &[PathBuf], dir: &Path) -> (usize, Option<anyhow::Error>) {
    let failed: Vec<String> = paths.iter().filter_map(|p| import_into(p, dir).err().map(|e| format!("{}: {e:#}", p.display()))).collect();
    (paths.len() - failed.len(), (!failed.is_empty()).then(|| anyhow::anyhow!(failed.join("\n"))))
}

/// An uploader that is already there is never replaced (it may hold the user's keys and be
/// a destination in use): a different one of the same name is imported as "Name (2)".
pub fn import_into(path: &Path, dir: &Path) -> Result<PathBuf> {
    let mut u = parse(&read_limited(path)?)?;
    captare_core::fsutil::ensure_private_dir(dir)?;
    let existing = list_dir(dir);
    let name = u.name.clone();
    let mut n = 1;
    loop {
        let file = dir.join(format!("{}.sxcu", captare_core::fsutil::sanitize_file_name(&u.name)));
        let same_name = existing.iter().find(|f| f.uploader.as_ref().is_ok_and(|o| o.name == u.name));
        if let Some(f) = same_name.filter(|f| f.uploader.as_ref().is_ok_and(|o| export(o) == export(&u))) {
            log::info!("{}: the same uploader is already there as {}", path.display(), f.path.display());
            return Ok(f.path.clone());
        }
        if same_name.is_none() && !file.exists() {
            captare_core::fsutil::atomic_write(&file, export(&u).as_bytes(), 0o600)?;
            log::info!("{} imported as {:?} ({})", path.display(), u.name, file.display());
            return Ok(file);
        }
        n += 1;
        if n > 1000 {
            bail!("too many custom uploaders are named {name:?}");
        }
        u.name = format!("{name} ({n})");
    }
}

/// The `.sxcu` JSON for `u`, exactly as ShareX would write it (see [`CustomUploader::to_sharex`]).
pub fn export(u: &CustomUploader) -> String {
    serde_json::to_string_pretty(&u.to_sharex()).unwrap_or_default()
}

/// Spots where `u` relies on Captare leniencies that ShareX does not share, as
/// `(field, snippet)`: an unescaped `{` that does not start a function, a backslash
/// before an ordinary character, a bare `|` or `}`. Empty when the file behaves the
/// same in both programs.
pub fn sharex_issues(u: &CustomUploader) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for (field, v) in u.syntax_fields() {
        for snippet in syntax::sharex_differences(v) {
            out.push((field.clone(), snippet));
        }
    }
    out
}

/// An error for the log: what doesn't fit in an uploader's JSON is not quoted, as it can be
/// a key or a password.
pub fn without_quotes(e: &anyhow::Error) -> String {
    match e.chain().find_map(|c| c.downcast_ref::<serde_json::Error>()) {
        Some(j) => format!("the JSON is not valid ({:?} error at line {}, column {})", j.classify(), j.line(), j.column()),
        None => {
            let text = format!("{e:#}");
            match (text.find('"'), text.rfind('"')) {
                (Some(a), Some(b)) if a < b => format!("{}…{}", &text[..=a], &text[b..]),
                _ => text,
            }
        }
    }
}

/// Load every valid `*.sxcu` in `dir`; invalid files are logged and skipped.
pub fn load_dir(dir: &Path) -> Vec<CustomUploader> {
    let mut out: Vec<CustomUploader> = Vec::new();
    for f in list_dir(dir) {
        match f.uploader {
            Ok(u) if out.iter().all(|o| o.name != u.name) => out.push(u),
            Ok(u) => log::warn!("duplicate custom uploader name {:?} in {}", u.name, f.path.display()),
            Err(e) => log::warn!("skipping {}: {}", f.path.display(), without_quotes(&e)),
        }
    }
    log::debug!("{} custom uploaders in {}", out.len(), dir.display());
    out
}

/// One `*.sxcu` file in the custom uploaders directory, valid or not (for the
/// custom uploader manager, which also lists files that fail to load).
pub struct CustomUploaderFile {
    pub path: PathBuf,
    pub uploader: Result<CustomUploader>,
}

/// Every `*.sxcu` file in `dir`, sorted by path, with its parse result.
pub fn list_dir(dir: &Path) -> Vec<CustomUploaderFile> {
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) => {
            if e.kind() != std::io::ErrorKind::NotFound {
                log::warn!("cannot read the custom uploaders in {}: {e}", dir.display());
            }
            return Vec::new();
        }
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("sxcu"))).collect();
    paths.sort();
    if paths.len() > 500 {
        log::warn!("{} custom uploaders in {}, only the first 500 are used", paths.len(), dir.display());
    }
    paths
        .into_iter()
        .take(500)
        .map(|path| {
            let uploader = read_limited(&path).and_then(|s| parse(&s));
            CustomUploaderFile { path, uploader }
        })
        .collect()
}

/// Validate `json` and write it to `dir` as `<Name>.sxcu`. When `previous` is the file
/// the uploader was loaded from and the name changed, the old file is removed. Fails
/// rather than overwrite a different uploader that already has the new name.
pub fn save_json(json: &str, dir: &Path, previous: Option<&Path>) -> Result<(CustomUploader, PathBuf)> {
    let u = parse(json)?;
    if u.name.trim().is_empty() {
        bail!("the uploader needs a \"Name\"");
    }
    if u.destination_kinds().is_empty() && !u.is_sharing_service() {
        bail!("\"DestinationType\" must name at least one of ImageUploader, TextUploader, FileUploader, URLShortener or URLSharingService");
    }
    if u.request_url.trim().is_empty() {
        bail!("\"RequestURL\" is empty");
    }
    captare_core::fsutil::ensure_private_dir(dir)?;
    let file = dir.join(format!("{}.sxcu", captare_core::fsutil::sanitize_file_name(&u.name)));
    // A rename that only changes letter case names the same file on Windows and macOS.
    let same_file = previous.is_some_and(|p| p == file || std::fs::canonicalize(p).ok().is_some_and(|p| std::fs::canonicalize(&file).ok() == Some(p)));
    if !same_file && file.exists() {
        bail!("another custom uploader is already saved as {}", file.display());
    }
    if !same_file && list_dir(dir).iter().any(|f| Some(f.path.as_path()) != previous && f.uploader.as_ref().is_ok_and(|o| o.name == u.name)) {
        bail!("another custom uploader is already named {:?}", u.name);
    }
    captare_core::fsutil::atomic_write(&file, export(&u).as_bytes(), 0o600)?;
    log::info!("custom uploader {:?} saved as {}", u.name, file.display());
    if let Some(p) = previous.filter(|_| !same_file)
        && let Err(e) = std::fs::remove_file(p)
    {
        log::warn!("the old file {} of the renamed uploader stays behind: {e}", p.display());
    }
    Ok((u, file))
}

/// Starting points offered by "New from Template".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Template {
    /// Image/file host: multipart upload with an API key header, URL from JSON.
    MultipartImage,
    /// API that takes a JSON document (text in a JSON string).
    JsonBody,
    /// The raw file as the request body (`PUT`), URL from a header.
    BinaryPut,
    /// URL shortener called with `GET` and query parameters.
    ShortenerGet,
    /// Paste site: text sent as a form field, the response is the URL.
    TextPaste,
}

impl Template {
    pub const ALL: [Template; 5] = [Template::MultipartImage, Template::JsonBody, Template::BinaryPut, Template::ShortenerGet, Template::TextPaste];

    pub fn build(self, name: &str) -> CustomUploader {
        let map = |pairs: &[(&str, &str)]| pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect::<BTreeMap<_, _>>();
        let base = CustomUploader { version: EXPORT_VERSION.into(), name: name.to_string(), request_method: "POST".into(), ..Default::default() };
        match self {
            Template::MultipartImage => CustomUploader {
                destination_type: "ImageUploader, FileUploader".into(),
                request_url: "https://example.com/api/upload".into(),
                headers: map(&[("Authorization", "Bearer YOUR_API_KEY")]),
                body: "MultipartFormData".into(),
                file_form_name: "file".into(),
                url: "{json:data.link}".into(),
                deletion_url: "{json:data.delete_url}".into(),
                error_message: "{json:error.message}".into(),
                ..base
            },
            Template::JsonBody => CustomUploader {
                destination_type: "TextUploader".into(),
                request_url: "https://example.com/api/documents".into(),
                headers: map(&[("X-API-Key", "YOUR_API_KEY")]),
                body: "JSON".into(),
                data: "{\n  \"content\": \"{input}\",\n  \"title\": \"{filename}\"\n}".into(),
                url: "{json:url}".into(),
                error_message: "{json:message}".into(),
                ..base
            },
            Template::BinaryPut => CustomUploader {
                destination_type: "ImageUploader, TextUploader, FileUploader".into(),
                request_method: "PUT".into(),
                request_url: "https://example.com/upload/{filename}".into(),
                headers: map(&[("Authorization", "Basic {base64:USERNAME:PASSWORD}")]),
                body: "Binary".into(),
                url: "{header:Location}".into(),
                ..base
            },
            Template::ShortenerGet => CustomUploader {
                destination_type: "URLShortener".into(),
                request_method: "GET".into(),
                request_url: "https://example.com/api/shorten".into(),
                parameters: map(&[("key", "YOUR_API_KEY"), ("url", "{input}")]),
                body: "None".into(),
                url: "{json:short_url}".into(),
                error_message: "{json:error}".into(),
                ..base
            },
            Template::TextPaste => CustomUploader {
                destination_type: "TextUploader".into(),
                request_url: "https://example.com/api/paste".into(),
                body: "FormURLEncoded".into(),
                arguments: map(&[("content", "{input}"), ("expiry", "1d"), ("title", "{filename}")]),
                url: "{response}".into(),
                ..base
            },
        }
    }
}

/// A starting point for a new custom uploader (ShareX's defaults for an image host).
pub fn template(name: &str) -> String {
    export(&Template::MultipartImage.build(name))
}

impl Uploader for CustomUploader {
    fn id(&self) -> String {
        CustomUploader::id(self)
    }
    fn name(&self) -> String {
        self.name.clone()
    }
    fn kinds(&self) -> Vec<DataKind> {
        self.destination_kinds()
    }

    fn upload(&self, ctx: &UploadContext, data: &UploadData) -> Result<UploadResult> {
        self.request(ctx, data, false)
    }

    fn is_url_sharing(&self) -> bool {
        self.is_sharing_service()
    }

    fn share(&self, ctx: &UploadContext, url: &str) -> Result<String> {
        self.request(ctx, &UploadData::Url(url.to_string()), true).map(|r| r.response)
    }
}

/// Keys written into an uploader are not among the saved secrets: keep those whose name
/// gives them away out of the log (a server may repeat them in an error).
fn hide_keys(pairs: &[(String, String)]) {
    let values = pairs.iter().filter(|(k, v)| {
        let n = k.to_ascii_lowercase();
        v.len() >= 8 && (h::is_sensitive_header(k) || ["pass", "auth", "cookie", "signature"].iter().any(|w| n.contains(w)))
    });
    captare_core::logs::hide_values(values.map(|(_, v)| match v.split_once(' ') {
        // "Bearer …"
        Some((scheme, rest)) if scheme.chars().all(|c| c.is_ascii_alphabetic()) => rest,
        _ => v.as_str(),
    }));
}

impl CustomUploader {
    /// Send the request. `sharing`: a URL sharing service, where a successful answer is
    /// the result and no link is expected back (ShareX's `IsURLExpected = false`).
    fn request(&self, ctx: &UploadContext, data: &UploadData, sharing: bool) -> Result<UploadResult> {
        let filename = data.name().to_string();
        let input: Option<String> = match data {
            UploadData::Text { text, .. } => Some(text.clone()),
            UploadData::Url(u) => Some(u.clone()),
            _ if data.kind() == DataKind::Text && self.file_form_name.is_empty() => Some(data.text()?),
            _ => None,
        };
        let pre = Ctx { filename: Some(&filename), input: input.as_deref(), interact: ctx.interact, ..Default::default() };
        log::debug!(
            "{}: {} with {:?} body, {} parameters, {} headers, {} arguments, file field {:?}{}",
            self.name,
            self.method(),
            self.body_type(),
            self.parameters.len(),
            self.headers.len(),
            self.arguments.len(),
            self.file_form_name,
            if sharing { ", sharing a link" } else { "" }
        );

        // URL + query parameters. Like ShareX, `{filename}` and `{input}` are
        // percent-encoded in the request URL, so a file name with `?`, `#`, `/` or `@`
        // cannot change the request target.
        let raw_url = syntax::eval(self.request_url.trim(), &Ctx { url_encode: true, ..pre })?;
        let mut url = h::validate_url(&raw_url, ctx.settings.allow_insecure_http)?;
        if !self.parameters.is_empty() {
            let mut evaluated = Vec::new();
            for (k, v) in &self.parameters {
                evaluated.push((k.clone(), self.eval_value(v, &pre)?));
            }
            hide_keys(&evaluated);
            url.query_pairs_mut().extend_pairs(evaluated);
        }
        let mut req = Request::new(self.method(), url.to_string());
        for (k, v) in &self.headers {
            req = req.header(k.clone(), self.eval_value(v, &pre)?);
        }
        hide_keys(&req.headers);
        let has_ct = self.headers.keys().any(|k| k.eq_ignore_ascii_case("content-type"));
        let args = || -> Result<Vec<(String, String)>> {
            let a = self.arguments.iter().map(|(k, v)| Ok((k.clone(), self.eval_value(v, &pre)?))).collect::<Result<Vec<_>>>()?;
            hide_keys(&a);
            Ok(a)
        };

        // A form body brings its own Content-Type (with the multipart boundary): one set in
        // the uploader's headers would be sent as well, and servers reject the request.
        if matches!(self.body_type(), BodyType::MultipartFormData | BodyType::FormUrlEncoded) && has_ct {
            log::debug!("{}: the Content-Type header is left out, the form body sets its own", self.name);
            req.headers.retain(|(k, _)| !k.eq_ignore_ascii_case("content-type"));
        }
        req = match self.body_type() {
            BodyType::None => req,
            BodyType::MultipartFormData => {
                let mut m = Multipart::new();
                for (k, v) in args()? {
                    m = m.text(&k, &v);
                }
                if !self.file_form_name.is_empty() && !matches!(data, UploadData::Url(_)) {
                    m = m.data(&self.file_form_name, data);
                }
                req.multipart(m)
            }
            BodyType::FormUrlEncoded => {
                let a = args()?;
                let pairs: Vec<(&str, &str)> = a.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
                req.form(&pairs)
            }
            body @ (BodyType::Json | BodyType::Xml) => {
                let rendered = self.render_data(input.as_deref(), &filename);
                let ct = if body == BodyType::Json {
                    serde_json::from_str::<serde_json::Value>(&rendered).context("custom uploader Data is not valid JSON")?;
                    "application/json"
                } else {
                    "application/xml"
                };
                let r = if has_ct { req } else { req.header("Content-Type", ct) };
                r.body(Body::Bytes(rendered.into_bytes()))
            }
            BodyType::Binary => {
                let r = if has_ct { req } else { req.header("Content-Type", data.mime().to_string()) };
                r.body(data.as_body())
            }
        };

        let resp = ctx.send(req.any_result_page())?;
        // ShareX parses the response fields with URL encoding on.
        let post = Ctx { response: Some(&resp.body), response_url: Some(&resp.url), headers: &resp.headers, url_encode: true, ..pre };
        if !resp.is_success() {
            let msg = if self.error_message.is_empty() {
                h::snippet(&resp.body)
            } else {
                syntax::eval(&self.error_message, &post).ok().map(|m| m.trim().to_string()).filter(|m| !m.is_empty()).unwrap_or_else(|| h::snippet(&resp.body))
            };
            return Err(crate::HttpStatus { status: resp.status, message: format!("{} returned HTTP {}: {}", self.name, resp.status, msg) }.into());
        }
        if sharing {
            return Ok(UploadResult { host: self.name.clone(), response: crate::truncate(&resp.body, 4096), ..Default::default() });
        }
        // Some services answer 200 with an error document: surface `ErrorMessage` then.
        let server_error = || -> Option<String> {
            if self.error_message.trim().is_empty() {
                return None;
            }
            syntax::eval(&self.error_message, &post).ok().map(|m| m.trim().to_string()).filter(|m| !m.is_empty())
        };
        let main = if self.url.trim().is_empty() {
            resp.body.trim().to_string()
        } else {
            match syntax::eval(&self.url, &post) {
                // Responses often end with a newline; a URL never does.
                Ok(u) => u.trim().to_string(),
                Err(e) if crate::is_cancelled(&e) => return Err(e),
                // The server took the upload: another try would store another copy.
                Err(e) => match server_error() {
                    Some(m) => return Err(crate::UnusableAnswer::new(format!("{}: {m}", self.name), &resp.body).into()),
                    None => return Err(crate::UnusableAnswer::new(format!("could not parse {} response: {e}", self.name), &resp.body).into()),
                },
            }
        };
        log::debug!("{}: the link is {}", self.name, if self.url.trim().is_empty() { "the whole answer".to_string() } else { format!("from \"URL\", {} characters", main.chars().count()) });
        if main.is_empty() {
            // `"URL": "{outputbox:…}"` only shows the response (ShareX: no URL expected).
            if self.url.to_ascii_lowercase().contains("{outputbox:") {
                return Ok(UploadResult { host: self.name.clone(), response: crate::truncate(&resp.body, 4096), ..Default::default() });
            }
            match server_error() {
                Some(m) => return Err(crate::UnusableAnswer::new(format!("{}: {m}", self.name), &resp.body).into()),
                None => return Err(crate::UnusableAnswer::new(format!("{} returned no URL", self.name), &resp.body).into()),
            }
        }
        let with_out = Ctx { output_url: Some(&main), ..post };
        // The file is already uploaded: a thumbnail/deletion URL that cannot be parsed
        // must not turn the upload into a failure.
        let opt = |what: &str, t: &str| -> Option<String> {
            if t.trim().is_empty() {
                return None;
            }
            match syntax::eval(t, &with_out) {
                Ok(v) => {
                    if v.trim().is_empty() {
                        log::debug!("{}: {what} gave nothing", self.name);
                    }
                    Some(v.trim().to_string()).filter(|s| !s.is_empty())
                }
                Err(e) => {
                    log::warn!("{}: cannot parse {what}: {e}", self.name);
                    None
                }
            }
        };
        let mut r = UploadResult::with_url(&self.name, main.clone(), &resp.body);
        r.thumbnail_url = opt("ThumbnailURL", &self.thumbnail_url);
        r.deletion_url = opt("DeletionURL", &self.deletion_url);
        if matches!(data, UploadData::Url(_)) {
            r.short_url = Some(main);
        }
        Ok(r)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub const IMGUR_LIKE: &str = r#"{
      "Version": "14.1.0",
      "Name": "My Host",
      "DestinationType": "ImageUploader, FileUploader",
      "RequestMethod": "POST",
      "RequestURL": "https://api.example.com/upload",
      "Headers": { "Authorization": "Bearer abc123" },
      "Body": "MultipartFormData",
      "Arguments": { "title": "{filename}" },
      "FileFormName": "image",
      "URL": "{json:data.link}",
      "DeletionURL": "https://example.com/delete/{json:data.deletehash}",
      "ErrorMessage": "{json:data.error}"
    }"#;

    /// A 13.x file using modern syntax by mistake (ShareX itself would mangle it):
    /// strings that already use modern syntax are kept.
    pub const REGEX_HOST: &str = "\u{feff}{
      \"Version\": \"13.2.1\",
      \"Name\": \"Regex host\",
      \"DestinationType\": \"FileUploader\",
      \"RequestURL\": \"https://files.example.org/api.php\",
      \"Body\": \"MultipartFormData\",
      \"FileFormName\": \"file\",
      \"URL\": \"https://files.example.org/{regex:id=([A-Za-z0-9]+)|1}\"
    }";

    /// Pre-12.4 format (no `Version`, `RequestType`, `RegexList`).
    pub const LEGACY: &str = r#"{
      "Name": "Old host",
      "DestinationType": "ImageUploader",
      "RequestType": "POST",
      "RequestURL": "https://old.example.net/upload.php",
      "FileFormName": "files[]",
      "Arguments": { "key": "k" },
      "ResponseType": "Text",
      "RegexList": [ "\"hash\":\"(\\w+)\"" ],
      "URL": "$json:files[0].url$",
      "ThumbnailURL": "https://old.example.net/t/$regex:1,1$.jpg"
    }"#;

    /// ShareX 12.4-13.7.1 format: `Version`, `RequestMethod`, `Body`, `$…$` syntax.
    pub const V13_OLD_SYNTAX: &str = r#"{
      "Version": "13.1.0",
      "Name": "Thirteen",
      "DestinationType": "ImageUploader, FileUploader",
      "RequestMethod": "POST",
      "RequestURL": "https://t.example/upload",
      "Headers": { "Authorization": "Basic $base64:me:pw$" },
      "Body": "MultipartFormData",
      "Arguments": { "name": "$filename$", "note": "100% {fun}" },
      "FileFormName": "file",
      "URL": "$json:data.url$",
      "ThumbnailURL": "$regex:\"thumb\":\"([^\"]+)\"|1$",
      "ErrorMessage": "$json:error$"
    }"#;

    pub const SHORTENER: &str = r#"{
      "Version": "15.0.0",
      "Name": "Shorty",
      "DestinationType": "URLShortener",
      "RequestMethod": "GET",
      "RequestURL": "https://s.example/api",
      "Parameters": { "url": "{input}", "format": "simple" }
    }"#;

    #[test]
    fn parses_modern() {
        let u = parse(IMGUR_LIKE).unwrap();
        assert_eq!(u.id(), "custom:My Host");
        assert_eq!(u.destination_kinds(), vec![DataKind::Image, DataKind::File]);
        assert_eq!(u.body_type(), BodyType::MultipartFormData);
        assert_eq!(u.headers["Authorization"], "Bearer abc123");
        let r = parse(REGEX_HOST).unwrap();
        assert_eq!(r.body_type(), BodyType::MultipartFormData);
        assert_eq!(r.url, "https://files.example.org/{regex:id=([A-Za-z0-9]+)|1}");
        let s = parse(SHORTENER).unwrap();
        assert_eq!(s.method(), Method::GET);
        assert_eq!(s.destination_kinds(), vec![DataKind::Url]);
    }

    #[test]
    fn converts_pre_12_4_legacy() {
        let u = parse(LEGACY).unwrap();
        assert_eq!(u.url, "{json:files[0].url}");
        // The RegexList pattern is inlined, so the file is plain ShareX syntax.
        assert_eq!(u.thumbnail_url, "https://old.example.net/t/{regex:\"hash\":\"(\\\\w+)\"|1}.jpg");
        assert!(u.regex_list.is_empty());
        assert_eq!(u.body_type(), BodyType::MultipartFormData);
        assert_eq!(u.request_method, "POST");
        assert_eq!(u.version, EXPORT_VERSION);
        let json = export(&u);
        assert!(!json.contains("RegexList") && !json.contains("ResponseType") && !json.contains("RequestType"), "{json}");
        assert_eq!(parse(&json).unwrap(), u);
        let c = Ctx { response: Some(r#"{"files":[{"url":"https://o/1"}],"hash":"h4sh"}"#), ..Default::default() };
        assert_eq!(syntax::eval(&u.thumbnail_url, &c).unwrap(), "https://old.example.net/t/h4sh.jpg");
    }

    #[test]
    fn converts_13_x_dollar_syntax() {
        let u = parse(V13_OLD_SYNTAX).unwrap();
        assert_eq!(u.version, EXPORT_VERSION);
        assert_eq!(u.headers["Authorization"], "Basic {base64:me:pw}");
        assert_eq!(u.arguments["name"], "{filename}");
        assert_eq!(u.arguments["note"], "100% \\{fun\\}");
        assert_eq!(u.url, "{json:data.url}");
        assert_eq!(u.thumbnail_url, "{regex:\"thumb\":\"([^\"]+)\"|1}");
        assert_eq!(u.error_message, "{json:error}");
        assert!(sharex_issues(&u).is_empty(), "{:?}", sharex_issues(&u));
        assert_eq!(parse(&export(&u)).unwrap(), u);
        // 13.7.1 is the last legacy version, 13.7.2 is modern.
        assert!(version_le("13.7.1", LAST_LEGACY_VERSION) && version_le("", LAST_LEGACY_VERSION) && version_le("12", LAST_LEGACY_VERSION));
        assert!(!version_le("13.7.2", LAST_LEGACY_VERSION) && !version_le("13.8.0", LAST_LEGACY_VERSION) && !version_le("22.5.0", LAST_LEGACY_VERSION));
    }

    #[test]
    fn export_matches_sharex_serialisation() {
        let u = parse(
            r#"{"Version":"16.0.0","Name":"x","DestinationType":"imageuploader|urlsharingservice","RequestMethod":"put","RequestURL":"https://a.example",
                "Body":"json","Data":"{\"a\":\"{input}\"}","Arguments":{"dropped":"1"},"FileFormName":"dropped","Unknown":"ignored"}"#,
        )
        .unwrap();
        let v: serde_json::Value = serde_json::from_str(&export(&u)).unwrap();
        let mut keys: Vec<&str> = v.as_object().unwrap().keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(keys, ["Body", "Data", "DestinationType", "Name", "RequestMethod", "RequestURL", "Version"]);
        assert_eq!(v["DestinationType"], "ImageUploader, URLSharingService");
        assert_eq!(v["RequestMethod"], "PUT");
        assert_eq!(v["Body"], "JSON");
        assert_eq!(v["Version"], "16.0.0");
        // Every enum value Captare writes is one ShareX knows.
        for dt in v["DestinationType"].as_str().unwrap().split(", ") {
            assert!(DESTINATION_TYPES.contains(&dt));
        }
        // An inferred body is written out explicitly.
        let m = parse(r#"{"Name":"m","DestinationType":"FileUploader","RequestURL":"https://a.example","FileFormName":"f","Version":"15.0.0"}"#).unwrap();
        assert!(export(&m).contains("\"Body\": \"MultipartFormData\""));
        // Missing version gets the export version.
        let n = parse(r#"{"Name":"n","DestinationType":"FileUploader","RequestURL":"https://a.example","Body":"Binary"}"#).unwrap();
        assert!(export(&n).contains(&format!("\"Version\": \"{EXPORT_VERSION}\"")));
        assert!(parse(r#"{"Name":"x","DestinationType":"ImageUploader","RequestURL":"https://a","Body":"Raw"}"#).is_err());
    }

    #[test]
    fn data_body_is_built_like_sharex() {
        let u = parse(r#"{"Version":"17.0.0","Name":"d","DestinationType":"TextUploader","RequestURL":"https://a.example","Body":"JSON",
            "Data":"{\"t\":\"{INPUT}\",\"f\":\"{filename}\",\"lit\":\"{json:x} a\\\\b {random:1|2}\",\"nl\":\"%n\"}"}"#)
        .unwrap();
        let d = u.render_data(Some("say \"hi\"\n"), "n.txt");
        assert_eq!(d, "{\"t\":\"say \\\"hi\\\"\\n\",\"f\":\"n.txt\",\"lit\":\"{json:x} a\\\\b {random:1|2}\",\"nl\":\"\n\"}");
        let x = CustomUploader { body: "XML".into(), data: "<t>{input}</t>".into(), ..u };
        assert_eq!(x.render_data(Some("a<b"), ""), "<t>a&lt;b</t>");
    }

    #[test]
    fn name_parser_in_request_values() {
        let y = chrono::Local::now().format("%Y").to_string();
        assert_eq!(name_parse("v-%y"), format!("v-{y}"));
        assert_eq!(name_parse("\\%y"), "\\%y");
        assert_eq!(name_parse("a%nb"), "a\nb");
        assert_eq!(name_parse("plain"), "plain");
    }

    #[test]
    fn sharex_issue_report() {
        let mut u = parse(IMGUR_LIKE).unwrap();
        assert!(sharex_issues(&u).is_empty());
        u.url = "{regex:id=(\\d+)|1}".into();
        u.headers.insert("X".into(), "a|b".into());
        let issues = sharex_issues(&u);
        assert!(issues.contains(&("URL".into(), "\\d".into())), "{issues:?}");
        assert!(issues.contains(&("Headers.X".into(), "|".into())), "{issues:?}");
    }

    #[test]
    fn templates_are_valid_sharex_files() {
        for t in Template::ALL {
            let json = export(&t.build("T"));
            let u = parse(&json).unwrap_or_else(|e| panic!("{t:?}: {e:#}"));
            assert_eq!(export(&u), json, "{t:?} round-trips");
            assert!(sharex_issues(&u).is_empty(), "{t:?}");
            assert!(!u.destination_kinds().is_empty() || u.is_sharing_service());
        }
        assert!(template("x").contains("\"FileFormName\": \"file\""));
    }

    #[test]
    fn rejects_bad_files() {
        assert!(parse("not json").is_err());
        assert!(parse(r#"{"Name":"x","DestinationType":"ImageUploader","RequestURL":"file:///etc/passwd"}"#).is_err());
        assert!(parse(r#"{"Name":"x","DestinationType":"Nothing","RequestURL":"https://a"}"#).is_err());
        assert!(parse(r#"{"Name":"x","DestinationType":"ImageUploader","RequestURL":"https://a","RequestMethod":"TRACE"}"#).is_err());
        assert!(parse(r#"{"Name":"x","DestinationType":"ImageUploader","RequestURL":"https://a","Headers":{"Bad\r\nName":"v"}}"#).is_err());
        let big = format!(r#"{{"Name":"{}","DestinationType":"ImageUploader","RequestURL":"https://a"}}"#, "x".repeat(2 * 1024 * 1024));
        assert!(parse(&big).is_err());
    }

    #[test]
    fn import_sanitizes_name() {
        let src = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(src.path(), IMGUR_LIKE.replace("My Host", "../../evil/host")).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let p = import_into(src.path(), dir.path()).unwrap();
        assert_eq!(p.parent().unwrap(), dir.path());
        assert!(p.file_name().unwrap().to_string_lossy().ends_with(".sxcu"));
        let loaded = load_dir(dir.path());
        assert_eq!(loaded.len(), 1);
    }

    #[test]
    fn imports_keep_existing_uploaders() {
        let (src, dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let file = |name: &str, json: &str| {
            let p = src.path().join(name);
            std::fs::write(&p, json).unwrap();
            p
        };
        let mine = file("mine.sxcu", IMGUR_LIKE);
        let other = file("other.sxcu", &IMGUR_LIKE.replace("api.example.com", "other.example.com"));
        let bad = file("bad.sxcu", "{");
        let third = file("third.sxcu", &IMGUR_LIKE.replace("My Host", "Third"));
        let first = import_into(&mine, dir.path()).unwrap();
        // The bad file is reported, the others are imported.
        let (n, e) = import_all(&[bad, other, third], dir.path());
        assert_eq!(n, 2);
        assert!(format!("{:#}", e.unwrap()).contains("bad.sxcu"));
        let all = load_dir(dir.path());
        let url = |name: &str| all.iter().find(|u| u.name == name).map(|u| u.request_url.clone());
        assert_eq!(url("My Host").as_deref(), Some("https://api.example.com/upload"), "the one in use is unchanged");
        assert_eq!(url("My Host (2)").as_deref(), Some("https://other.example.com/upload"));
        assert!(url("Third").is_some());
        // The same file again adds nothing.
        assert_eq!(import_into(&mine, dir.path()).unwrap(), first);
        assert_eq!(load_dir(dir.path()).len(), 3);
    }

    #[test]
    fn cancelled_question_is_not_a_failure() {
        // Nothing listens there: the question comes before anything is sent.
        let u = parse(&IMGUR_LIKE.replace("{filename}", "{inputbox:Title|x}").replace("https://api.example.com", "http://127.0.0.1:9")).unwrap();
        let env = crate::mock::Env::new();
        let ask = |_| None;
        let ctx = UploadContext { interact: Some(&ask), ..env.ctx() };
        let data = UploadData::Bytes { data: std::sync::Arc::new(vec![1]), name: "a.png".into(), mime: "image/png".into() };
        let e = crate::upload(&crate::Registry::new(vec![u]), "custom:My Host", &ctx, &data).unwrap_err();
        assert!(crate::is_cancelled(&e), "{e:#}");
    }

    #[test]
    fn a_form_body_sends_its_own_content_type_only() {
        use crate::mock::{serve, Env, Reply};
        let data = UploadData::Bytes { data: std::sync::Arc::new(b"PNG".to_vec()), name: "a.png".into(), mime: "image/png".into() };
        let content_types = |body: &str, ct_name: &str| {
            let (base, rx) = serve(1, |_| Reply::ok(r#"{"data":{"link":"https://i.example/1"}}"#));
            let json = IMGUR_LIKE
                .replace("https://api.example.com/upload", &format!("{base}/upload"))
                .replace(r#""Bearer abc123""#, &format!(r#""Bearer abc123", "{ct_name}": "multipart/form-data""#))
                .replace("MultipartFormData", body);
            let env = Env::new();
            crate::upload(&crate::Registry::new(vec![parse(&json).unwrap()]), "custom:My Host", &env.ctx(), &data).unwrap();
            let req = rx.recv().unwrap();
            req.headers.iter().filter(|(k, _)| k.eq_ignore_ascii_case("content-type")).map(|(_, v)| v.clone()).collect::<Vec<_>>()
        };
        let multipart = content_types("MultipartFormData", "Content-Type");
        assert!(multipart.len() == 1 && multipart[0].contains("boundary="), "{multipart:?}");
        let form = content_types("FormURLEncoded", "content-TYPE");
        assert_eq!(form, ["application/x-www-form-urlencoded"]);
        // Other bodies keep the user's header.
        assert_eq!(content_types("Binary", "Content-Type"), ["multipart/form-data"]);
    }

    #[test]
    fn an_unusable_2xx_answer_keeps_the_response_and_is_not_retryable() {
        use crate::mock::{serve, Env, Reply};
        let data = UploadData::Bytes { data: std::sync::Arc::new(b"PNG".to_vec()), name: "a.png".into(), mime: "image/png".into() };
        let env = Env::new();
        let run = |reply: Reply, url: &str| {
            let (base, _rx) = serve(1, move |_| Reply { status: reply.status, headers: reply.headers.clone(), body: reply.body.clone() });
            let json = IMGUR_LIKE.replace("https://api.example.com/upload", &format!("{base}/upload")).replace("{json:data.link}", url);
            crate::upload(&crate::Registry::new(vec![parse(&json).unwrap()]), "custom:My Host", &env.ctx(), &data).unwrap_err()
        };
        // Can't be parsed, no link, and a link that isn't one.
        for (body, url) in [("<html>oops</html>", "{json:data.link}"), (r#"{"data":{}}"#, "{json:data.link}"), (r#"{"data":{"link":"javascript:x"}}"#, "{json:data.link}")] {
            let e = run(Reply::ok(body), url);
            assert!(crate::is_unusable_answer(&e) && !crate::is_retryable(&e), "{e:#}");
            assert!(format!("{e:#}").contains(body), "the answer is shown: {e:#}");
        }
        // Error statuses: only server errors and 429 are worth another try.
        for (status, retry) in [(500, true), (503, true), (429, true), (400, false), (404, false)] {
            let e = run(Reply { status, headers: vec![], body: "no".into() }, "{json:data.link}");
            assert_eq!(crate::is_retryable(&e), retry, "{status}: {e:#}");
            assert!(!crate::is_unusable_answer(&e));
        }
    }

    #[test]
    fn save_json_renames_and_refuses_clobber() {
        let dir = tempfile::tempdir().unwrap();
        let (u, p1) = save_json(&template("First"), dir.path(), None).unwrap();
        assert_eq!(u.name, "First");
        assert!(p1.exists());
        // Rename: the old file goes away.
        let (_, p2) = save_json(&template("Second"), dir.path(), Some(&p1)).unwrap();
        assert!(!p1.exists() && p2.exists());
        // A new uploader may not overwrite an existing one.
        assert!(save_json(&template("Second"), dir.path(), None).is_err());
        // Saving in place works.
        assert!(save_json(&template("Second"), dir.path(), Some(&p2)).is_ok());
        // Invalid JSON and missing fields are rejected without touching the file.
        assert!(save_json("{", dir.path(), Some(&p2)).is_err());
        assert!(save_json(&template("Second").replace("https://example.com/api/upload", ""), dir.path(), Some(&p2)).is_err());
        assert!(p2.exists());
        // Changing only the letter case keeps the uploader (one file on any file system).
        let (u, p3) = save_json(&template("SECOND"), dir.path(), Some(&p2)).unwrap();
        assert_eq!(u.name, "SECOND");
        assert!(p3.exists());
        let files = list_dir(dir.path());
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].uploader.as_ref().unwrap().name, "SECOND");
        // A broken file is listed with its error.
        std::fs::write(dir.path().join("broken.sxcu"), "nope").unwrap();
        let files = list_dir(dir.path());
        assert_eq!(files.len(), 2);
        assert!(files.iter().any(|f| f.uploader.is_err()));
    }
}
