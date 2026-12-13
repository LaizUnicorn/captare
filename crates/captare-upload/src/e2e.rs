//! End-to-end tests against the local mock server.

use std::sync::Arc;

use crate::http::{Http, Monitor, Request};
use crate::mock::{serve, Env, Reply};
use crate::sxcu;
use crate::{multipart, upload, DataKind, Registry, UploadData};

fn mon(env: &Env) -> Monitor<'_> {
    static NOOP: fn(u64, u64) = |_, _| {};
    Monitor { progress: &NOOP, cancel: &env.cancel }
}

#[test]
fn sxcu_multipart_upload_end_to_end() {
    let (base, rx) = serve(1, |r| {
        assert_eq!(r.method, "POST");
        Reply::ok(r#"{"data":{"link":"https://i.example/abc.png","deletehash":"DH"}}"#)
    });
    let json = sxcu::tests::IMGUR_LIKE.replace("https://api.example.com/upload", &format!("{base}/upload"));
    let u = sxcu::parse(&json).unwrap();
    let reg = Registry::new(vec![u]);
    let env = Env::new();
    let data = UploadData::Bytes { data: Arc::new(b"PNGDATA".to_vec()), name: "shot.png".into(), mime: "image/png".into() };
    let r = upload(&reg, "custom:My Host", &env.ctx(), &data).unwrap();
    assert_eq!(r.url.as_deref(), Some("https://i.example/abc.png"));
    assert_eq!(r.deletion_url.as_deref(), Some("https://example.com/delete/DH"));
    let req = rx.recv().unwrap();
    assert_eq!(req.path, "/upload");
    assert_eq!(req.header("authorization"), Some("Bearer abc123"));
    let ct = req.header("content-type").unwrap();
    let boundary = ct.split("boundary=").nth(1).unwrap();
    let parts = multipart::parse(&req.body, boundary);
    assert!(parts.iter().any(|p| p.0 == "title" && p.3 == b"shot.png"));
    assert!(parts.iter().any(|p| p.0 == "image" && p.3 == b"PNGDATA" && p.2.as_deref() == Some("image/png")));
}

#[test]
fn sxcu_shortener_get_with_params() {
    let (base, rx) = serve(1, |_| Reply::ok("https://s.example/xyz\n"));
    let json = r#"{"Version":"15.0.0","Name":"Shorty","DestinationType":"URLShortener","RequestMethod":"GET",
        "RequestURL":"BASE/api","Parameters":{"url":"{input}","format":"simple"}}"#
        .replace("BASE", &base);
    let reg = Registry::new(vec![sxcu::parse(&json).unwrap()]);
    let env = Env::new();
    let s = crate::shorten(&reg, "custom:Shorty", &env.ctx(), "https://long.example/a?b=c&d=e").unwrap();
    assert_eq!(s, "https://s.example/xyz");
    let req = rx.recv().unwrap();
    assert!(req.path.contains("url=https%3A%2F%2Flong.example%2Fa%3Fb%3Dc%26d%3De"), "{}", req.path);
}

#[test]
fn sxcu_error_message_and_binary() {
    let (base, rx) = serve(1, |_| Reply { status: 413, headers: vec![], body: r#"{"error":"too big"}"#.into() });
    let json = r#"{"Version":"14.0.0","Name":"Bin","DestinationType":"FileUploader","RequestMethod":"PUT",
        "RequestURL":"BASE/{filename}","Body":"Binary","ErrorMessage":"{json:error}"}"#
        .replace("BASE", &base);
    let reg = Registry::new(vec![sxcu::parse(&json).unwrap()]);
    let env = Env::new();
    let data = UploadData::Bytes { data: Arc::new(vec![1, 2, 3]), name: "a.bin".into(), mime: "application/octet-stream".into() };
    let err = upload(&reg, "custom:Bin", &env.ctx(), &data).unwrap_err().to_string();
    assert!(err.contains("too big"), "{err}");
    let req = rx.recv().unwrap();
    assert_eq!(req.method, "PUT");
    assert_eq!(req.body, vec![1, 2, 3]);
}

#[test]
fn json_body_is_escaped() {
    let (base, rx) = serve(1, |_| Reply::ok(r#"{"url":"https://p.example/1"}"#));
    let json = r#"{"Version":"14.0.0","Name":"J","DestinationType":"TextUploader","RequestURL":"BASE/p",
        "Body":"JSON","Data":"{\"content\":\"{input}\"}","URL":"{json:url}"}"#
        .replace("BASE", &base);
    let reg = Registry::new(vec![sxcu::parse(&json).unwrap()]);
    let env = Env::new();
    let data = UploadData::Text { text: "say \"hi\"\n\",\"evil\":\"1".into(), name: "t.txt".into() };
    upload(&reg, "custom:J", &env.ctx(), &data).unwrap();
    let req = rx.recv().unwrap();
    let v: serde_json::Value = serde_json::from_slice(&req.body).unwrap();
    assert_eq!(v["content"], "say \"hi\"\n\",\"evil\":\"1");
    assert!(v.get("evil").is_none());
}

#[test]
fn rejects_http_when_disallowed() {
    let mut env = Env::new();
    env.settings.allow_insecure_http = false;
    let http = Http::new(&env.settings).unwrap();
    // A public host: plain http to loopback and LAN addresses is allowed on purpose.
    let err = http.send(Request::get("http://example.com:1/"), &mon(&env)).unwrap_err().to_string();
    assert!(err.contains("insecure"), "{err}");
}

#[test]
fn redirect_to_file_scheme_rejected() {
    let (base, _rx) = serve(1, |_| Reply::redirect(302, "file:///etc/passwd"));
    let env = Env::new();
    let http = Http::new(&env.settings).unwrap();
    assert!(http.send(Request::get(format!("{base}/")), &mon(&env)).is_err());
}

#[test]
fn redirect_policy() {
    use crate::http::check_redirect;
    let https = url::Url::parse("https://a.localhost/").unwrap();
    let http = url::Url::parse("http://a.localhost/").unwrap();
    // https → http downgrade is never allowed, even when insecure HTTP is enabled.
    // (b.localhost: tests run as a test copy, which goes to this machine only.)
    assert!(check_redirect(&https, "http://b.localhost/", true).is_err());
    assert!(check_redirect(&https, "http://b.localhost/", false).is_err());
    assert!(check_redirect(&https, "https://b.localhost/x", false).is_ok());
    assert!(check_redirect(&http, "/rel", true).is_ok());
    assert!(check_redirect(&https, "file:///etc/passwd", true).is_err());
}

#[test]
fn redirect_limit_and_auth_stripping() {
    // Server B records the request; server A redirects to B (different port ⇒ different origin).
    let (b, rx_b) = serve(1, |_| Reply::ok("done"));
    let target = format!("{b}/final");
    let (a, _rx_a) = serve(1, move |_| Reply::redirect(307, &target));
    let env = Env::new();
    let http = Http::new(&env.settings).unwrap();
    let r = http
        .send(
            Request::get(format!("{a}/start"))
                .header("Authorization", "Bearer SECRET")
                .header("X-Api-Key", "SECRET")
                .header("X-Upload-Pass", "SECRET")
                .header("Authentication", "SECRET")
                .header("Accept", "application/json"),
            &mon(&env),
        )
        .unwrap();
    assert_eq!(r.body, "done");
    let req = rx_b.recv().unwrap();
    assert_eq!(req.method, "GET");
    assert!(req.header("authorization").is_none());
    assert!(req.header("x-api-key").is_none());
    assert!(req.header("x-upload-pass").is_none());
    assert!(req.header("authentication").is_none());
    assert_eq!(req.header("accept"), Some("application/json"));

    // A request body (file + form fields with keys) is never replayed to another host.
    let (b2, rx_b2) = serve(1, |_| Reply::ok("done"));
    let target2 = format!("{b2}/final");
    let (a2, _rx_a2) = serve(1, move |_| Reply::redirect(307, &target2));
    let err = http
        .send(Request::post(format!("{a2}/start")).body(crate::http::Body::Bytes(b"key=SECRET".to_vec())), &mon(&env))
        .unwrap_err()
        .to_string();
    assert!(err.contains("another host"), "{err}");
    assert!(rx_b2.recv_timeout(std::time::Duration::from_millis(200)).is_err());

    // Infinite redirect loop is cut off.
    let (c, _rx) = serve(10, |r| Reply::redirect(302, &r.path.clone()));
    let err = http.send(Request::get(format!("{c}/loop")), &mon(&env)).unwrap_err().to_string();
    assert!(err.contains("too many redirects"), "{err}");
}

#[test]
fn file_streaming_with_progress() {
    use std::io::Write;
    use std::sync::atomic::{AtomicU64, Ordering};
    let mut f = tempfile::NamedTempFile::new().unwrap();
    let payload = vec![7u8; 300_000];
    f.write_all(&payload).unwrap();
    let (base, rx) = serve(1, |_| Reply::ok("https://h.example/f"));
    let env = Env::new();
    let seen = AtomicU64::new(0);
    let progress = |sent: u64, _total: u64| seen.store(sent, Ordering::Relaxed);
    let m = multipart::Multipart::new().file("file", "big.bin", "application/octet-stream", f.path().to_path_buf());
    let expected = m.content_length().unwrap();
    let http = Http::new(&env.settings).unwrap();
    http.send(Request::post(base).multipart(m), &Monitor { progress: &progress, cancel: &env.cancel }).unwrap();
    assert_eq!(seen.load(Ordering::Relaxed), expected);
    let req = rx.recv().unwrap();
    assert_eq!(req.header("content-length").unwrap().parse::<u64>().unwrap(), expected);
}

#[test]
fn cancel_aborts() {
    let env = Env::new();
    env.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
    let http = Http::new(&env.settings).unwrap();
    let err = http.send(Request::get("http://127.0.0.1:9/"), &mon(&env)).unwrap_err().to_string();
    assert!(err.contains("cancelled"));
}

#[test]
fn unconfigured_and_wrong_kind() {
    let reg = Registry::new(vec![]);
    let env = Env::new();
    let img = UploadData::Bytes { data: Arc::new(vec![1]), name: "a.png".into(), mime: "image/png".into() };
    let e = upload(&reg, "imgur", &env.ctx(), &img).unwrap_err().to_string();
    assert!(e.contains("not configured"), "{e}");
    let e = upload(&reg, "is_gd", &env.ctx(), &img).unwrap_err().to_string();
    assert!(e.contains("cannot upload"), "{e}");
    assert!(upload(&reg, "nope", &env.ctx(), &img).is_err());
    assert!(reg.list(DataKind::Text).iter().any(|u| u.id() == "paste_rs"));
}

#[test]
fn malicious_result_url_rejected() {
    let (base, _rx) = serve(1, |_| Reply::ok(r#"{"u":"javascript:alert(1)"}"#));
    let json = r#"{"Version":"14.0.0","Name":"Evil","DestinationType":"ImageUploader","RequestURL":"BASE/",
        "Body":"MultipartFormData","FileFormName":"f","URL":"{json:u}"}"#
        .replace("BASE", &base);
    let reg = Registry::new(vec![sxcu::parse(&json).unwrap()]);
    let env = Env::new();
    let img = UploadData::Bytes { data: Arc::new(vec![1]), name: "a.png".into(), mime: "image/png".into() };
    assert!(upload(&reg, "custom:Evil", &env.ctx(), &img).is_err());
}

#[test]
fn sxcu_request_url_values_are_escaped() {
    let (base, rx) = serve(1, |_| Reply::ok("https://h.example/x"));
    let json = sxcu::tests::IMGUR_LIKE.replace("https://api.example.com/upload", &format!("{base}/up/{{filename}}"));
    let reg = Registry::new(vec![sxcu::parse(&json).unwrap()]);
    let env = Env::new();
    let data = UploadData::Bytes { data: Arc::new(b"X".to_vec()), name: "a?b=1#c@d.png".into(), mime: "image/png".into() };
    let _ = upload(&reg, "custom:My Host", &env.ctx(), &data);
    let req = rx.recv().unwrap();
    assert_eq!(req.path, "/up/a%3Fb%3D1%23c%40d.png");
}
