//! Realistic ShareX `.sxcu` samples (modern ShareX 13+ and legacy ShareX 12 syntax),
//! parsed and run end to end against the local mock server.

use std::sync::Arc;

use ureq::http::Method;

use crate::mock::{serve, Env, Reply};
use crate::multipart;
use crate::sxcu::{self, BodyType};
use crate::{upload, DataKind, Registry, UploadData};

/// Point a sample at the mock server.
fn at(sample: &str, base: &str) -> sxcu::CustomUploader {
    sxcu::parse(&sample.replace("BASE", base)).unwrap_or_else(|e| panic!("sample does not parse: {e:#}"))
}

fn run(u: sxcu::CustomUploader, data: &UploadData) -> anyhow::Result<crate::UploadResult> {
    let id = u.id();
    let reg = Registry::new(vec![u]);
    let env = Env::new();
    upload(&reg, &id, &env.ctx(), data)
}

fn png() -> UploadData {
    UploadData::Bytes { data: Arc::new(b"\x89PNG-DATA".to_vec()), name: "shot 1.png".into(), mime: "image/png".into() }
}

fn text() -> UploadData {
    UploadData::Text { text: "hello \"world\"\nline 2 & more".into(), name: "note.txt".into() }
}

fn parts(req: &crate::mock::Received) -> Vec<multipart::ParsedPart> {
    let ct = req.header("content-type").expect("content-type");
    assert!(ct.starts_with("multipart/form-data"), "{ct}");
    multipart::parse(&req.body, ct.split("boundary=").nth(1).unwrap())
}

fn form(req: &crate::mock::Received) -> Vec<(String, String)> {
    assert_eq!(req.header("content-type"), Some("application/x-www-form-urlencoded"));
    url::form_urlencoded::parse(&req.body).into_owned().collect()
}

// ---------------------------------------------------------------------------- samples

/// Imgur-style: multipart, auth header, arguments, JSON paths, nested `{regex}` over `{outputurl}`.
const IMGUR_STYLE: &str = r#"{
  "Version": "16.1.0",
  "Name": "Imgur style",
  "DestinationType": "ImageUploader, FileUploader",
  "RequestMethod": "POST",
  "RequestURL": "BASE/3/image",
  "Headers": { "Authorization": "Client-ID abc123", "X-Name": "{filename}" },
  "Body": "MultipartFormData",
  "Arguments": { "type": "file", "title": "{filename}", "album": "" },
  "FileFormName": "image",
  "URL": "{json:data.link}",
  "ThumbnailURL": "{regex:{outputurl}|^(.+)\\\\.png$|1}m.png",
  "DeletionURL": "https://imgur.example/delete/{json:data.deletehash}",
  "ErrorMessage": "{json:data.error}"
}"#;

/// Pomf clone: `files[]`, array index, all three destination types.
const POMF_STYLE: &str = r#"{
  "Version": "13.7.0",
  "Name": "Pomf style",
  "DestinationType": "ImageUploader, TextUploader, FileUploader",
  "RequestMethod": "POST",
  "RequestURL": "BASE/upload.php",
  "Body": "MultipartFormData",
  "FileFormName": "files[]",
  "URL": "{json:files[0].url}",
  "ErrorMessage": "{json:description}"
}"#;

/// XML API (Flickr/old ImageShack style) with XPath and attribute selection.
const XML_STYLE: &str = r#"{
  "Version": "14.0.1",
  "Name": "XML host",
  "DestinationType": "ImageUploader",
  "RequestURL": "BASE/api/upload.xml",
  "Body": "MultipartFormData",
  "FileFormName": "media",
  "URL": "{xml:/rsp/image/url}",
  "ThumbnailURL": "{xml://thumb/@href}",
  "DeletionURL": "{xml:/rsp/image/delete}"
}"#;

/// Paste service: urlencoded body and a plain-text `{response}` that ends in a newline.
const PASTE_FORM: &str = r#"{
  "Version": "15.0.0",
  "Name": "Paste form",
  "DestinationType": "TextUploader",
  "RequestMethod": "POST",
  "RequestURL": "BASE/api/",
  "Body": "FormURLEncoded",
  "Arguments": { "content": "{input}", "title": "{filename}", "expiry": "1d" },
  "URL": "{response}"
}"#;

/// JSON body (`{input}`/`{filename}` and name-parser tokens only, as in ShareX),
/// `{base64}` basic auth and `{random}` choices in headers.
const JSON_BODY: &str = r#"{
  "Version": "16.0.0",
  "Name": "JSON paste",
  "DestinationType": "TextUploader",
  "RequestMethod": "POST",
  "RequestURL": "BASE/documents",
  "Headers": { "Authorization": "Basic {base64:user:p\\|w}", "X-Mirror": "{random:eu|us}" },
  "Body": "JSON",
  "Data": "{\"text\":\"{input}\",\"name\":\"{FileName}\",\"literal\":\"{base64:x} \\\\ {random:1|2}\",\"year\":\"%y\"}",
  "URL": "BASE/{json:key}",
  "DeletionURL": "BASE/delete/{json:key}/{json:secret}"
}"#;

/// Binary PUT (transfer.sh style) with URL and deletion link taken from headers.
const BINARY_PUT: &str = r#"{
  "Version": "15.0.0",
  "Name": "Binary PUT",
  "DestinationType": "ImageUploader, FileUploader",
  "RequestMethod": "PUT",
  "RequestURL": "BASE/put/{filename}",
  "Headers": { "Max-Days": "7" },
  "Body": "Binary",
  "URL": "{header:Location}",
  "DeletionURL": "{header:X-Url-Delete}"
}"#;

/// URL shortener using GET + query parameters (no body).
const SHORTENER_GET: &str = r#"{
  "Version": "15.0.0",
  "Name": "Short GET",
  "DestinationType": "URLShortener",
  "RequestMethod": "GET",
  "RequestURL": "BASE/yourls-api.php",
  "Parameters": { "signature": "s3cr3t", "action": "shorturl", "format": "json", "url": "{input}" },
  "Body": "None",
  "URL": "{json:shorturl}",
  "ErrorMessage": "{json:message}"
}"#;

/// Hand-written modern file without `Version` (common for generated configs).
const NO_VERSION_MODERN: &str = r#"{
  "Name": "No version",
  "DestinationType": "ImageUploader",
  "RequestMethod": "POST",
  "RequestURL": "BASE/api/upload",
  "Body": "MultipartFormData",
  "FileFormName": "file",
  "Headers": { "token": "abc", "X-File": "name={filename}" },
  "URL": "{json:data.url}",
  "DeletionURL": "https://nv.example/delete/{json:data.delete}"
}"#;

/// ShareX 12 file: `RequestType`, `ResponseType`, `RegexList`, `$…$` syntax, no `Body`.
const LEGACY_POST: &str = r#"{
  "Name": "Legacy POST",
  "DestinationType": "ImageUploader, FileUploader",
  "RequestType": "POST",
  "RequestURL": "BASE/upload.php",
  "FileFormName": "file",
  "Arguments": { "key": "k-$filename$" },
  "ResponseType": "Text",
  "RegexList": [ "\"hash\":\"(\\w+)\"" ],
  "URL": "$json:files[0].url$",
  "ThumbnailURL": "BASE/thumb/$regex:1,1$.jpg",
  "DeletionURL": "BASE/del?h=$regex:1,1$"
}"#;

/// ShareX 12 GET shortener: arguments were sent in the query string.
const LEGACY_GET_SHORTENER: &str = r#"{
  "Name": "Legacy GET",
  "DestinationType": "URLShortener",
  "RequestType": "GET",
  "RequestURL": "BASE/api.php",
  "Arguments": { "url": "$input$", "format": "simple" },
  "ResponseType": "Text"
}"#;

/// ShareX 12 `ResponseType: RedirectionURL` ⇒ the final URL after redirects.
const LEGACY_REDIRECT: &str = r#"{
  "Version": "12.4.1",
  "Name": "Legacy redirect",
  "DestinationType": "FileUploader",
  "RequestType": "POST",
  "RequestURL": "BASE/up",
  "FileFormName": "f",
  "ResponseType": "RedirectionURL"
}"#;

/// A service that answers HTTP 200 with an error document.
const ERROR_ON_200: &str = r#"{
  "Version": "15.0.0",
  "Name": "Error200",
  "DestinationType": "FileUploader",
  "RequestURL": "BASE/up",
  "Body": "MultipartFormData",
  "FileFormName": "file",
  "URL": "{json:data.link}",
  "ErrorMessage": "{json:error.message}"
}"#;

/// `Body: None` POST with parameters only, and an `{inputbox}` with a default value.
const POST_NO_BODY: &str = r#"{
  "Version": "15.0.0",
  "Name": "Post none",
  "DestinationType": "URLShortener",
  "RequestMethod": "POST",
  "RequestURL": "BASE/shorten",
  "Parameters": { "u": "{input}", "slug": "{inputbox:Custom slug|auto}" },
  "Body": "None",
  "URL": "{response}"
}"#;

// ---------------------------------------------------------------------------- parsing

#[test]
fn samples_parse() {
    let b = "https://h.example";
    let u = at(IMGUR_STYLE, b);
    assert_eq!(u.body_type(), BodyType::MultipartFormData);
    assert_eq!(u.destination_kinds(), vec![DataKind::Image, DataKind::File]);
    assert_eq!(at(POMF_STYLE, b).destination_kinds(), vec![DataKind::Image, DataKind::Text, DataKind::File]);
    assert_eq!(at(PASTE_FORM, b).body_type(), BodyType::FormUrlEncoded);
    assert_eq!(at(JSON_BODY, b).body_type(), BodyType::Json);
    let bin = at(BINARY_PUT, b);
    assert_eq!((bin.body_type(), bin.method()), (BodyType::Binary, Method::PUT));
    let s = at(SHORTENER_GET, b);
    assert_eq!((s.body_type(), s.method(), s.destination_kinds()), (BodyType::None, Method::GET, vec![DataKind::Url]));

    // Version-less modern file: modern syntax must survive untouched.
    let nv = at(NO_VERSION_MODERN, b);
    assert_eq!(nv.url, "{json:data.url}");
    assert_eq!(nv.deletion_url, "https://nv.example/delete/{json:data.delete}");
    assert_eq!(nv.headers["X-File"], "name={filename}");
    assert_eq!(nv.body_type(), BodyType::MultipartFormData);

    // Legacy POST: converted, multipart like ShareX's own migration.
    let l = at(LEGACY_POST, b);
    assert_eq!(l.url, "{json:files[0].url}");
    assert_eq!(l.arguments["key"], "k-{filename}");
    // RegexList entries are inlined: the converted file is plain ShareX syntax.
    assert_eq!(l.thumbnail_url, format!("{b}/thumb/{{regex:\"hash\":\"(\\\\w+)\"|1}}.jpg"));
    assert!(sxcu::sharex_issues(&l).is_empty());
    assert_eq!(l.body_type(), BodyType::MultipartFormData);
    assert_eq!(sxcu::parse(&sxcu::export(&l)).unwrap(), l, "export → parse is stable");

    // Legacy GET: arguments become query parameters, no body.
    let g = at(LEGACY_GET_SHORTENER, b);
    assert_eq!(g.body_type(), BodyType::None);
    assert!(g.arguments.is_empty());
    assert_eq!(g.parameters["url"], "{input}");
    assert_eq!(g.method(), Method::GET);

    assert_eq!(at(LEGACY_REDIRECT, b).url, "{responseurl}");
}

#[test]
fn legacy_location_header_and_mixed_strings() {
    let u = sxcu::parse(
        r#"{"Name":"L","DestinationType":"FileUploader","RequestType":"PUT","RequestURL":"https://h.example/$filename$",
            "ResponseType":"LocationHeader","DeletionURL":"https://h.example/d/$header:X-Id$ {not a function}"}"#,
    )
    .unwrap();
    assert_eq!(u.url, "{header:Location}");
    assert_eq!(u.request_url, "https://h.example/{filename}");
    assert_eq!(u.deletion_url, "https://h.example/d/{header:X-Id} \\{not a function\\}");
    assert_eq!(u.body_type(), BodyType::None);
}

#[test]
fn destination_type_variants() {
    for (dt, kinds) in [
        ("ImageUploader", vec![DataKind::Image]),
        ("TextUploader|FileUploader", vec![DataKind::Text, DataKind::File]),
        (" imageuploader ,URLShortener ", vec![DataKind::Image, DataKind::Url]),
        ("URLSharingService", vec![]),
    ] {
        let u = sxcu::parse(&format!(r#"{{"Version":"15.0.0","Name":"x","DestinationType":"{dt}","RequestURL":"https://a.example"}}"#)).unwrap();
        assert_eq!(u.destination_kinds(), kinds, "{dt}");
    }
}

// ---------------------------------------------------------------------------- end to end

#[test]
fn e2e_imgur_style() {
    let (base, rx) = serve(1, |_| {
        Reply::ok(r#"{"data":{"id":"AbC","link":"https://i.example/AbC.png","deletehash":"DH1"},"success":true,"status":200}"#)
    });
    let r = run(at(IMGUR_STYLE, &base), &png()).unwrap();
    assert_eq!(r.url.as_deref(), Some("https://i.example/AbC.png"));
    assert_eq!(r.thumbnail_url.as_deref(), Some("https://i.example/AbCm.png"));
    assert_eq!(r.deletion_url.as_deref(), Some("https://imgur.example/delete/DH1"));
    let req = rx.recv().unwrap();
    assert_eq!((req.method.as_str(), req.path.as_str()), ("POST", "/3/image"));
    assert_eq!(req.header("authorization"), Some("Client-ID abc123"));
    assert_eq!(req.header("x-name"), Some("shot 1.png"));
    let p = parts(&req);
    let field = |n: &str| p.iter().find(|x| x.0 == n).unwrap_or_else(|| panic!("no field {n}"));
    assert_eq!(field("type").3, b"file");
    assert_eq!(field("title").3, b"shot 1.png");
    assert_eq!(field("album").3, b"");
    let img = field("image");
    assert_eq!((img.1.as_deref(), img.2.as_deref(), img.3.as_slice()), (Some("shot 1.png"), Some("image/png"), &b"\x89PNG-DATA"[..]));
}

#[test]
fn e2e_error_message_on_http_error() {
    let (base, _rx) = serve(1, |_| Reply { status: 400, headers: vec![], body: r#"{"data":{"error":"Invalid client"},"success":false}"#.into() });
    let e = run(at(IMGUR_STYLE, &base), &png()).unwrap_err().to_string();
    assert!(e.contains("HTTP 400") && e.contains("Invalid client"), "{e}");
}

#[test]
fn e2e_pomf_text_as_file() {
    let (base, rx) = serve(1, |_| Reply::ok(r#"{"success":true,"files":[{"hash":"h","name":"note.txt","url":"https://p.example/x.txt","size":5}]}"#));
    let r = run(at(POMF_STYLE, &base), &text()).unwrap();
    assert_eq!(r.url.as_deref(), Some("https://p.example/x.txt"));
    let req = rx.recv().unwrap();
    let p = parts(&req);
    assert_eq!(p.len(), 1);
    assert_eq!(p[0].0, "files[]");
    assert_eq!(p[0].1.as_deref(), Some("note.txt"));
    assert_eq!(p[0].3, "hello \"world\"\nline 2 & more".as_bytes());
}

#[test]
fn e2e_xml_response() {
    let (base, _rx) = serve(1, |_| {
        Reply::ok(r#"<?xml version="1.0" encoding="UTF-8"?><rsp stat="ok"><image><url>https://x.example/1.png?a=1&amp;b=2</url><thumb href="https://x.example/t/1.png"/><delete><![CDATA[https://x.example/del/1]]></delete></image></rsp>"#)
    });
    let r = run(at(XML_STYLE, &base), &png()).unwrap();
    assert_eq!(r.url.as_deref(), Some("https://x.example/1.png?a=1&b=2"));
    assert_eq!(r.thumbnail_url.as_deref(), Some("https://x.example/t/1.png"));
    assert_eq!(r.deletion_url.as_deref(), Some("https://x.example/del/1"));
}

#[test]
fn e2e_form_urlencoded_and_trailing_newline() {
    let (base, rx) = serve(1, |_| Reply::ok("https://paste.example/abcd\n"));
    let r = run(at(PASTE_FORM, &base), &text()).unwrap();
    assert_eq!(r.url.as_deref(), Some("https://paste.example/abcd"));
    let req = rx.recv().unwrap();
    let f = form(&req);
    assert!(f.contains(&("content".into(), "hello \"world\"\nline 2 & more".into())), "{f:?}");
    assert!(f.contains(&("title".into(), "note.txt".into())));
    assert!(f.contains(&("expiry".into(), "1d".into())));
}

#[test]
fn e2e_json_body_nested_functions() {
    use base64::Engine;
    let (base, rx) = serve(1, |_| Reply::ok(r#"{"key":"k42","secret":"s9"}"#));
    let r = run(at(JSON_BODY, &base), &text()).unwrap();
    assert_eq!(r.url, Some(format!("{base}/k42")));
    assert_eq!(r.deletion_url, Some(format!("{base}/delete/k42/s9")));
    let req = rx.recv().unwrap();
    assert_eq!(req.header("content-type"), Some("application/json"));
    let b64 = base64::engine::general_purpose::STANDARD;
    assert_eq!(req.header("authorization"), Some(format!("Basic {}", b64.encode("user:p|w")).as_str()));
    assert!(matches!(req.header("x-mirror"), Some("eu" | "us")));
    let v: serde_json::Value = serde_json::from_slice(&req.body).unwrap();
    assert_eq!(v["text"], "hello \"world\"\nline 2 & more");
    assert_eq!(v["name"], "note.txt");
    // ShareX does not run other functions or escapes in Data: they are sent as written.
    assert_eq!(v["literal"], "{base64:x} \\ {random:1|2}");
    assert_eq!(v["year"], chrono::Local::now().format("%Y").to_string());
}

#[test]
fn e2e_binary_put_headers() {
    let (base, rx) = serve(1, |_| Reply {
        status: 201,
        headers: vec![("Location".into(), "https://t.example/Zz/shot.png".into()), ("X-Url-Delete".into(), "https://t.example/Zz/shot.png/DEL".into())],
        body: "created".into(),
    });
    let r = run(at(BINARY_PUT, &base), &png()).unwrap();
    assert_eq!(r.url.as_deref(), Some("https://t.example/Zz/shot.png"));
    assert_eq!(r.deletion_url.as_deref(), Some("https://t.example/Zz/shot.png/DEL"));
    let req = rx.recv().unwrap();
    assert_eq!((req.method.as_str(), req.path.as_str()), ("PUT", "/put/shot%201.png"));
    assert_eq!(req.header("content-type"), Some("image/png"));
    assert_eq!(req.header("max-days"), Some("7"));
    assert_eq!(req.body, b"\x89PNG-DATA");
}

#[test]
fn e2e_get_shortener_and_error() {
    let (base, rx) = serve(2, |r| {
        if r.path.contains("bad") {
            Reply { status: 400, headers: vec![], body: r#"{"status":"fail","message":"missing or malformed URL"}"#.into() }
        } else {
            Reply::ok(r#"{"status":"success","shorturl":"https://sho.rt/1"}"#)
        }
    });
    let u = at(SHORTENER_GET, &base);
    let reg = Registry::new(vec![u]);
    let env = Env::new();
    assert_eq!(crate::shorten_link(&reg, "custom:Short GET", &env.ctx(), "https://long.example/a b?x=1&y=2").unwrap().url, "https://sho.rt/1");
    let req = rx.recv().unwrap();
    assert_eq!(req.method, "GET");
    assert!(req.body.is_empty());
    let q: Vec<(String, String)> = url::Url::parse(&format!("http://x{}", req.path)).unwrap().query_pairs().into_owned().collect();
    assert!(q.contains(&("url".into(), "https://long.example/a b?x=1&y=2".into())), "{q:?}");
    assert!(q.contains(&("signature".into(), "s3cr3t".into())));
    let e = crate::shorten_link(&reg, "custom:Short GET", &env.ctx(), "https://bad.example/").unwrap_err().to_string();
    assert!(e.contains("missing or malformed URL"), "{e}");
}

#[test]
fn e2e_version_less_modern_file() {
    let (base, rx) = serve(1, |_| Reply::ok(r#"{"data":{"url":"https://nv.example/f.png","delete":"f-del"}}"#));
    let r = run(at(NO_VERSION_MODERN, &base), &png()).unwrap();
    assert_eq!(r.url.as_deref(), Some("https://nv.example/f.png"));
    assert_eq!(r.deletion_url.as_deref(), Some("https://nv.example/delete/f-del"));
    let req = rx.recv().unwrap();
    assert_eq!(req.header("token"), Some("abc"));
    assert_eq!(req.header("x-file"), Some("name=shot 1.png"));
}

#[test]
fn e2e_legacy_post_with_regex_list() {
    let (base, rx) = serve(1, |_| Reply::ok(r#"{"success":true,"hash":"H77","files":[{"url":"https://l.example/H77.png"}]}"#));
    let r = run(at(LEGACY_POST, &base), &png()).unwrap();
    assert_eq!(r.url.as_deref(), Some("https://l.example/H77.png"));
    assert_eq!(r.thumbnail_url, Some(format!("{base}/thumb/H77.jpg")));
    assert_eq!(r.deletion_url, Some(format!("{base}/del?h=H77")));
    let req = rx.recv().unwrap();
    let p = parts(&req);
    assert!(p.iter().any(|x| x.0 == "key" && x.3 == b"k-shot 1.png"));
    assert!(p.iter().any(|x| x.0 == "file" && x.3 == b"\x89PNG-DATA"));
}

#[test]
fn e2e_legacy_get_shortener() {
    let (base, rx) = serve(1, |_| Reply::ok("https://lg.example/q\r\n"));
    let reg = Registry::new(vec![at(LEGACY_GET_SHORTENER, &base)]);
    let env = Env::new();
    assert_eq!(crate::shorten_link(&reg, "custom:Legacy GET", &env.ctx(), "https://long.example/").unwrap().url, "https://lg.example/q");
    let req = rx.recv().unwrap();
    assert_eq!(req.method, "GET");
    assert!(req.path.starts_with("/api.php?") && req.path.contains("url=https%3A%2F%2Flong.example%2F"), "{}", req.path);
    assert!(req.body.is_empty());
}

#[test]
fn e2e_legacy_redirection_url() {
    let (base, rx) = serve(2, |r| if r.path == "/up" { Reply::redirect(302, "/view/abc") } else { Reply::ok("<html>file page</html>") });
    let r = run(at(LEGACY_REDIRECT, &base), &png()).unwrap();
    assert_eq!(r.url, Some(format!("{base}/view/abc")));
    assert_eq!(rx.recv().unwrap().method, "POST");
    assert_eq!(rx.recv().unwrap().method, "GET");
}

#[test]
fn e2e_error_message_on_http_200() {
    let (base, _rx) = serve(1, |_| Reply::ok(r#"{"success":false,"error":{"message":"File type not allowed"}}"#));
    let e = run(at(ERROR_ON_200, &base), &png()).unwrap_err().to_string();
    assert!(e.contains("File type not allowed"), "{e}");
}

#[test]
fn e2e_empty_or_unparsable_url_is_an_error() {
    // No ErrorMessage configured: the error mentions the response.
    let sample = ERROR_ON_200.replace(r#""ErrorMessage": "{json:error.message}""#, r#""ThumbnailURL": """#);
    let (base, _rx) = serve(1, |_| Reply::ok(r#"{"ok":true}"#));
    let e = run(at(&sample, &base), &png()).unwrap_err().to_string();
    assert!(e.contains("could not parse") && e.contains("\"ok\""), "{e}");
    // `{response}` of an empty body.
    let (base, _rx) = serve(1, |_| Reply::ok("  \n"));
    let e = run(at(PASTE_FORM, &base), &text()).unwrap_err().to_string();
    assert!(e.contains("returned no URL"), "{e}");
}

#[test]
fn e2e_bad_thumbnail_does_not_fail_upload() {
    let sample = IMGUR_STYLE.replace(r#""ThumbnailURL": "{regex:{outputurl}|^(.+)\\\\.png$|1}m.png""#, r#""ThumbnailURL": "{json:data.thumb.missing}""#);
    let (base, _rx) = serve(1, |_| Reply::ok(r#"{"data":{"link":"https://i.example/a.png","deletehash":"D"}}"#));
    let r = run(at(&sample, &base), &png()).unwrap();
    assert_eq!(r.url.as_deref(), Some("https://i.example/a.png"));
    assert_eq!(r.thumbnail_url, None);
    assert_eq!(r.deletion_url.as_deref(), Some("https://imgur.example/delete/D"));
}

#[test]
fn e2e_post_without_body_and_inputbox_default() {
    let (base, rx) = serve(1, |_| Reply::ok("https://s.example/auto"));
    let reg = Registry::new(vec![at(POST_NO_BODY, &base)]);
    let env = Env::new();
    assert_eq!(crate::shorten_link(&reg, "custom:Post none", &env.ctx(), "https://long.example/").unwrap().url, "https://s.example/auto");
    let req = rx.recv().unwrap();
    assert_eq!(req.method, "POST");
    assert!(req.body.is_empty());
    assert!(req.path.contains("slug=auto"), "{}", req.path);
}

#[test]
fn e2e_request_url_from_random_function() {
    let (base, rx) = serve(1, |_| Reply::ok("https://r.example/1"));
    let sample = r#"{"Version":"15.0.0","Name":"Rand","DestinationType":"FileUploader","RequestURL":"{random:BASE|BASE}/up/{filename}",
        "Body":"MultipartFormData","FileFormName":"file"}"#;
    let r = run(at(sample, &base), &png()).unwrap();
    assert_eq!(r.url.as_deref(), Some("https://r.example/1"));
    assert_eq!(rx.recv().unwrap().path, "/up/shot%201.png");
}

// ---------------------------------------------------------------------------- real-world files

/// The full example from ShareX's custom uploader documentation (every field).
const SHAREX_DOCS_EXAMPLE: &str = r#"{
  "Version": "17.0.0",
  "Name": "Example",
  "DestinationType": "ImageUploader, TextUploader, FileUploader",
  "RequestMethod": "POST",
  "RequestURL": "https://example.com/upload.php",
  "Parameters": { "api_key": "eUM14R4g4pMS", "private": "true" },
  "Headers": { "Authorization": "Basic {base64:USERNAME:PASSWORD}" },
  "Body": "MultipartFormData",
  "Arguments": { "title": "{filename}", "month": "%mo" },
  "FileFormName": "file_image",
  "URL": "https://{random:subdomain1|subdomain2}.example.com/{json:files[0].url}",
  "ThumbnailURL": "{json:files[0].thumbnail}",
  "DeletionURL": "{json:files[0].deletion}",
  "ErrorMessage": "{json:error.message}"
}"#;

/// Typical public configs as services publish them (keys replaced by placeholders).
const REAL_WORLD: &[(&str, &str)] = &[
    ("imgbb", r#"{"Version":"14.0.1","Name":"ImgBB","DestinationType":"ImageUploader","RequestMethod":"POST","RequestURL":"https://api.imgbb.com/1/upload","Parameters":{"key":"API_KEY"},"Body":"MultipartFormData","FileFormName":"image","URL":"{json:data.url}","ThumbnailURL":"{json:data.thumb.url}","DeletionURL":"{json:data.delete_url}","ErrorMessage":"{json:error.message}"}"#),
    ("catbox", r#"{"Version":"13.4.0","Name":"Catbox","DestinationType":"ImageUploader, TextUploader, FileUploader","RequestMethod":"POST","RequestURL":"https://catbox.moe/user/api.php","Body":"MultipartFormData","Arguments":{"reqtype":"fileupload","userhash":""},"FileFormName":"fileToUpload"}"#),
    ("uguu", r#"{"Version":"15.0.0","Name":"Uguu","DestinationType":"ImageUploader, TextUploader, FileUploader","RequestMethod":"POST","RequestURL":"https://uguu.se/upload","Body":"MultipartFormData","FileFormName":"files[]","URL":"{json:files[0].url}"}"#),
    ("0x0", r#"{"Version":"16.0.1","Name":"0x0.st","DestinationType":"ImageUploader, TextUploader, FileUploader","RequestMethod":"POST","RequestURL":"https://0x0.st","Headers":{"User-Agent":"ShareX/16.0.1"},"Body":"MultipartFormData","FileFormName":"file","URL":"{response}","DeletionURL":"{header:X-Token}"}"#),
    ("hastebin", r#"{"Version":"13.1.0","Name":"Hastebin","DestinationType":"TextUploader","RequestMethod":"POST","RequestURL":"https://hastebin.example/documents","Body":"Binary","URL":"https://hastebin.example/{json:key}"}"#),
    ("isgd", r#"{"Version":"14.0.0","DestinationType":"URLShortener","RequestMethod":"GET","RequestURL":"https://is.gd/create.php","Parameters":{"format":"simple","url":"{input}"},"Body":"None"}"#),
    ("zipline", r#"{"Version":"15.0.0","Name":"Zipline","DestinationType":"ImageUploader, TextUploader, FileUploader","RequestMethod":"POST","RequestURL":"https://zipline.example/api/upload","Headers":{"Authorization":"TOKEN","Format":"RANDOM","Embed":"true"},"Body":"MultipartFormData","FileFormName":"file","URL":"{json:files[0]}","ErrorMessage":"{json:error}"}"#),
    ("xbackbone", r#"{"Version":"13.7.2","DestinationType":"ImageUploader, TextUploader, FileUploader","RequestMethod":"POST","RequestURL":"https://xb.example/upload","Body":"MultipartFormData","Arguments":{"token":"token_123"},"FileFormName":"upload","URL":"{json:url}","ThumbnailURL":"{json:url}/raw","DeletionURL":"{json:url}/delete/token_123"}"#),
    ("discord-webhook", r#"{"Version":"14.1.0","Name":"Discord","DestinationType":"ImageUploader, FileUploader","RequestMethod":"POST","RequestURL":"https://discord.com/api/webhooks/1/abc","Body":"MultipartFormData","Arguments":{"username":"ShareX","content":"%y-%mo-%d"},"FileFormName":"file","URL":"{json:attachments[0].url}"}"#),
    ("gist-json", r#"{"Version":"16.1.0","Name":"Gist","DestinationType":"TextUploader","RequestMethod":"POST","RequestURL":"https://api.github.com/gists","Headers":{"Authorization":"token XYZ","Accept":"application/vnd.github+json"},"Body":"JSON","Data":"{\"public\":false,\"files\":{\"{filename}\":{\"content\":\"{input}\"}}}","URL":"{json:html_url}","ErrorMessage":"{json:message}"}"#),
    ("xml-host", r#"{"Version":"13.7.2","Name":"XML","DestinationType":"ImageUploader","RequestMethod":"PUT","RequestURL":"https://x.example/up/{filename}","Body":"XML","Data":"<upload><name>{filename}</name></upload>","URL":"{xml:/rsp/url}"}"#),
    ("select-and-prompt", r#"{"Version":"17.0.0","Name":"Picker","DestinationType":"FileUploader","RequestMethod":"PATCH","RequestURL":"https://{select:eu|us}.example/{inputbox:Folder|shots}","Body":"Binary","URL":"{outputbox:Result|{response}}"}"#),
    ("sharing", r#"{"Version":"22.5.0","Name":"Share","DestinationType":"URLSharingService","RequestMethod":"DELETE","RequestURL":"https://share.example/api","Parameters":{"u":"{input}"},"Body":"FormURLEncoded","Arguments":{"a":"b"},"URL":"{responseurl}"}"#),
];

/// Every sample in this file, by name.
fn all_samples() -> Vec<(&'static str, &'static str)> {
    let mut v = vec![
        ("IMGUR_STYLE", IMGUR_STYLE),
        ("POMF_STYLE", POMF_STYLE),
        ("XML_STYLE", XML_STYLE),
        ("PASTE_FORM", PASTE_FORM),
        ("JSON_BODY", JSON_BODY),
        ("BINARY_PUT", BINARY_PUT),
        ("SHORTENER_GET", SHORTENER_GET),
        ("NO_VERSION_MODERN", NO_VERSION_MODERN),
        ("LEGACY_POST", LEGACY_POST),
        ("LEGACY_GET_SHORTENER", LEGACY_GET_SHORTENER),
        ("LEGACY_REDIRECT", LEGACY_REDIRECT),
        ("POST_NO_BODY", POST_NO_BODY),
        ("SHAREX_DOCS_EXAMPLE", SHAREX_DOCS_EXAMPLE),
        ("sxcu::IMGUR_LIKE", sxcu::tests::IMGUR_LIKE),
        ("sxcu::REGEX_HOST", sxcu::tests::REGEX_HOST),
        ("sxcu::LEGACY", sxcu::tests::LEGACY),
        ("sxcu::V13_OLD_SYNTAX", sxcu::tests::V13_OLD_SYNTAX),
        ("sxcu::SHORTENER", sxcu::tests::SHORTENER),
    ];
    v.extend(REAL_WORLD.iter().copied());
    v
}

#[test]
fn every_sample_round_trips() {
    for (name, sample) in all_samples() {
        let u = at(sample, "https://h.example");
        let json = sxcu::export(&u);
        let again = sxcu::parse(&json).unwrap_or_else(|e| panic!("{name}: export does not parse: {e:#}"));
        assert_eq!(again, u.to_sharex(), "{name}: parse → export → parse");
        assert_eq!(sxcu::export(&again), json, "{name}: export is stable");
        // What ShareX would read: known keys only, ShareX enum spellings, modern Version.
        let v: serde_json::Value = serde_json::from_str(&json).unwrap();
        for k in v.as_object().unwrap().keys() {
            assert!(
                ["Version", "Name", "DestinationType", "RequestMethod", "RequestURL", "Parameters", "Headers", "Body", "Arguments", "FileFormName", "Data", "URL", "ThumbnailURL", "DeletionURL", "ErrorMessage"]
                    .contains(&k.as_str()),
                "{name}: unexpected key {k}"
            );
        }
        assert!(v["DestinationType"].as_str().unwrap().split(", ").all(|d| sxcu::DESTINATION_TYPES.contains(&d)), "{name}");
        assert!(sxcu::METHODS.contains(&v["RequestMethod"].as_str().unwrap()), "{name}");
        assert!(sxcu::BODY_TYPES.contains(&v["Body"].as_str().unwrap()), "{name}");
        let ver = v["Version"].as_str().unwrap();
        let parts: Vec<u32> = ver.split('.').map(|p| p.parse().unwrap()).collect();
        assert!(parts > vec![13, 7, 1], "{name}: Version {ver} would be migrated again by ShareX");
        assert!(!json.contains("$json:") && !json.contains("legacyregex"), "{name}: old syntax left in {json}");
    }
}

#[test]
fn real_world_files_parse_as_expected() {
    let get = |n: &str| sxcu::parse(REAL_WORLD.iter().find(|(k, _)| *k == n).unwrap().1).unwrap();
    assert_eq!(get("isgd").name, "is.gd", "a missing name falls back to the host, like ShareX");
    assert_eq!(get("catbox").url, "");
    assert_eq!(get("sharing").destination_kinds(), vec![], "a sharing service is not a shortener");
    assert!(get("sharing").is_sharing_service());
    assert_eq!(get("sharing").method(), Method::DELETE);
    assert_eq!(get("xml-host").body_type(), BodyType::Xml);
    let d = sxcu::parse(SHAREX_DOCS_EXAMPLE).unwrap();
    assert_eq!(d.parameters["api_key"], "eUM14R4g4pMS");
    assert_eq!(d.file_form_name, "file_image");
    for (name, sample) in all_samples() {
        let u = at(sample, "https://h.example");
        assert!(sxcu::sharex_issues(&u).is_empty(), "{name}: {:?}", sxcu::sharex_issues(&u));
    }
}

#[test]
fn e2e_sharex_docs_example() {
    let (base, rx) = serve(1, |_| Reply::ok(r#"{"files":[{"url":"f/1.png","thumbnail":"https://t/1","deletion":"https://d/1"}]}"#));
    let sample = SHAREX_DOCS_EXAMPLE.replace("https://example.com/upload.php", &format!("{base}/upload.php"));
    let r = run(sxcu::parse(&sample).unwrap(), &png()).unwrap();
    let url = r.url.unwrap();
    assert!(url == "https://subdomain1.example.com/f/1.png" || url == "https://subdomain2.example.com/f/1.png", "{url}");
    assert_eq!(r.thumbnail_url.as_deref(), Some("https://t/1"));
    assert_eq!(r.deletion_url.as_deref(), Some("https://d/1"));
    let req = rx.recv().unwrap();
    assert_eq!(req.path, "/upload.php?api_key=eUM14R4g4pMS&private=true");
    use base64::Engine;
    assert_eq!(req.header("authorization").unwrap(), format!("Basic {}", base64::engine::general_purpose::STANDARD.encode("USERNAME:PASSWORD")));
    let p = parts(&req);
    assert!(p.iter().any(|x| x.0 == "file_image" && x.3 == b"\x89PNG-DATA"));
    assert!(p.iter().any(|x| x.0 == "title" && x.3 == b"shot 1.png"));
    let month = chrono::Local::now().format("%m").to_string();
    assert!(p.iter().any(|x| x.0 == "month" && x.3 == month.as_bytes()), "name parser runs on arguments");
}

#[test]
fn e2e_interactive_functions_and_outputbox_url() {
    use crate::syntax::Interaction;
    use std::sync::Mutex;
    let (base, rx) = serve(1, |_| Reply::ok("stored as 42"));
    let sample = REAL_WORLD.iter().find(|(k, _)| *k == "select-and-prompt").unwrap().1.replace("https://{select:eu|us}.example", &format!("{{select:{base}|http://unused.invalid}}"));
    let u = sxcu::parse(&sample).unwrap();
    let shown = Mutex::new(Vec::new());
    let interact = |i: Interaction| -> Option<String> {
        shown.lock().unwrap().push(i.clone());
        match i {
            Interaction::Select { choices } => Some(choices[0].clone()),
            Interaction::Input { .. } => Some("my folder".into()),
            Interaction::Output { .. } => None,
        }
    };
    let env = Env::new();
    let mut ctx = env.ctx();
    ctx.interact = Some(&interact);
    let id = u.id();
    let r = upload(&Registry::new(vec![u]), &id, &ctx, &png()).unwrap();
    // `URL: {outputbox:…}` shows the response and expects no URL.
    assert_eq!(r.url, None);
    assert_eq!(rx.recv().unwrap().path, "/my%20folder");
    let shown = shown.into_inner().unwrap();
    assert!(matches!(&shown[0], Interaction::Select { choices } if choices.len() == 2));
    assert_eq!(shown[1], Interaction::Input { title: "Folder".into(), default: "shots".into() });
    assert_eq!(shown[2], Interaction::Output { title: "Result".into(), text: "stored as 42".into() });
}

#[test]
fn e2e_filename_is_url_encoded_in_response_fields() {
    let (base, _rx) = serve(1, |_| Reply::ok("ok"));
    let sample = r#"{"Version":"17.0.0","Name":"Enc","DestinationType":"FileUploader","RequestURL":"BASE/u","Body":"Binary","URL":"https://cdn.example/{filename}"}"#;
    let r = run(at(sample, &base), &png()).unwrap();
    assert_eq!(r.url.as_deref(), Some("https://cdn.example/shot%201.png"));
}
