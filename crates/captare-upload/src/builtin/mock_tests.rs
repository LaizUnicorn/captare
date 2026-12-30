//! Request building and response parsing of every HTTP destination, against the local
//! mock server (never the real services). Each test goes through [`crate::upload`] so
//! `is_configured`, kind routing and result-URL checks are covered too.

use std::sync::{Arc, Mutex};

use crate::mock::{serve, Env, Received, Reply};
use crate::multipart::{self, ParsedPart};
use crate::{upload, Registry, UploadData, UploadResult};

fn png() -> UploadData {
    UploadData::Bytes { data: Arc::new(b"PNGDATA".to_vec()), name: "shot.png".into(), mime: "image/png".into() }
}

fn text() -> UploadData {
    UploadData::Text { text: "hello paste".into(), name: "note.txt".into() }
}

fn url() -> UploadData {
    UploadData::Url("https://long.example/a?b=c&d=e".into())
}

fn env_with(base: &str, opts: &[(&str, &str)], secrets: &[(&str, &str)]) -> Env {
    let mut env = Env::new();
    env.options.insert("api_base".into(), base.into());
    for (k, v) in opts {
        env.options.insert((*k).into(), (*v).into());
    }
    for (k, v) in secrets {
        env.secrets.set(*k, *v);
    }
    env
}

fn run(id: &str, env: &Env, data: &UploadData) -> anyhow::Result<UploadResult> {
    upload(&Registry::new(vec![]), id, &env.ctx(), data)
}

fn parts(r: &Received) -> Vec<ParsedPart> {
    let ct = r.header("content-type").expect("content-type");
    multipart::parse(&r.body, ct.split("boundary=").nth(1).expect("boundary"))
}

fn part<'a>(p: &'a [ParsedPart], name: &str) -> &'a ParsedPart {
    p.iter().find(|x| x.0 == name).unwrap_or_else(|| panic!("no part {name:?}"))
}

fn text_part(p: &[ParsedPart], name: &str) -> String {
    String::from_utf8_lossy(&part(p, name).3).into_owned()
}

fn form(r: &Received) -> Vec<(String, String)> {
    url::form_urlencoded::parse(&r.body).into_owned().collect()
}

fn query(r: &Received) -> Vec<(String, String)> {
    let q = r.path.split_once('?').map(|x| x.1).unwrap_or("");
    url::form_urlencoded::parse(q.as_bytes()).into_owned().collect()
}

fn get(pairs: &[(String, String)], k: &str) -> Option<String> {
    pairs.iter().find(|(a, _)| a == k).map(|(_, v)| v.clone())
}

fn json(r: &Received) -> serde_json::Value {
    serde_json::from_slice(&r.body).expect("JSON body")
}

/// A mock whose handler needs its own base URL (for upload/session URLs it hands out).
fn serve_self(n: usize, handler: impl Fn(&Received, &str) -> Reply + Send + 'static) -> (String, std::sync::mpsc::Receiver<Received>) {
    let me = Arc::new(Mutex::new(String::new()));
    let me2 = me.clone();
    let (base, rx) = serve(n, move |r| handler(r, &me2.lock().unwrap()));
    *me.lock().unwrap() = base.clone();
    (base, rx)
}

/// Settings that name a destination Captare doesn't have load as before, and an upload to
/// it, or to one of its accounts, says what to do.
fn settings_keep_loading_without(id: &str) {
    let account = format!("{id}@Work");
    let toml = format!("[task]\nimage_destination = {id:?}\ntext_destination = {id:?}\n[uploaders.{id}]\nauthor = \"me\"\n[uploaders.{account:?}]\nauthor = \"me\"\n");
    let config = captare_core::config::Config::parse(&toml).unwrap();
    assert_eq!((config.task.image_destination.as_str(), config.task.text_destination.as_str()), (id, id));
    let mut registry = Registry::new(vec![]);
    registry.add_accounts(config.uploaders.keys().map(String::as_str));
    for dest in [id, &account] {
        let e = upload(&registry, dest, &Env::new().ctx(), &text()).unwrap_err();
        assert!(crate::is_refused(&e), "{e:#}");
        assert!(e.to_string().contains(&format!("no destination {dest:?}")) && e.to_string().contains("choose another one"), "{e}");
    }
}

#[test]
fn settings_naming_an_unknown_destination_still_load() {
    settings_keep_loading_without("some_old_host");
}

// ------------------------------------------------------------------------------ image / file hosts

#[test]
fn imgur_anonymous() {
    let (base, rx) = serve(1, |_| Reply::ok(r#"{"success":true,"status":200,"data":{"id":"abc","link":"https://i.imgur.com/abc.png","deletehash":"DH"}}"#));
    let env = env_with(&base, &[], &[("imgur.client_id", "CID")]);
    let r = run("imgur", &env, &png()).unwrap();
    assert_eq!(r.url.as_deref(), Some("https://i.imgur.com/abc.png"));
    assert_eq!(r.deletion_url.as_deref(), Some("https://imgur.com/delete/DH"));
    assert_eq!(r.thumbnail_url.as_deref(), Some("https://i.imgur.com/abcm.png"));
    let req = rx.recv().unwrap();
    assert_eq!(req.path, "/3/image");
    assert_eq!(req.header("authorization"), Some("Client-ID CID"));
    let p = parts(&req);
    assert_eq!(text_part(&p, "type"), "file");
    assert_eq!(part(&p, "image").3, b"PNGDATA");
}

#[test]
fn anonymous_uploads_leave_the_account_out() {
    let (base, rx) = serve(6, |r| match r.path.as_str() {
        "/3/image" => Reply::ok(r#"{"success":true,"data":{"id":"x","deletehash":"DH","link":"https://i.imgur.com/x.png"}}"#),
        "/user/api.php" => Reply::ok("https://files.catbox.moe/abc.png"),
        "/upload" => Reply::ok(r#"{"error":false,"image":"https://i.vgy.me/a.png"}"#),
        "/up" => Reply::ok(r#"{"link":"https://img.fish/a"}"#),
        "/api/api_post.php" => Reply::ok("https://pastebin.com/AbCd1234"),
        _ => Reply::ok(r#"{"secret_key":"sk","metadata_key":"mk"}"#),
    });
    let mut env = env_with(
        &base,
        &[("album", "AbC12"), ("username", "me")],
        &[
            ("imgur.client_id", "CID"), ("imgur.access_token", "ACCOUNT"), ("catbox.userhash", "ACCOUNT"), ("vgyme.user_key", "ACCOUNT"), ("imgfish.api_key", "ACCOUNT"),
            ("pastebin.dev_key", "DK"), ("pastebin.password", "ACCOUNT"), ("pastebin.user_key", "ACCOUNT"), ("onetimesecret.api_key", "ACCOUNT"),
        ],
    );
    env.options.insert("anonymous".into(), true.into());
    for id in ["imgur", "catbox", "vgyme", "imgfish", "pastebin", "onetimesecret"] {
        let u = Registry::new(vec![]).get(id).unwrap();
        assert!(u.fields().iter().any(|f| f.key == "anonymous"), "{id}");
        let r = run(id, &env, &if u.kinds().contains(&crate::DataKind::Text) { text() } else { png() }).unwrap();
        // What only an account can do isn't offered.
        assert!(!r.handle.contains_key("account"), "{id}");
        let req = rx.recv().unwrap();
        assert!(!String::from_utf8_lossy(&req.body).contains("ACCOUNT"), "{id}");
        match id {
            "imgur" => assert_eq!(req.header("authorization"), Some("Client-ID CID")),
            _ => assert!(req.header("authorization").is_none() && req.header("x-api-key").is_none(), "{id}"),
        }
    }
    env.options.insert("privacy".into(), "private".into());
    assert!(run("pastebin", &env, &text()).unwrap_err().to_string().contains("need an account"));
}

#[test]
fn imgur_error_and_account() {
    let (base, rx) = serve(2, |r| {
        if r.header("authorization") == Some("Bearer AT") {
            Reply::ok(r#"{"success":true,"data":{"id":"x","link":"https://i.imgur.com/x.png"}}"#)
        } else {
            Reply { status: 400, headers: vec![], body: r#"{"success":false,"status":400,"data":{"error":"File type invalid"}}"#.into() }
        }
    });
    let env = env_with(&base, &[], &[("imgur.client_id", "CID")]);
    let e = run("imgur", &env, &png()).unwrap_err().to_string();
    assert!(e.contains("File type invalid"), "{e}");
    let env = env_with(&base, &[("direct_link", "false"), ("album", "https://imgur.com/a/my-shots-AbC12")], &[("imgur.client_id", "CID"), ("imgur.access_token", "AT")]);
    assert_eq!(run("imgur", &env, &png()).unwrap().url.as_deref(), Some("https://imgur.com/x"));
    rx.recv().unwrap();
    let req = rx.recv().unwrap();
    assert_eq!(req.header("authorization"), Some("Bearer AT"));
    assert_eq!(text_part(&parts(&req), "album"), "AbC12");
}

#[test]
fn catbox_and_litterbox() {
    let (base, rx) = serve(3, |r| {
        if r.path.contains("internals") {
            Reply::ok("https://litter.catbox.moe/abc.png")
        } else {
            Reply::ok("https://files.catbox.moe/abc.png")
        }
    });
    let env = env_with(&base, &[], &[("catbox.userhash", "UH")]);
    assert_eq!(run("catbox", &env, &png()).unwrap().url.as_deref(), Some("https://files.catbox.moe/abc.png"));
    let req = rx.recv().unwrap();
    assert_eq!(req.path, "/user/api.php");
    let p = parts(&req);
    assert_eq!(text_part(&p, "reqtype"), "fileupload");
    assert_eq!(text_part(&p, "userhash"), "UH");
    assert_eq!(part(&p, "fileToUpload").1.as_deref(), Some("shot.png"));
    // Text goes up as a file too.
    run("catbox", &env, &text()).unwrap();
    let p = parts(&rx.recv().unwrap());
    assert_eq!(part(&p, "fileToUpload").3, b"hello paste");
    assert_eq!(part(&p, "fileToUpload").1.as_deref(), Some("note.txt"));

    let env = env_with(&base, &[("time", "1h")], &[]);
    assert!(run("litterbox", &env, &png()).unwrap().url.unwrap().starts_with("https://litter."));
    let req = rx.recv().unwrap();
    assert_eq!(req.path, "/resources/internals/api.php");
    assert_eq!(text_part(&parts(&req), "time"), "1h");
}

#[test]
fn catbox_error_text_is_surfaced() {
    let (base, _rx) = serve(1, |_| Reply { status: 412, headers: vec![], body: "File type not allowed.".into() });
    let env = env_with(&base, &[], &[]);
    let e = run("catbox", &env, &png()).unwrap_err().to_string();
    assert!(e.contains("412") && e.contains("not allowed"), "{e}");
}

#[test]
fn zero_x_zero() {
    let (base, rx) = serve(1, |_| Reply { status: 200, headers: vec![("X-Token".into(), "TOK".into())], body: "https://0x0.st/Ab.png\n".into() });
    let mut env = env_with(&base, &[("instance", "")], &[]);
    env.options.insert("instance".into(), base.clone().into());
    env.options.insert("expires".into(), toml::Value::Integer(24));
    env.options.insert("secret".into(), true.into());
    let r = run("0x0", &env, &png()).unwrap();
    assert_eq!(r.url.as_deref(), Some("https://0x0.st/Ab.png"));
    assert!(r.response.starts_with("X-Token: TOK"));
    // The answer isn't kept: the token rides along in the deletion link's fragment.
    assert_eq!(r.deletion_url.as_deref(), Some("https://0x0.st/Ab.png#token=TOK"));
    let req = rx.recv().unwrap();
    let p = parts(&req);
    assert_eq!(text_part(&p, "expires"), "24");
    assert!(p.iter().any(|x| x.0 == "secret"));
    assert_eq!(part(&p, "file").3, b"PNGDATA");
    assert!(req.header("user-agent").unwrap().starts_with("Captare/"));
}

#[test]
fn uguu_and_pomf() {
    let (base, rx) = serve(3, |r| match r.path.as_str() {
        "/upload" => Reply::ok(r#"{"success":true,"files":[{"hash":"h","name":"shot.png","url":"https://a.uguu.se/xyz.png","size":7}]}"#),
        "/upload.php" => Reply::ok(r#"{"success":true,"files":[{"url":"xyz.png"}]}"#),
        _ => Reply { status: 400, headers: vec![], body: r#"{"success":false,"errorcode":400,"description":"No input file(s)"}"#.into() },
    });
    let env = env_with(&base, &[], &[]);
    assert_eq!(run("uguu", &env, &png()).unwrap().url.as_deref(), Some("https://a.uguu.se/xyz.png"));
    assert_eq!(part(&parts(&rx.recv().unwrap()), "files[]").3, b"PNGDATA");
    let env = env_with(&base, &[("upload_url", &format!("{base}/upload.php")), ("result_prefix", "https://p.example/")], &[]);
    assert_eq!(run("pomf", &env, &png()).unwrap().url.as_deref(), Some("https://p.example/xyz.png"));
    rx.recv().unwrap();
    let env = env_with(&base, &[("upload_url", &format!("{base}/bad"))], &[]);
    let e = run("pomf", &env, &png()).unwrap_err().to_string();
    assert!(e.contains("No input file"), "{e}");
}

#[test]
fn imgbb() {
    let (base, rx) = serve(1, |_| {
        Reply::ok(r#"{"data":{"url":"https://i.ibb.co/x/shot.png","thumb":{"url":"https://i.ibb.co/x/t.png"},"delete_url":"https://ibb.co/x/del"},"success":true,"status":200}"#)
    });
    let mut env = env_with(&base, &[], &[("imgbb.api_key", "K")]);
    env.options.insert("expiration".into(), toml::Value::Integer(5));
    let r = run("imgbb", &env, &png()).unwrap();
    assert_eq!(r.url.as_deref(), Some("https://i.ibb.co/x/shot.png"));
    assert_eq!(r.thumbnail_url.as_deref(), Some("https://i.ibb.co/x/t.png"));
    assert_eq!(r.deletion_url.as_deref(), Some("https://ibb.co/x/del"));
    let req = rx.recv().unwrap();
    let q = query(&req);
    assert_eq!(get(&q, "key").as_deref(), Some("K"));
    assert_eq!(get(&q, "expiration").as_deref(), Some("60"), "clamped to the API minimum");
    assert_eq!(part(&parts(&req), "image").3, b"PNGDATA");
}

#[test]
fn imageshack_relogs_in_when_the_cached_token_expired() {
    let (base, rx) = serve(3, |r| {
        if r.path == "/v2/user/login" {
            return Reply::ok(r#"{"success":true,"result":{"auth_token":"FRESH"}}"#);
        }
        let p = parts(r);
        if text_part(&p, "auth_token") == "FRESH" {
            Reply::ok(r#"{"success":true,"result":{"images":[{"direct_link":"imagizer.imageshack.com/img1/2/x.png"}]}}"#)
        } else {
            Reply::ok(r#"{"success":false,"error":{"error_message":"bad auth"}}"#)
        }
    });
    let mark = super::login_mark("OLD", &["u", "pw"]);
    let env = env_with(&base, &[("username", "u")], &[("imageshack.api_key", "K"), ("imageshack.password", "pw"), ("imageshack.auth_token", "OLD"), ("imageshack.login", &mark)]);
    let r = run("imageshack", &env, &png()).unwrap();
    assert_eq!(r.url.as_deref(), Some("https://imagizer.imageshack.com/img1/2/x.png"));
    assert_eq!(r.updated_secrets[0], ("imageshack.auth_token".to_string(), "FRESH".to_string()));
    assert_eq!(text_part(&parts(&rx.recv().unwrap()), "auth_token"), "OLD");
    let login = rx.recv().unwrap();
    assert_eq!(text_part(&parts(&login), "user"), "u");
    let up = parts(&rx.recv().unwrap());
    assert_eq!(text_part(&up, "api_key"), "K");
    assert_eq!(text_part(&up, "public"), "n");
}

#[test]
fn vgyme() {
    let (base, rx) = serve(1, |_| Reply::ok(r#"{"error":false,"url":"https://vgy.me/u/abc","image":"https://i.vgy.me/abc.png","delete":"https://vgy.me/delete/xyz"}"#));
    let env = env_with(&base, &[], &[("vgyme.user_key", "UK")]);
    let r = run("vgyme", &env, &png()).unwrap();
    assert_eq!(r.url.as_deref(), Some("https://i.vgy.me/abc.png"));
    assert_eq!(r.deletion_url.as_deref(), Some("https://vgy.me/delete/xyz"));
    let p = parts(&rx.recv().unwrap());
    assert_eq!(text_part(&p, "userkey"), "UK");
    assert_eq!(part(&p, "file").3, b"PNGDATA");
}

#[test]
fn mediafire_session_upload_poll() {
    let (base, rx) = serve(3, |r| {
        if r.path.contains("get_session_token") {
            Reply::ok(r#"{"response":{"session_token":"S","result":"Success"}}"#)
        } else if r.path.contains("simple.php") {
            Reply::ok(r#"{"response":{"doupload":{"result":"0","key":"UK1"},"result":"Success"}}"#)
        } else {
            Reply::ok(r#"{"response":{"doupload":{"result":"0","status":"99","quickkey":"QK","fileerror":""},"result":"Success"}}"#)
        }
    });
    let env = env_with(&base, &[("app_id", "42"), ("email", "a@b.c")], &[("mediafire.api_key", "KEY"), ("mediafire.password", "pw")]);
    let r = run("mediafire", &env, &png()).unwrap();
    assert_eq!(r.url.as_deref(), Some("https://www.mediafire.com/file/QK"));
    let login = form(&rx.recv().unwrap());
    use sha1::Digest;
    let sig = hex::encode(sha1::Sha1::digest(b"a@b.cpw42KEY"));
    assert_eq!(get(&login, "signature"), Some(sig));
    let up = rx.recv().unwrap();
    assert!(up.path.starts_with("/api/1.5/upload/simple.php?session_token=S"));
    assert_eq!(part(&parts(&up), "Filedata").3, b"PNGDATA");
    assert_eq!(get(&form(&rx.recv().unwrap()), "key").as_deref(), Some("UK1"));
}

#[test]
fn mediafire_processing_error_is_reported() {
    let (base, _rx) = serve(3, |r| {
        if r.path.contains("get_session_token") {
            Reply::ok(r#"{"response":{"session_token":"S"}}"#)
        } else if r.path.contains("simple.php") {
            Reply::ok(r#"{"response":{"doupload":{"key":"UK1"}}}"#)
        } else {
            Reply::ok(r#"{"response":{"doupload":{"status":"99","fileerror":"7","quickkey":""}}}"#)
        }
    });
    let env = env_with(&base, &[("app_id", "42"), ("email", "a@b.c")], &[("mediafire.api_key", "KEY"), ("mediafire.password", "pw")]);
    let e = run("mediafire", &env, &png()).unwrap_err().to_string();
    assert!(e.contains("error 7"), "{e}");
}

#[test]
fn pushbullet_three_steps() {
    let (base, rx) = serve_self(3, |r, me| match r.path.as_str() {
        "/v2/upload-request" => Reply::ok(&format!(
            r#"{{"file_name":"shot.png","file_type":"image/png","file_url":"https://dl.pushbulletusercontent.com/x/shot.png","upload_url":"{me}/s3","data":{{"awsaccesskeyid":"A","policy":"P"}}}}"#
        )),
        "/s3" => Reply { status: 204, headers: vec![], body: String::new() },
        _ => Reply::ok(r#"{"active":true,"iden":"p1","type":"file"}"#),
    });
    let env = env_with(&base, &[("device_iden", "DEV")], &[("pushbullet.token", "T")]);
    let r = run("pushbullet", &env, &png()).unwrap();
    assert_eq!(r.url.as_deref(), Some("https://dl.pushbulletusercontent.com/x/shot.png"));
    let req = rx.recv().unwrap();
    assert_eq!(req.header("access-token"), Some("T"));
    assert_eq!(json(&req)["file_type"], "image/png");
    let up = rx.recv().unwrap();
    assert!(up.header("access-token").is_none(), "the upload URL is pre-signed");
    let p = parts(&up);
    assert_eq!(text_part(&p, "policy"), "P");
    assert_eq!(part(&p, "file").3, b"PNGDATA");
    let push = json(&rx.recv().unwrap());
    assert_eq!(push["type"], "file");
    assert_eq!(push["device_iden"], "DEV");
}

#[test]
fn lambda_imgfish_sul() {
    let (base, rx) = serve(3, |r| match r.path.as_str() {
        "/api/upload" => Reply::ok(r#"{"url":"abc.png"}"#),
        "/up" => Reply::ok(r#"{"link":"https://img.fish/abc.png","destroy":"https://img.fish/d/abc"}"#),
        _ => Reply::ok(r#"{"protocol":"https://","domain":"s-ul.eu","filename":"AbC","extension":".png"}"#),
    });
    let env = env_with(&base, &[("url", "https://lambda.sx/")], &[("lambda.api_key", "LK")]);
    assert_eq!(run("lambda", &env, &png()).unwrap().url.as_deref(), Some("https://lambda.sx/abc.png"));
    let req = rx.recv().unwrap();
    assert_eq!(req.method, "PUT");
    assert_eq!(text_part(&parts(&req), "api_key"), "LK");

    let env = env_with(&base, &[], &[("imgfish.api_key", "FK")]);
    let r = run("imgfish", &env, &png()).unwrap();
    assert_eq!(r.deletion_url.as_deref(), Some("https://img.fish/d/abc"));
    assert_eq!(rx.recv().unwrap().header("x-api-key"), Some("FK"));

    let env = env_with(&base, &[], &[("sul.api_key", "SK")]);
    let r = run("sul", &env, &png()).unwrap();
    assert_eq!(r.url.as_deref(), Some("https://s-ul.eu/AbC.png"));
    let p = parts(&rx.recv().unwrap());
    assert_eq!(text_part(&p, "key"), "SK");
    assert_eq!(text_part(&p, "wizard"), "true");
}

#[test]
fn sendspace_is_gone() {
    settings_keep_loading_without("sendspace");
}

#[test]
fn transfer_sh() {
    let (base, rx) = serve(1, |_| Reply { status: 200, headers: vec![("X-Url-Delete".into(), "https://t.example/x/shot.png/DEL".into())], body: "https://t.example/x/shot.png".into() });
    let mut env = env_with(&base, &[("url", "")], &[]);
    env.options.insert("url".into(), base.clone().into());
    env.options.insert("max_days".into(), toml::Value::Integer(3));
    let r = run("transfersh", &env, &png()).unwrap();
    assert_eq!(r.url.as_deref(), Some("https://t.example/x/shot.png"));
    assert_eq!(r.deletion_url.as_deref(), Some("https://t.example/x/shot.png/DEL"));
    let req = rx.recv().unwrap();
    assert_eq!((req.method.as_str(), req.path.as_str()), ("PUT", "/shot.png"));
    assert_eq!(req.header("max-days"), Some("3"));
    assert_eq!(req.body, b"PNGDATA");
}

#[test]
fn chevereto() {
    let (base, rx) = serve(1, |_| {
        Reply::ok(r#"{"status_code":200,"image":{"url":"https://img.example/i/x.png","url_viewer":"https://img.example/image/x","thumb":{"url":"https://img.example/i/x.th.png"},"delete_url":"https://img.example/del"}}"#)
    });
    let env = env_with(&base, &[("url", &format!("{base}/api/1/upload")), ("direct", "false")], &[("chevereto.api_key", "CK")]);
    let r = run("chevereto", &env, &png()).unwrap();
    assert_eq!(r.url.as_deref(), Some("https://img.example/image/x"));
    assert_eq!(r.thumbnail_url.as_deref(), Some("https://img.example/i/x.th.png"));
    let req = rx.recv().unwrap();
    assert_eq!(req.path, "/api/1/upload");
    assert_eq!(req.header("x-api-key"), Some("CK"));
    let p = parts(&req);
    assert_eq!(text_part(&p, "key"), "CK");
    assert_eq!(part(&p, "source").3, b"PNGDATA");
}

// ------------------------------------------------------------------------------ cloud / storage

#[test]
fn onedrive_simple_and_chunked() {
    let (base, rx) = serve_self(5, |r, me| {
        if r.path.contains(":/content") {
            Reply::ok(r#"{"id":"I1","webUrl":"https://onedrive.live.com/?id=I1"}"#)
        } else if r.path.ends_with(":/createUploadSession") {
            Reply::ok(&format!(r#"{{"uploadUrl":"{me}/session/abc"}}"#))
        } else if r.path.starts_with("/session/") {
            Reply { status: 201, headers: vec![], body: r#"{"id":"I2","webUrl":"https://onedrive.live.com/?id=I2"}"#.into() }
        } else {
            Reply::ok(r#"{"link":{"webUrl":"https://1drv.ms/i/s!share"}}"#)
        }
    });
    let env = env_with(&base, &[("path", "Shots")], &[("onedrive.client_id", "c"), ("onedrive.access_token", "TOK")]);
    let r = run("onedrive", &env, &png()).unwrap();
    assert_eq!(r.url.as_deref(), Some("https://1drv.ms/i/s!share"));
    let put = rx.recv().unwrap();
    assert_eq!(put.method, "PUT");
    assert_eq!(put.path, "/v1.0/me/drive/root:/Shots/shot.png:/content?@microsoft.graph.conflictBehavior=rename");
    assert_eq!(put.header("authorization"), Some("Bearer TOK"));
    let link = rx.recv().unwrap();
    assert_eq!(link.path, "/v1.0/me/drive/items/I1/createLink");
    assert_eq!(json(&link)["scope"], "anonymous");

    let big = UploadData::Bytes { data: Arc::new(vec![9u8; 5 * 1024 * 1024]), name: "big.bin".into(), mime: "application/octet-stream".into() };
    let mut env = env;
    env.options.insert("share".into(), false.into());
    let r = run("onedrive", &env, &big).unwrap();
    assert_eq!(r.url.as_deref(), Some("https://onedrive.live.com/?id=I2"));
    rx.recv().unwrap();
    let chunk = rx.recv().unwrap();
    assert!(chunk.header("authorization").is_none(), "the session URL is pre-authorized");
    assert_eq!(chunk.header("content-range"), Some("bytes 0-5242879/5242880"));
    assert_eq!(chunk.body.len(), 5 * 1024 * 1024);
}

#[test]
fn youtube_resumable() {
    let (base, rx) = serve_self(2, |r, me| {
        if r.path.starts_with("/upload/youtube") {
            Reply { status: 200, headers: vec![("Location".into(), format!("{me}/session/1"))], body: String::new() }
        } else {
            Reply::ok(r#"{"id":"VID123","status":{"uploadStatus":"uploaded"}}"#)
        }
    });
    let env = env_with(&base, &[("privacy", "private"), ("short_link", "false")], &[("youtube.client_id", "c"), ("youtube.access_token", "TOK")]);
    let vid = UploadData::Bytes { data: Arc::new(vec![1, 2, 3]), name: "clip.mp4".into(), mime: "video/mp4".into() };
    let r = run("youtube", &env, &vid).unwrap();
    assert_eq!(r.url.as_deref(), Some("https://www.youtube.com/watch?v=VID123"));
    let init = rx.recv().unwrap();
    assert!(init.path.starts_with("/upload/youtube/v3/videos?uploadType=resumable&part=snippet,status"));
    assert_eq!(init.header("x-upload-content-type"), Some("video/mp4"));
    let meta = json(&init);
    assert_eq!(meta["status"]["privacyStatus"], "private");
    assert_eq!(meta["snippet"]["title"], "clip");
    let put = rx.recv().unwrap();
    assert_eq!((put.method.as_str(), put.body.as_slice()), ("PUT", &[1u8, 2, 3][..]));
    // Images are refused before anything is sent.
    assert!(run("youtube", &env, &png()).is_err());
}

#[test]
fn gcs_media_upload() {
    let (base, rx) = serve(1, |_| Reply::ok(r#"{"name":"a/shot.png","bucket":"pics"}"#));
    let env = env_with(&base, &[("bucket", "pics"), ("path", "a"), ("public", "true"), ("public_url", "https://cdn.example/")], &[("gcs.client_id", "c"), ("gcs.access_token", "TOK")]);
    let mut env = env;
    env.options.insert("public".into(), true.into());
    let r = run("gcs", &env, &png()).unwrap();
    assert_eq!(r.url.as_deref(), Some("https://cdn.example/a/shot.png"));
    let req = rx.recv().unwrap();
    assert_eq!(req.path, "/upload/storage/v1/b/pics/o?uploadType=media&name=a%2Fshot.png&predefinedAcl=publicRead");
    assert_eq!(req.header("content-type"), Some("image/png"));
    assert_eq!(req.body, b"PNGDATA");
}

#[test]
fn s3_path_style_signature() {
    let (base, rx) = serve(1, |_| Reply::ok(""));
    let mut env = env_with(&base, &[("endpoint", ""), ("bucket", "pics"), ("region", "eu-west-1"), ("path", "a b"), ("storage_class", "STANDARD_IA")], &[("s3.access_key", "AKID"), ("s3.secret_key", "SECRET")]);
    env.options.insert("endpoint".into(), base.clone().into());
    env.options.insert("path_style".into(), true.into());
    let r = run("s3", &env, &png()).unwrap();
    assert_eq!(r.url, Some(format!("{base}/pics/a%20b/shot.png")));
    let req = rx.recv().unwrap();
    assert_eq!((req.method.as_str(), req.path.as_str()), ("PUT", "/pics/a%20b/shot.png"));
    assert_eq!(req.body, b"PNGDATA");
    assert_eq!(req.header("x-amz-storage-class"), Some("STANDARD_IA"));
    // Recompute the signature from what was received.
    let date = req.header("x-amz-date").unwrap();
    let now = chrono::NaiveDateTime::parse_from_str(date, "%Y%m%dT%H%M%SZ").unwrap().and_utc();
    let payload = crate::sigv4::sha256_hex(b"PNGDATA");
    assert_eq!(req.header("x-amz-content-sha256"), Some(payload.as_str()));
    let host = base.trim_start_matches("http://");
    let hdrs = [("content-type", "image/png"), ("host", host), ("x-amz-content-sha256", payload.as_str()), ("x-amz-date", date), ("x-amz-storage-class", "STANDARD_IA")];
    let creds = crate::sigv4::Credentials { access_key: "AKID", secret_key: "SECRET", region: "eu-west-1", service: "s3" };
    let want = crate::sigv4::authorization(&creds, "PUT", &req.path, &[], &hdrs, &payload, now);
    assert_eq!(req.header("authorization"), Some(want.as_str()));
    assert!(want.contains("/eu-west-1/s3/aws4_request"));
}

#[test]
fn s3_presigned_link_and_errors() {
    let (base, rx) = serve(2, |r| {
        if r.headers.iter().any(|(_, v)| v == "image/png") && r.path.contains("deny") {
            Reply { status: 403, headers: vec![], body: "<Error><Code>AccessDenied</Code><Message>Access Denied</Message></Error>".into() }
        } else {
            Reply::ok("")
        }
    });
    let mut env = env_with(&base, &[("bucket", "pics"), ("path", "")], &[("s3.access_key", "AKID"), ("s3.secret_key", "SECRET")]);
    env.options.insert("endpoint".into(), base.clone().into());
    env.options.insert("path_style".into(), true.into());
    env.options.insert("signed_url_expiry".into(), toml::Value::Integer(3600));
    let u = run("s3", &env, &png()).unwrap().url.unwrap();
    assert!(u.starts_with(&format!("{base}/pics/shot.png?X-Amz-Algorithm=AWS4-HMAC-SHA256")) && u.contains("X-Amz-Expires=3600") && u.contains("X-Amz-Signature="), "{u}");
    rx.recv().unwrap();
    env.options.insert("path".into(), "deny".into());
    let e = run("s3", &env, &png()).unwrap_err().to_string();
    assert!(e.contains("403") && e.contains("Access Denied"), "{e}");
}

#[test]
fn webdav_and_nextcloud_share() {
    let (base, rx) = serve(5, |r| match r.method.as_str() {
        "MKCOL" if r.path == "/dav/a" => Reply { status: 405, headers: vec![], body: String::new() },
        "MKCOL" => Reply { status: 201, headers: vec![], body: String::new() },
        "PUT" => Reply { status: 201, headers: vec![], body: String::new() },
        _ => Reply::ok(r#"{"ocs":{"meta":{"status":"ok"},"data":{"url":"https://cloud.example/s/AbC"}}}"#),
    });
    let env = env_with(&base, &[("url", &format!("{base}/dav/")), ("username", "bob"), ("path", "a/b c"), ("nextcloud_server", &base)], &[("webdav.password", "pw")]);
    let r = run("webdav", &env, &png()).unwrap();
    assert_eq!(r.url.as_deref(), Some("https://cloud.example/s/AbC"));
    let m1 = rx.recv().unwrap();
    assert_eq!((m1.method.as_str(), m1.path.as_str()), ("MKCOL", "/dav/a"));
    use base64::Engine;
    assert_eq!(m1.header("authorization").unwrap(), format!("Basic {}", base64::engine::general_purpose::STANDARD.encode("bob:pw")));
    assert_eq!(rx.recv().unwrap().path, "/dav/a/b%20c");
    let put = rx.recv().unwrap();
    assert_eq!((put.method.as_str(), put.path.as_str()), ("PUT", "/dav/a/b%20c/shot.png"));
    // How much of it is stored; this server doesn't say.
    let ask = rx.recv().unwrap();
    assert_eq!((ask.method.as_str(), ask.path.as_str(), ask.header("depth")), ("PROPFIND", "/dav/a/b%20c/shot.png", Some("0")));
    let share = rx.recv().unwrap();
    assert_eq!(share.header("ocs-apirequest"), Some("true"));
    let f = form(&share);
    assert_eq!(get(&f, "path").as_deref(), Some("/a/b c/shot.png"));
    assert_eq!(get(&f, "shareType").as_deref(), Some("3"));
}

#[test]
fn webdav_public_url_template() {
    let (base, _rx) = serve(3, |r| Reply { status: if r.method == "MKCOL" { 201 } else { 204 }, headers: vec![], body: String::new() });
    let env = env_with(&base, &[("url", &base), ("username", "bob"), ("path", "x"), ("public_url", "https://files.example/{path}")], &[("webdav.password", "pw")]);
    assert_eq!(run("webdav", &env, &png()).unwrap().url.as_deref(), Some("https://files.example/x/shot.png"));
}

#[test]
fn local_folder() {
    let dir = tempfile::tempdir().unwrap();
    let env = env_with("", &[("directory", dir.path().to_str().unwrap()), ("url_base", "https://example.com/i/"), ("path", "sub")], &[]);
    let r = run("localhost", &env, &png()).unwrap();
    assert_eq!(r.url.as_deref(), Some("https://example.com/i/sub/shot.png"));
    assert_eq!(std::fs::read(dir.path().join("sub/shot.png")).unwrap(), b"PNGDATA");
    // A second upload with the same name never overwrites.
    let r = run("localhost", &env, &png()).unwrap();
    assert_ne!(r.url.as_deref(), Some("https://example.com/i/sub/shot.png"));
    // Shared folder: URL optional.
    let env = env_with("", &[("directory", dir.path().to_str().unwrap())], &[]);
    assert!(run("shared_folder", &env, &text()).unwrap().url.is_none());
    assert!(dir.path().join("note.txt").exists());
}

#[test]
fn seafile_login_upload_share() {
    let (base, rx) = serve_self(5, |r, me| {
        let p = r.path.as_str();
        if p.starts_with("/api2/auth-token/") {
            Reply::ok(r#"{"token":"SEAT"}"#)
        } else if p.contains("/dir/") {
            Reply { status: 201, headers: vec![], body: "\"success\"".into() }
        } else if p.contains("/upload-link/") {
            Reply::ok(&format!("\"{me}/seafhttp/upload-api/xyz\""))
        } else if p.starts_with("/seafhttp/") {
            Reply::ok(r#"[{"name":"shot (1).png","id":"f1","size":7}]"#)
        } else {
            Reply::ok(r#"{"link":"https://sea.example/f/abc/"}"#)
        }
    });
    let repo = "0123abcd-0000-1111-2222-333344445555";
    let env = env_with(&base, &[("url", &base), ("username", "u@x"), ("repo_id", repo), ("path", "/Captare/sub")], &[("seafile.password", "pw")]);
    let r = run("seafile", &env, &png()).unwrap();
    assert_eq!(r.url.as_deref(), Some("https://sea.example/f/abc/"));
    assert_eq!(r.updated_secrets[0], ("seafile.token".to_string(), "SEAT".to_string()));
    assert_eq!(r.remote_name.as_deref(), Some("shot (1).png"));
    assert_eq!(get(&form(&rx.recv().unwrap()), "username").as_deref(), Some("u@x"));
    let mk = rx.recv().unwrap();
    assert_eq!(mk.header("authorization"), Some("Token SEAT"));
    assert_eq!(get(&form(&mk), "create_parents").as_deref(), Some("true"));
    rx.recv().unwrap();
    let up = rx.recv().unwrap();
    assert!(up.path.ends_with("?ret-json=1"));
    assert_eq!(text_part(&parts(&up), "parent_dir"), "/Captare/sub");
    let share = json(&rx.recv().unwrap());
    assert_eq!(share["path"], "/Captare/sub/shot (1).png");
}

#[test]
fn plik_sends_files_array() {
    let (base, rx) = serve(2, |r| if r.path == "/upload" { Reply::ok(r#"{"id":"U1","uploadToken":"TOK","files":[{"id":"F1","fileName":"shot.png"}]}"#) } else { Reply::ok("{}") });
    let env = env_with(&base, &[("url", &base)], &[("plik.token", "PT")]);
    let r = run("plik", &env, &png()).unwrap();
    assert_eq!(r.url, Some(format!("{base}/file/U1/F1/shot.png")));
    let create = rx.recv().unwrap();
    assert_eq!(create.header("x-pliktoken"), Some("PT"));
    let v = json(&create);
    assert_eq!(v["files"][0]["fileName"], "shot.png");
    assert_eq!(v["files"][0]["fileSize"], 7);
    assert_eq!(part(&parts(&rx.recv().unwrap()), "file").3, b"PNGDATA");
}

// ------------------------------------------------------------------------------ text

#[test]
fn gist() {
    let (base, rx) = serve(2, |_| Reply { status: 201, headers: vec![], body: r#"{"html_url":"https://gist.github.com/u/abc","files":{"note.txt":{"raw_url":"https://gist.githubusercontent.com/u/abc/raw/note.txt"}}}"#.into() });
    let env = env_with(&base, &[("api_url", &base)], &[("gist.token", "GT")]);
    assert_eq!(run("gist", &env, &text()).unwrap().url.as_deref(), Some("https://gist.github.com/u/abc"));
    let req = rx.recv().unwrap();
    assert_eq!(req.path, "/gists");
    assert_eq!(req.header("authorization"), Some("Bearer GT"));
    let v = json(&req);
    assert_eq!(v["files"]["note.txt"]["content"], "hello paste");
    assert_eq!(v["public"], false);
    let mut env = env;
    env.options.insert("raw_url".into(), true.into());
    assert!(run("gist", &env, &text()).unwrap().url.unwrap().contains("/raw/"));
}

#[test]
fn pastebin_login_and_paste() {
    let (base, rx) = serve(2, |r| if r.path.ends_with("api_login.php") { Reply::ok("USERKEY") } else { Reply::ok("https://pastebin.com/AbCd1234") });
    let env = env_with(&base, &[("username", "me"), ("privacy", "private"), ("expire", "1D"), ("raw", "")], &[("pastebin.dev_key", "DK"), ("pastebin.password", "pw")]);
    let mut env = env;
    env.options.insert("raw".into(), true.into());
    let r = run("pastebin", &env, &text()).unwrap();
    assert_eq!(r.url.as_deref(), Some("https://pastebin.com/raw/AbCd1234"));
    assert_eq!(r.updated_secrets[0], ("pastebin.user_key".to_string(), "USERKEY".to_string()));
    let login = form(&rx.recv().unwrap());
    assert_eq!(get(&login, "api_user_name").as_deref(), Some("me"));
    let f = form(&rx.recv().unwrap());
    for (k, v) in [("api_dev_key", "DK"), ("api_option", "paste"), ("api_paste_code", "hello paste"), ("api_paste_private", "2"), ("api_paste_expire_date", "1D"), ("api_user_key", "USERKEY")] {
        assert_eq!(get(&f, k).as_deref(), Some(v), "{k}");
    }
}

#[test]
fn pastebin_bad_request() {
    let (base, _rx) = serve(1, |_| Reply::ok("Bad API request, invalid api_dev_key"));
    let env = env_with(&base, &[], &[("pastebin.dev_key", "DK")]);
    assert!(run("pastebin", &env, &text()).unwrap_err().to_string().contains("invalid api_dev_key"));
}

#[test]
fn paste_rs_dpaste_hastebin() {
    let (base, rx) = serve(3, |r| match r.path.as_str() {
        "/" => Reply { status: 201, headers: vec![], body: "https://paste.rs/Abc".into() },
        "/api/" => Reply::ok("https://dpaste.org/XyZ\n"),
        _ => Reply::ok(r#"{"key":"abc-def"}"#),
    });
    let env = env_with(&base, &[], &[]);
    assert_eq!(run("paste_rs", &env, &text()).unwrap().url.as_deref(), Some("https://paste.rs/Abc"));
    assert_eq!(rx.recv().unwrap().body, b"hello paste");
    let env = env_with(&base, &[("expires", "3600")], &[]);
    assert_eq!(run("dpaste", &env, &text()).unwrap().url.as_deref(), Some("https://dpaste.org/XyZ"));
    let f = form(&rx.recv().unwrap());
    assert_eq!(get(&f, "content").as_deref(), Some("hello paste"));
    assert_eq!(get(&f, "format").as_deref(), Some("url"));
    assert_eq!(get(&f, "expires").as_deref(), Some("3600"));
    let env = env_with(&base, &[("url", &base)], &[("hastebin.token", "HT")]);
    assert_eq!(run("hastebin", &env, &text()).unwrap().url, Some(format!("{base}/abc-def")));
    let req = rx.recv().unwrap();
    assert_eq!(req.path, "/documents");
    assert_eq!(req.header("authorization"), Some("Bearer HT"));
}

#[test]
fn paste2_and_slexy_follow_the_redirect() {
    let (base, rx) = serve(4, |r| match (r.method.as_str(), r.path.as_str()) {
        ("POST", "/") => Reply::redirect(302, "/p/123"),
        ("POST", _) => Reply::redirect(302, "/view/s2abc"),
        _ => Reply::ok("<html>paste</html>"),
    });
    let env = env_with(&base, &[], &[]);
    assert_eq!(run("paste2", &env, &text()).unwrap().url, Some(format!("{base}/p/123")));
    assert_eq!(get(&form(&rx.recv().unwrap()), "code").as_deref(), Some("hello paste"));
    assert_eq!(rx.recv().unwrap().method, "GET");
    assert_eq!(run("slexy", &env, &text()).unwrap().url, Some(format!("{base}/view/s2abc")));
    assert_eq!(get(&form(&rx.recv().unwrap()), "raw_paste").as_deref(), Some("hello paste"));
}

#[test]
fn paste_ee_upaste_onetimesecret() {
    let (base, rx) = serve(3, |r| match r.path.as_str() {
        "/v1/pastes" => Reply { status: 201, headers: vec![], body: r#"{"id":"Ab1","link":"https://paste.ee/p/Ab1"}"#.into() },
        "/api/v2/paste" => Reply::ok(r#"{"paste":{"link":"https://upaste.me/r/abc"}}"#),
        _ => Reply::ok(r#"{"custid":"anon","secret_key":"sk123","metadata_key":"mk","ttl":3600}"#),
    });
    let env = env_with(&base, &[], &[("paste_ee.api_key", "PK")]);
    assert_eq!(run("paste_ee", &env, &text()).unwrap().url.as_deref(), Some("https://paste.ee/p/Ab1"));
    let req = rx.recv().unwrap();
    assert_eq!(req.header("x-auth-token"), Some("PK"));
    assert_eq!(json(&req)["sections"][0]["contents"], "hello paste");
    assert_eq!(run("upaste", &env, &text()).unwrap().url.as_deref(), Some("https://upaste.me/r/abc"));
    assert_eq!(text_part(&parts(&rx.recv().unwrap()), "paste"), "hello paste");
    let env = env_with(&base, &[("username", "me@x"), ("ttl", "3600")], &[("onetimesecret.api_key", "OK"), ("onetimesecret.passphrase", "pp")]);
    assert_eq!(run("onetimesecret", &env, &text()).unwrap().url, Some(format!("{base}/secret/sk123")));
    let req = rx.recv().unwrap();
    assert_eq!(req.path, "/api/v1/share");
    assert!(req.header("authorization").unwrap().starts_with("Basic "));
    let f = form(&req);
    assert_eq!(get(&f, "secret").as_deref(), Some("hello paste"));
    assert_eq!(get(&f, "passphrase").as_deref(), Some("pp"));
}

#[test]
fn text_uploaders_reject_images() {
    let env = env_with("http://127.0.0.1:9", &[], &[]);
    let e = run("paste_rs", &env, &png()).unwrap_err().to_string();
    assert!(e.contains("cannot upload"), "{e}");
}

// ------------------------------------------------------------------------------ URL shorteners

#[test]
fn simple_get_shorteners() {
    let (base, rx) = serve(4, |r| {
        if r.path.starts_with("/create.php") {
            Reply::ok("https://is.gd/abc")
        } else if r.path.starts_with("/api-create.php") {
            Reply::ok("https://tinyurl.com/2abc")
        } else {
            Reply::ok("https://da.gd/xyz\n")
        }
    });
    let env = env_with(&base, &[], &[]);
    for (id, want) in [("is_gd", "https://is.gd/abc"), ("v_gd", "https://is.gd/abc"), ("tinyurl", "https://tinyurl.com/2abc"), ("dagd", "https://da.gd/xyz")] {
        let r = run(id, &env, &url()).unwrap();
        assert_eq!(r.short_url.as_deref(), Some(want), "{id}");
        let q = query(&rx.recv().unwrap());
        assert_eq!(get(&q, "url").as_deref(), Some("https://long.example/a?b=c&d=e"), "{id}");
    }
}

#[test]
fn is_gd_error() {
    let (base, _rx) = serve(1, |_| Reply { status: 400, headers: vec![], body: "Error: Please enter a valid URL to shorten".into() });
    let env = env_with(&base, &[], &[]);
    assert!(run("is_gd", &env, &url()).unwrap_err().to_string().contains("valid URL"));
}

#[test]
fn api_key_shorteners() {
    let (base, rx) = serve(6, |r| match r.path.split('?').next().unwrap() {
        "/api/v2/links" => Reply { status: 201, headers: vec![], body: r#"{"id":"x","link":"https://kutt.it/abc"}"#.into() },
        "/yourls-api.php" => Reply::ok(r#"{"status":"success","shorturl":"https://sho.rt/1"}"#),
        "/rest/v3/short-urls" => Reply::ok(r#"{"shortUrl":"https://s.test/abc","shortCode":"abc"}"#),
        "/api/v2/action/shorten" | "/api.php" => Reply::ok("https://polr.example/x"),
        _ => Reply::ok("{\"short\":\"\u{200b}\u{200c}\",\"url\":\"https://zws.im/\u{200b}\u{200c}\"}"),
    });
    let env = env_with(&base, &[("instance", &base), ("domain", "s.example")], &[("kutt.api_key", "KK")]);
    assert_eq!(run("kutt", &env, &url()).unwrap().short_url.as_deref(), Some("https://kutt.it/abc"));
    let req = rx.recv().unwrap();
    assert_eq!(req.header("x-api-key"), Some("KK"));
    assert_eq!(json(&req)["target"], "https://long.example/a?b=c&d=e");
    assert_eq!(json(&req)["domain"], "s.example");

    let env = env_with(&base, &[("instance", &base)], &[("yourls.signature", "SIG")]);
    assert_eq!(run("yourls", &env, &url()).unwrap().short_url.as_deref(), Some("https://sho.rt/1"));
    let f = form(&rx.recv().unwrap());
    assert_eq!(get(&f, "signature").as_deref(), Some("SIG"));
    assert_eq!(get(&f, "action").as_deref(), Some("shorturl"));

    let env = env_with(&base, &[("instance", &base)], &[("shlink.api_key", "SH")]);
    assert_eq!(run("shlink", &env, &url()).unwrap().short_url.as_deref(), Some("https://s.test/abc"));
    let req = rx.recv().unwrap();
    assert_eq!(req.header("x-api-key"), Some("SH"));
    assert_eq!(json(&req)["longUrl"], "https://long.example/a?b=c&d=e");

    let mut env = env_with(&base, &[("url", &base)], &[("polr.api_key", "PK")]);
    env.options.insert("secret".into(), true.into());
    assert_eq!(run("polr", &env, &url()).unwrap().short_url.as_deref(), Some("https://polr.example/x"));
    let q = query(&rx.recv().unwrap());
    assert_eq!((get(&q, "key").as_deref(), get(&q, "is_secret").as_deref()), (Some("PK"), Some("true")));
    env.options.insert("polr_v1".into(), true.into());
    run("polr", &env, &url()).unwrap();
    let q = query(&rx.recv().unwrap());
    assert_eq!((get(&q, "apikey").as_deref(), get(&q, "action").as_deref()), (Some("PK"), Some("shorten")));

    let env = env_with(&base, &[("api_url", &base)], &[]);
    assert_eq!(run("zws", &env, &url()).unwrap().short_url.as_deref(), Some("https://zws.im/\u{200b}\u{200c}"));
    assert_eq!(json(&rx.recv().unwrap())["url"], "https://long.example/a?b=c&d=e");
}

#[test]
fn shorten_rejects_non_web_urls() {
    let env = env_with("http://127.0.0.1:9", &[], &[]);
    assert!(crate::shorten(&Registry::new(vec![]), "is_gd", &env.ctx(), "file:///etc/passwd").is_err());
    assert!(crate::shorten(&Registry::new(vec![]), "is_gd", &env.ctx(), "javascript:alert(1)").is_err());
}

// ------------------------------------------------------------------------------ email

/// Minimal SMTP server: records the DATA section.
fn smtp_mock() -> (u16, std::sync::mpsc::Receiver<(Vec<String>, String)>) {
    use std::io::{BufRead, BufReader, Write};
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let (s, _) = l.accept().unwrap();
        let mut w = s.try_clone().unwrap();
        let mut r = BufReader::new(s);
        let mut cmds = Vec::new();
        let mut data = String::new();
        w.write_all(b"220 mock ESMTP\r\n").unwrap();
        loop {
            let mut line = String::new();
            if r.read_line(&mut line).unwrap_or(0) == 0 {
                break;
            }
            let cmd = line.trim_end().to_string();
            cmds.push(cmd.clone());
            let up = cmd.to_ascii_uppercase();
            if up.starts_with("EHLO") {
                w.write_all(b"250-mock\r\n250 AUTH PLAIN LOGIN\r\n").unwrap();
            } else if up.starts_with("AUTH") {
                w.write_all(b"235 ok\r\n").unwrap();
            } else if up == "DATA" {
                w.write_all(b"354 go\r\n").unwrap();
                loop {
                    let mut l2 = String::new();
                    r.read_line(&mut l2).unwrap();
                    if l2 == ".\r\n" {
                        break;
                    }
                    data.push_str(&l2);
                }
                w.write_all(b"250 queued\r\n").unwrap();
            } else if up == "QUIT" {
                w.write_all(b"221 bye\r\n").unwrap();
                break;
            } else {
                w.write_all(b"250 ok\r\n").unwrap();
            }
        }
        tx.send((cmds, data)).unwrap();
    });
    (port, rx)
}

#[test]
fn email_over_local_relay() {
    let (port, rx) = smtp_mock();
    let mut env = env_with("", &[("server", "127.0.0.1"), ("security", "None"), ("from", "Me <me@example.com>"), ("to", "a@example.com, b@example.com"), ("subject", "Shot"), ("username", "me")], &[("email.password", "pw")]);
    env.options.insert("port".into(), toml::Value::Integer(port as i64));
    let r = run("email", &env, &png()).unwrap();
    assert!(r.url.is_none() && r.response.contains("2 recipient"));
    let (cmds, data) = rx.recv().unwrap();
    assert!(cmds.iter().any(|c| c.starts_with("AUTH")));
    assert!(cmds.iter().any(|c| c == "RCPT TO:<b@example.com>"), "{cmds:?}");
    assert!(data.contains("Subject: Shot") && data.contains("filename=\"shot.png\"") && data.contains("image/png"), "{data}");
    // To a relay on the internet, plain SMTP is refused before connecting: without the
    // opt-in, and also with it, since a password is saved for this destination.
    env.options.insert("server".into(), toml::Value::String("smtp.example.com".into()));
    env.settings.allow_insecure_http = false;
    assert!(run("email", &env, &png()).unwrap_err().to_string().contains("unencrypted"));
    env.settings.allow_insecure_http = true;
    assert!(run("email", &env, &png()).unwrap_err().to_string().contains("unencrypted"));
}

// ------------------------------------------------------------------------------ cancellation

#[test]
fn stop_cancels_a_running_http_upload() {
    use std::sync::atomic::Ordering;
    // A slow server that never answers; cancelling mid-body must end the upload promptly.
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", l.local_addr().unwrap());
    std::thread::spawn(move || {
        let (mut s, _) = l.accept().unwrap();
        let mut buf = [0u8; 16 * 1024];
        while std::io::Read::read(&mut s, &mut buf).unwrap_or(0) > 0 {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    });
    let env = Arc::new(env_with(&base, &[], &[]));
    let big = UploadData::Bytes { data: Arc::new(vec![0u8; 64 * 1024 * 1024]), name: "big.bin".into(), mime: "application/octet-stream".into() };
    let e2 = env.clone();
    let t = std::thread::spawn(move || run("catbox", &e2, &big));
    std::thread::sleep(std::time::Duration::from_millis(200));
    env.cancel.store(true, Ordering::Relaxed);
    let started = std::time::Instant::now();
    let r = t.join().unwrap();
    assert!(started.elapsed() < std::time::Duration::from_secs(5));
    let e = r.unwrap_err();
    assert!(e.to_string().contains("cancelled"));
    // Not an error to show, retry or work around with a fallback.
    assert!(crate::is_cancelled(&e) && !crate::is_retryable(&e) && crate::stops_fallbacks(&e), "{e:#}");
}

/// Whatever error an upload stopped by "Stop all uploads" ends in, it is a cancel.
#[test]
fn errors_after_stop_are_cancels() {
    let (base, _rx) = serve(1, |_| Reply { status: 500, headers: vec![], body: "busy".into() });
    let env = env_with(&base, &[], &[]);
    // The flag goes up while the request is out: the server's 500 must not become a popup.
    let stop = |_: u64, _: u64| env.cancel.store(true, std::sync::atomic::Ordering::SeqCst);
    let ctx = crate::UploadContext { progress: &stop, ..env.ctx() };
    let e = crate::upload(&Registry::new(vec![]), "catbox", &ctx, &png()).unwrap_err();
    assert!(crate::is_cancelled(&e), "{e:#}");
    // Before anything is sent.
    let e = run("catbox", &env, &png()).unwrap_err();
    assert!(crate::is_cancelled(&e), "{e:#}");
}

/// A 2xx answer without a link: the file may be stored, so no second copy anywhere.
#[test]
fn an_unreadable_answer_after_an_upload_is_final() {
    let (base, _rx) = serve(2, |_| Reply::ok("<html>Welcome</html>"));
    let env = env_with(&base, &[], &[]);
    let e = run("catbox", &env, &png()).unwrap_err();
    assert!(crate::is_unusable_answer(&e) && !crate::is_retryable(&e), "{e:#}");
    assert!(format!("{e:#}").contains("Welcome"), "{e:#}");
    let e = run("uguu", &env, &png()).unwrap_err();
    assert!(crate::is_unusable_answer(&e) && !crate::is_retryable(&e), "{e:#}");
}

fn fail(status: u16) -> Reply {
    Reply { status, headers: vec![], body: r#"{"error":"no"}"#.into() }
}

fn a_png() -> UploadData {
    UploadData::Bytes { data: std::sync::Arc::new(b"PNG".to_vec()), name: "a.png".into(), mime: "image/png".into() }
}

/// The file is stored and only the share link fails: an upload without that link, not a
/// failure (which would send the file again, and to the fallbacks).
#[test]
fn failed_share_link_is_still_an_upload() {
    let reg = crate::Registry::new(vec![]);
    type Pairs = &'static [(&'static str, &'static str)];
    let cases: [(&str, Pairs, Pairs, bool); 6] = [
        ("dropbox", &[], &[("dropbox.client_id", "c"), ("dropbox.access_token", "T")], false),
        ("onedrive", &[], &[("onedrive.client_id", "c"), ("onedrive.access_token", "T")], true),
        ("google_drive", &[], &[("google_drive.client_id", "c"), ("google_drive.access_token", "T")], true),
        ("box", &[], &[("box.client_id", "c"), ("box.access_token", "T")], true),
        ("webdav", &[("username", "bob"), ("path", "")], &[("webdav.password", "pw")], false),
        ("immich", &[], &[("immich.api_key", "K")], true),
    ];
    for (id, options, secrets, has_url) in cases {
        let (base, _rx) = serve(3, |r| {
            let p = r.path.as_str();
            if p.contains("shar") || p.contains("createLink") || p.contains("/permissions") || (r.method == "PUT" && p.contains("shared_link")) {
                fail(500)
            } else if p.contains("uploadType=resumable") {
                Reply { status: 200, headers: vec![("Location".into(), format!("http://{}/session", r.header("host").unwrap()))], body: "{}".into() }
            } else {
                Reply::ok(r#"{"id":"1","path_display":"/x/a (1).png","webUrl":"https://od.example/1","entries":[{"id":"1"}]}"#)
            }
        });
        let mut env = env_with(&base, options, secrets);
        env.options.insert("url".into(), base.clone().into());
        if id == "webdav" {
            env.options.insert("nextcloud_server".into(), base.clone().into());
        }
        let r = crate::upload(&reg, id, &env.ctx(), &a_png()).unwrap_or_else(|e| panic!("{id}: {e:#}"));
        assert!(r.warning.is_some(), "{id} says what is missing");
        assert_eq!(r.url.is_some(), has_url, "{id}: {:?}", r.url);
        if id == "dropbox" {
            assert_eq!(r.remote_name.as_deref(), Some("a (1).png"));
        }
    }
}

/// A refresh token is spent once, and the new tokens survive the upload failing.
#[test]
fn refreshed_tokens_survive_a_failed_upload() {
    let _alone = crate::browse::TAKES_UPDATED.lock().unwrap_or_else(|e| e.into_inner());
    let during = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = during.clone();
    let (base, rx) = serve(3, move |r| {
        if r.path == "/token" {
            return Reply::ok(r#"{"access_token":"NEW","refresh_token":"R2","expires_in":3600}"#);
        }
        // The upload still runs: quitting now must not lose the new tokens.
        seen.lock().unwrap().extend(crate::browse::take_updated_secrets());
        fail(500)
    });
    let id = "box@Refresh test";
    let mut reg = crate::Registry::new(vec![]);
    reg.add_accounts([id]);
    let key = |f: &str| format!("{id}.{f}");
    let mut env = env_with(&base, &[], &[]);
    for (f, v) in [("client_id", "c"), ("client_secret", "s"), ("access_token", "OLD"), ("refresh_token", "R1"), ("expires_at", "1")] {
        env.secrets.set(key(f), v);
    }
    // The second try (a retry, the next file) still has the old secrets.
    for _ in 0..2 {
        assert!(crate::upload(&reg, id, &env.ctx(), &a_png()).is_err());
    }
    let got: Vec<_> = rx.try_iter().collect();
    assert_eq!(got.iter().filter(|r| r.path == "/token").count(), 1);
    assert!(got.iter().filter(|r| r.path != "/token").all(|r| r.header("authorization") == Some("Bearer NEW")));
    let saved = during.lock().unwrap().clone();
    assert!(saved.contains(&(key("refresh_token"), "R2".into())), "{saved:?}");
}

/// Upload with `env`, then keep what it remembered, as the app does.
fn upload_and_save(id: &str, env: &mut Env, data: &UploadData) {
    let r = crate::upload(&crate::Registry::new(vec![]), id, &env.ctx(), data).unwrap_or_else(|e| panic!("{id}: {e:#}"));
    for (k, v) in r.updated_secrets {
        env.secrets.set(k, v);
    }
}

#[test]
fn a_changed_login_is_used() {
    let text = UploadData::Text { text: "hi".into(), name: "a.txt".into() };
    // Every login answers with a new token; "T1" stops working once it was used.
    for (id, user_key, secrets, data) in [
        ("imageshack", "username", vec![("imageshack.api_key", "k")], a_png()),
        ("puush", "email", vec![], a_png()),
        ("pastebin", "username", vec![("pastebin.dev_key", "d")], text),
        ("seafile", "username", vec![], a_png()),
    ] {
        let logins = std::sync::atomic::AtomicUsize::new(0);
        let (base, rx) = serve(40, move |r| {
            let body = String::from_utf8_lossy(&r.body).into_owned();
            let host = format!("http://{}", r.header("host").unwrap());
            let login = ["/v2/user/login", "/api/auth", "/api/api_login.php", "/api2/auth-token/"].contains(&r.path.as_str());
            if login {
                let t = format!("TOKEN{}", logins.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1);
                return Reply::ok(&match r.path.as_str() {
                    "/v2/user/login" => format!(r#"{{"result":{{"auth_token":"{t}"}}}}"#),
                    "/api/auth" => format!("0,{t},,0"),
                    "/api/api_login.php" => t,
                    _ => format!(r#"{{"token":"{t}"}}"#),
                });
            }
            let expired = body.contains("EXPIRED") || r.header("authorization").is_some_and(|a| a.contains("EXPIRED"));
            match r.path.as_str() {
                "/v2/images" if expired => Reply::ok(r#"{"success":false}"#),
                "/v2/images" => Reply::ok(r#"{"success":true,"result":{"images":[{"direct_link":"i.example/1.png"}]}}"#),
                "/api/up" if expired => Reply::ok("-1"),
                "/api/up" => Reply::ok("0,https://p.example/1,1,1"),
                "/api/api_post.php" if expired => Reply::ok("Bad API request, invalid or expired api_user_key"),
                "/api/api_post.php" => Reply::ok("https://pastebin.com/abc"),
                p if p.contains("/upload-link/") && expired => fail(401),
                p if p.contains("/upload-link/") => Reply::ok(&format!("\"{host}/up\"")),
                _ => Reply::ok("{}"),
            }
        });
        let mut env = env_with(&base, &[("url", &base), ("repo_id", "ab-12"), (user_key, "one")], &secrets);
        env.secrets.set(format!("{id}.password"), "pw-one");
        let logins = |env: &mut Env| {
            upload_and_save(id, env, &data);
            rx.try_iter().filter(|r| ["/v2/user/login", "/api/auth", "/api/api_login.php", "/api2/auth-token/"].contains(&r.path.as_str())).count()
        };
        assert_eq!(logins(&mut env), 1, "{id}: first login");
        assert_eq!(logins(&mut env), 0, "{id}: the token is remembered");
        env.options.insert(user_key.into(), "two".into());
        assert_eq!(logins(&mut env), 1, "{id}: another user name logs in again");
        env.secrets.set(format!("{id}.password"), "pw-two");
        assert_eq!(logins(&mut env), 1, "{id}: so does another password");
        // A token that is not accepted any more.
        let field = match id {
            "imageshack" => "auth_token",
            "puush" => "api_key",
            "pastebin" => "user_key",
            _ => "token",
        };
        env.secrets.set(format!("{id}.{field}"), "EXPIRED");
        assert_eq!(logins(&mut env), 1, "{id}: an expired token logs in again");
        // A token typed in by the user is used as it is.
        if id != "imageshack" {
            env.secrets.set(format!("{id}.{field}"), "TYPED");
            env.options.insert(user_key.into(), "three".into());
            assert_eq!(logins(&mut env), 0, "{id}: the user's own token");
        }
    }
}

/// "Stop all uploads" ends a copy to a folder, and nothing half-written stays there.
#[test]
fn folder_copy_can_be_cancelled() {
    let (src, dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let big = src.path().join("big.bin");
    std::fs::write(&big, vec![1u8; 5 << 20]).unwrap();
    let env = env_with("", &[("directory", dir.path().to_str().unwrap())], &[]);
    let stop = |done: u64, total: u64| {
        assert_eq!(total, 5 << 20);
        if done >= 2 << 20 {
            env.cancel.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    };
    let ctx = crate::UploadContext { progress: &stop, ..env.ctx() };
    let reg = crate::Registry::new(vec![]);
    assert!(crate::upload(&reg, "shared_folder", &ctx, &UploadData::from_path(&big)).is_err());
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    env.cancel.store(false, std::sync::atomic::Ordering::SeqCst);
    crate::upload(&reg, "shared_folder", &env.ctx(), &UploadData::from_path(&big)).unwrap();
    assert_eq!(std::fs::metadata(dir.path().join("big.bin")).unwrap().len(), 5 << 20);
}

/// A server (or a sign-in page in front of it) that redirects everything stores nothing.
#[test]
fn a_redirected_storage_upload_is_not_stored() {
    for status in [301, 302, 303] {
        for (id, opts, secrets) in [
            ("webdav", &[("username", "bob"), ("path", "Shots")][..], &[("webdav.password", "pw")][..]),
            ("webdav", &[("username", "bob"), ("path", "")], &[("webdav.password", "pw")]),
            ("s3", &[("bucket", "shots"), ("path_style", "true")], &[("s3.access_key", "AK"), ("s3.secret_key", "SK")]),
            ("azure", &[("account", "acc"), ("container", "shots")], &[("azure.sas", "sv=1")]),
        ] {
            let (base, rx) = serve(6, move |r| if r.path == "/login" { Reply::ok("<html>Sign in</html>") } else { Reply::redirect(status, "/login") });
            let mut env = env_with(&base, opts, secrets);
            env.options.insert("url".into(), base.clone().into());
            env.options.insert("endpoint".into(), base.clone().into());
            let e = run(id, &env, &png()).expect_err(&format!("{id}, HTTP {status}")).to_string();
            assert!(e.contains("/login"), "{id} says where it was sent: {e}");
            assert!(rx.try_iter().all(|r| r.path != "/login" || r.body.is_empty()), "{id}: the file is not sent to the page");
        }
    }
}

#[test]
fn a_folder_that_redirects_to_its_slash_exists() {
    let (base, rx) = serve(3, |r| match (r.method.as_str(), r.path.as_str()) {
        ("MKCOL", "/Shots") => Reply::redirect(301, "/Shots/"),
        ("MKCOL", "/Shots/") => fail(405),
        _ => Reply { status: 201, headers: vec![], body: String::new() },
    });
    let env = env_with(&base, &[("url", &base), ("username", "bob"), ("path", "Shots")], &[("webdav.password", "pw")]);
    run("webdav", &env, &png()).unwrap();
    assert_eq!(rx.try_iter().last().map(|r| (r.method, r.path)), Some(("PUT".into(), "/Shots/shot.png".into())));
}

/// S3 answers a wrong region with a 301 that has no address, only a message.
#[test]
fn a_redirect_without_an_address_keeps_the_servers_message() {
    let (base, _rx) = serve(1, |_| Reply { status: 301, headers: vec![], body: "<Error><Message>Use the right endpoint</Message></Error>".into() });
    let env = env_with(&base, &[("endpoint", &base), ("bucket", "shots"), ("path_style", "true")], &[("s3.access_key", "AK"), ("s3.secret_key", "SK")]);
    let e = run("s3", &env, &png()).unwrap_err().to_string();
    assert!(e.contains("Use the right endpoint"), "{e}");
}

#[test]
fn webdav_uploads_into_the_folder_it_made() {
    let (base, rx) = serve(3, |_| Reply { status: 201, headers: vec![], body: String::new() });
    let env = env_with(&base, &[("url", &base), ("username", "bob"), ("path", "Captare/%guid")], &[("webdav.password", "pw")]);
    run("webdav", &env, &png()).unwrap();
    let got: Vec<_> = rx.try_iter().collect();
    assert_eq!((got[1].method.as_str(), got[2].method.as_str()), ("MKCOL", "PUT"));
    assert_eq!(got[2].path, format!("{}/shot.png", got[1].path));
}

#[test]
fn b2_key_of_another_bucket_is_refused() {
    let (base, rx) = serve_self(4, |r, me| match r.path.as_str() {
        "/b2api/v2/b2_authorize_account" => Reply::ok(&format!(
            r#"{{"authorizationToken":"TOKEN","apiUrl":"{me}","downloadUrl":"{me}","accountId":"A","allowed":{{"bucketId":"B1","bucketName":"private"}}}}"#
        )),
        "/b2api/v2/b2_get_upload_url" => Reply::ok(&format!(r#"{{"uploadUrl":"{me}/up","authorizationToken":"UPTOKEN"}}"#)),
        "/b2api/v2/b2_list_file_names" => Reply::ok(r#"{"files":[],"nextFileName":null}"#),
        _ => Reply::ok("{}"),
    });
    let mut env = env_with(&base, &[("bucket", "public")], &[("b2.key_id", "K"), ("b2.app_key", "S")]);
    let e = run("b2", &env, &png()).unwrap_err().to_string();
    assert!(e.contains("\"private\""), "{e}");
    let e = crate::browse::list(&Registry::new(vec![]), "b2", &env.ctx(), "").unwrap_err().to_string();
    assert!(e.contains("\"private\""), "{e}");
    assert_eq!(rx.try_iter().count(), 2, "nothing but the sign-in");
    env.options.insert("bucket".into(), "Private".into());
    assert!(crate::browse::list(&Registry::new(vec![]), "b2", &env.ctx(), "").is_ok(), "bucket names ignore case");
}

/// Deleting the newest version must not bring the one before it back.
#[test]
fn b2_delete_hides_older_versions() {
    for (versions, hides) in [
        (r#"{"fileName":"a.png","fileId":"2","action":"upload"},{"fileName":"a.png","fileId":"1","action":"upload"}"#, true),
        (r#"{"fileName":"a.png","fileId":"2","action":"upload"},{"fileName":"a.png","fileId":"1","action":"hide"}"#, false),
        (r#"{"fileName":"a.png","fileId":"2","action":"upload"},{"fileName":"a.png2","fileId":"1","action":"upload"}"#, false),
        (r#"{"fileName":"a.png","fileId":"2","action":"upload"}"#, false),
    ] {
        let (base, rx) = serve_self(4, move |r, me| match r.path.as_str() {
            "/b2api/v2/b2_authorize_account" => {
                Reply::ok(&format!(r#"{{"authorizationToken":"TOKEN","apiUrl":"{me}","downloadUrl":"{me}","accountId":"A","allowed":{{"bucketId":"B1","bucketName":"b"}}}}"#))
            }
            "/b2api/v2/b2_list_file_versions" => Reply::ok(&format!(r#"{{"files":[{versions}]}}"#)),
            _ => Reply::ok("{}"),
        });
        let env = env_with(&base, &[("bucket", "b")], &[("b2.key_id", "K"), ("b2.app_key", "S")]);
        crate::browse::delete(&Registry::new(vec![]), "b2", &env.ctx(), "a.png").unwrap();
        let got: Vec<_> = rx.try_iter().collect();
        let deleted: Vec<_> = got.iter().filter(|r| r.path.ends_with("b2_delete_file_version")).map(|r| json(r)["fileId"].clone()).collect();
        assert_eq!(deleted, ["2"], "only the version that was listed");
        let hidden: Vec<_> = got.iter().filter(|r| r.path.ends_with("b2_hide_file")).map(|r| json(r)["fileName"].clone()).collect();
        assert_eq!(hidden.len(), hides as usize, "{versions}");
    }
}

/// The video is stored once its code is known: a failed check never sends it again.
#[test]
fn streamable_goes_on_after_a_failed_check() {
    let video = UploadData::Bytes { data: Arc::new(b"MP4".to_vec()), name: "v.mp4".into(), mime: "video/mp4".into() };
    let secrets = [("streamable.password", "pw")];
    let checks = std::sync::atomic::AtomicUsize::new(0);
    let (base, _rx) = serve(3, move |r| match r.path.as_str() {
        "/upload" => Reply::ok(r#"{"shortcode":"abc"}"#),
        _ if checks.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 => Reply { status: 502, headers: vec![], body: "<html>Bad Gateway</html>".into() },
        _ => Reply::ok(r#"{"status":2,"url":"streamable.com/abc"}"#),
    });
    let r = run("streamable", &env_with(&base, &[("email", "a@example.com")], &secrets), &video).unwrap();
    assert_eq!((r.url.as_deref(), &r.warning, r.unconfirmed), (Some("https://streamable.com/abc"), &None, false));

    // The checks never work: the link is known all the same, the local file should stay.
    let (base, rx) = serve(20, |r| if r.path == "/upload" { Reply::ok(r#"{"shortcode":"abc"}"#) } else { fail(502) });
    let r = run("streamable", &env_with(&base, &[("email", "a@example.com")], &secrets), &video).unwrap();
    assert_eq!(r.url.as_deref(), Some("https://streamable.com/abc"));
    assert!(r.warning.is_some() && r.unconfirmed && !r.is_complete());
    assert_eq!(rx.try_iter().filter(|r| r.path == "/upload").count(), 1);

    let (base, _rx) = serve(2, |r| if r.path == "/upload" { Reply::ok(r#"{"shortcode":"abc"}"#) } else { Reply::ok(r#"{"status":3,"message":"not a video"}"#) });
    let e = run("streamable", &env_with(&base, &[("email", "a@example.com")], &secrets), &video).unwrap_err().to_string();
    assert!(e.contains("not a video"), "{e}");
}

#[test]
fn mediafire_goes_on_after_a_failed_check() {
    for works in [true, false] {
        let checks = std::sync::atomic::AtomicUsize::new(0);
        let (base, _rx) = serve(20, move |r| {
            if r.path.contains("get_session_token") {
                Reply::ok(r#"{"response":{"session_token":"SESSION"}}"#)
            } else if r.path.contains("simple.php") {
                Reply::ok(r#"{"response":{"doupload":{"key":"UPKEY1"}}}"#)
            } else if !works || checks.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
                fail(502)
            } else {
                Reply::ok(r#"{"response":{"doupload":{"quickkey":"QK","fileerror":""}}}"#)
            }
        });
        let env = env_with(&base, &[("app_id", "42"), ("email", "a@example.com")], &[("mediafire.api_key", "KEY"), ("mediafire.password", "pw")]);
        let r = run("mediafire", &env, &png()).unwrap();
        assert_eq!(r.url.as_deref(), works.then_some("https://www.mediafire.com/file/QK"));
        assert_eq!((r.warning.is_none(), r.is_complete()), (works, works));
    }
}

#[test]
fn onedrive_remembers_the_name_it_stored() {
    let (base, _rx) = serve(1, |_| Reply::ok(r#"{"id":"I1","name":"shot 1.png","webUrl":"https://onedrive.example/I1"}"#));
    let env = env_with(&base, &[("share", "false")], &[("onedrive.client_id", "c"), ("onedrive.access_token", "TOK")]);
    assert_eq!(run("onedrive", &env, &png()).unwrap().remote_name.as_deref(), Some("shot 1.png"));
}

/// Hosts that answer an upload by sending the browser to its page.
#[test]
fn custom_uploaders_follow_to_the_result_page() {
    for method in ["POST", "PUT"] {
        for status in [301, 302, 303] {
            let (base, rx) = serve(2, move |r| if r.path == "/up" { Reply::redirect(status, "/view/abc") } else { Reply::ok("<html>file page</html>") });
            let json = format!(r#"{{"Version":"15.0.0","Name":"M","DestinationType":"ImageUploader","RequestMethod":"{method}","RequestURL":"{base}/up","Body":"Binary","URL":"{{responseurl}}"}}"#);
            let reg = Registry::new(vec![crate::sxcu::parse(&json).unwrap()]);
            let r = upload(&reg, "custom:M", &Env::new().ctx(), &png()).unwrap();
            assert_eq!(r.url, Some(format!("{base}/view/abc")), "{method}, HTTP {status}");
            let page = rx.try_iter().last().unwrap();
            assert_eq!((page.method.as_str(), page.body.len()), ("GET", 0));
        }
    }
}

// ------------------------------------------------------------------------------ managing uploads

use crate::remote::{self, Done, Remote, RemoteAction};

/// An upload as History keeps it: its link and handle.
fn kept(url: &str, pairs: &[(&str, &str)]) -> Remote {
    Remote { url: Some(url.into()), handle: remote::handle(pairs.iter().map(|(k, v)| (*k, Some(v.to_string())))), ..Remote::default() }
}

fn act(id: &str, env: &Env, r: &Remote, a: RemoteAction) -> anyhow::Result<Done> {
    let reg = Registry::new(vec![]);
    assert!(remote::actions(&reg, id, r).contains(&a), "{id} does not offer {a:?} for {r:?}");
    remote::run(&reg, id, &env.ctx(), r, a)
}

#[test]
fn imgur_keeps_its_delete_hash_and_deletes_with_it() {
    let (base, rx) = serve(2, |r| match r.method.as_str() {
        "DELETE" => Reply::ok(r#"{"success":true,"status":200,"data":true}"#),
        _ => Reply::ok(r#"{"success":true,"data":{"id":"abc","link":"https://i.imgur.com/abc.png","deletehash":"DH"}}"#),
    });
    let env = env_with(&base, &[], &[("imgur.client_id", "CID")]);
    let up = run("imgur", &env, &png()).unwrap();
    assert_eq!((up.uploader.as_str(), up.handle.get("deletehash").and_then(|v| v.as_str())), ("imgur", Some("DH")));
    rx.recv().unwrap();
    let r = Remote { url: up.url, handle: up.handle, ..Remote::default() };
    assert_eq!(act("imgur", &env, &r, RemoteAction::Delete).unwrap(), Done::Done);
    let req = rx.recv().unwrap();
    assert_eq!((req.method.as_str(), req.path.as_str()), ("DELETE", "/3/image/DH"));
    assert_eq!(req.header("authorization"), Some("Client-ID CID"));
}

#[test]
fn older_imgur_and_0x0_entries_delete_from_their_links() {
    // Already gone counts as deleted.
    let (base, rx) = serve(1, |_| Reply { status: 404, headers: vec![], body: "{}".into() });
    let env = env_with(&base, &[], &[("imgur.client_id", "CID")]);
    let r = Remote { url: Some("https://i.imgur.com/a.png".into()), deletion_url: Some("https://imgur.com/delete/OLD1".into()), ..Remote::default() };
    assert_eq!(act("imgur", &env, &r, RemoteAction::Delete).unwrap(), Done::Done);
    assert_eq!(rx.recv().unwrap().path, "/3/image/OLD1");
    // 0x0.st: the token goes only to the file's own link.
    let (base, rx) = serve(1, |_| Reply::ok(""));
    let r = Remote { url: Some(format!("{base}/x.png")), deletion_url: Some(format!("{base}/x.png#token=T%2B1")), ..Remote::default() };
    assert_eq!(act("0x0", &Env::new(), &r, RemoteAction::Delete).unwrap(), Done::Done);
    let req = rx.recv().unwrap();
    assert_eq!((req.method.as_str(), req.path.as_str()), ("POST", "/x.png"));
    let f = form(&req);
    assert_eq!((get(&f, "token").as_deref(), get(&f, "delete").as_deref()), (Some("T+1"), Some("")));
}

#[test]
fn catbox_deletes_only_what_the_account_uploaded() {
    let (base, rx) = serve(2, |_| Reply::ok("Files successfully deleted."));
    let env = env_with(&base, &[], &[("catbox.userhash", "UH")]);
    // Anonymous uploads can't be deleted.
    assert!(remote::actions(&Registry::new(vec![]), "catbox", &kept("https://files.catbox.moe/a.png", &[("file", "a.png")])).is_empty());
    let r = kept("https://files.catbox.moe/a.png", &[("file", "a.png"), ("account", "1")]);
    assert_eq!(act("catbox", &env, &r, RemoteAction::Delete).unwrap(), Done::Done);
    let req = rx.recv().unwrap();
    assert_eq!(req.path, "/user/api.php");
    let p = parts(&req);
    assert_eq!((text_part(&p, "reqtype"), text_part(&p, "userhash"), text_part(&p, "files")), ("deletefiles".into(), "UH".into(), "a.png".into()));
    drop(rx);
    let (base, _rx) = serve(1, |_| Reply::ok("File doesn't belong to you."));
    let env = env_with(&base, &[], &[("catbox.userhash", "UH")]);
    let e = act("catbox", &env, &r, RemoteAction::Delete).unwrap_err().to_string();
    assert!(e.contains("belong"), "{e}");
}

#[test]
fn pastes_delete_with_their_ids() {
    // Gist
    let (base, rx) = serve(1, |_| Reply { status: 204, headers: vec![], body: String::new() });
    let env = env_with(&base, &[("api_url", base.as_str())], &[("gist.access_token", "GT")]);
    let r = kept("https://gist.github.com/someone/abc123", &[]);
    assert_eq!(act("gist", &env, &r, RemoteAction::Delete).unwrap(), Done::Done);
    let req = rx.recv().unwrap();
    assert_eq!((req.method.as_str(), req.path.as_str(), req.header("authorization")), ("DELETE", "/gists/abc123", Some("Bearer GT")));
    // paste.rs: the id is the link's last part, without the extension.
    let (base, rx) = serve(1, |_| Reply::ok(""));
    let env = env_with(&base, &[], &[]);
    assert_eq!(act("paste_rs", &env, &kept("https://paste.rs/Xy7.txt", &[]), RemoteAction::Delete).unwrap(), Done::Done);
    assert_eq!(rx.recv().unwrap().path, "/Xy7");
    // Paste.ee
    let (base, rx) = serve(1, |_| Reply::ok(r#"{"success":true}"#));
    let env = env_with(&base, &[], &[("paste_ee.api_key", "PK")]);
    assert_eq!(act("paste_ee", &env, &kept("https://paste.ee/p/q1", &[("id", "q1")]), RemoteAction::Delete).unwrap(), Done::Done);
    let req = rx.recv().unwrap();
    assert_eq!((req.path.as_str(), req.header("x-auth-token")), ("/v1/pastes/q1", Some("PK")));
    // Pastebin: only pastes made signed in.
    let (base, rx) = serve(2, |_| Reply::ok("Paste Removed"));
    let env = env_with(&base, &[], &[("pastebin.dev_key", "DK"), ("pastebin.user_key", "UK")]);
    assert!(remote::actions(&Registry::new(vec![]), "pastebin", &kept("https://pastebin.com/K1", &[("key", "K1")])).is_empty());
    assert_eq!(act("pastebin", &env, &kept("https://pastebin.com/K1", &[("key", "K1"), ("account", "1")]), RemoteAction::Delete).unwrap(), Done::Done);
    let f = form(&rx.recv().unwrap());
    assert_eq!((get(&f, "api_option").as_deref(), get(&f, "api_paste_key").as_deref(), get(&f, "api_user_key").as_deref()), (Some("delete"), Some("K1"), Some("UK")));
}

#[test]
fn privatebin_deletes_on_the_pastes_own_server_and_keeps_the_password_home() {
    let (base, rx) = serve(2, |_| Reply::ok(r#"{"status":0,"id":"P1"}"#));
    // An older entry: the id and token come from its deletion link.
    let r = Remote { url: Some(format!("{base}/?P1#key")), deletion_url: Some(format!("{base}/?pasteid=P1&deletetoken=DT")), ..Remote::default() };
    let env = env_with(&base, &[("url", &format!("{base}/")), ("username", "me")], &[("privatebin.password", "pw")]);
    assert_eq!(act("privatebin", &env, &r, RemoteAction::Delete).unwrap(), Done::Done);
    let req = rx.recv().unwrap();
    assert_eq!(json(&req), serde_json::json!({"pasteid": "P1", "deletetoken": "DT"}));
    assert_eq!(req.header("x-requested-with"), Some("JSONHttpRequest"));
    assert!(req.header("authorization").is_some(), "the configured server gets its password");
    // A paste on another server never gets the configured server's password.
    let env = env_with(&base, &[("url", "https://other.example/"), ("username", "me")], &[("privatebin.password", "pw")]);
    act("privatebin", &env, &r, RemoteAction::Delete).unwrap();
    assert_eq!(rx.recv().unwrap().header("authorization"), None);
}

#[test]
fn short_links_delete_and_count_clicks() {
    // Kutt
    let (base, rx) = serve(2, |r| if r.method == "DELETE" { Reply::ok(r#"{"message":"Deleted"}"#) } else { Reply::ok(r#"{"total":42}"#) });
    let env = env_with(&base, &[("instance", base.as_str())], &[("kutt.api_key", "KK")]);
    let r = kept("https://kutt.it/ab", &[("id", "u-1")]);
    assert_eq!(act("kutt", &env, &r, RemoteAction::Clicks).unwrap(), Done::Clicks(42));
    let req = rx.recv().unwrap();
    assert_eq!((req.path.as_str(), req.header("x-api-key")), ("/api/v2/links/u-1/stats", Some("KK")));
    assert_eq!(act("kutt", &env, &r, RemoteAction::Delete).unwrap(), Done::Done);
    assert_eq!(rx.recv().unwrap().method, "DELETE");
    // Bitly: edited links can't be deleted.
    let (base, rx) = serve(2, |r| if r.method == "DELETE" { Reply { status: 403, headers: vec![], body: r#"{"message":"FORBIDDEN"}"#.into() } } else { Reply::ok(r#"{"total_clicks":7}"#) });
    let env = env_with(&base, &[], &[("bitly.access_token", "BT")]);
    let r = kept("https://bit.ly/abc", &[("id", "bit.ly/abc")]);
    assert_eq!(act("bitly", &env, &r, RemoteAction::Clicks).unwrap(), Done::Clicks(7));
    assert!(rx.recv().unwrap().path.starts_with("/v4/bitlinks/bit.ly/abc/clicks/summary"));
    let e = act("bitly", &env, &r, RemoteAction::Delete).unwrap_err().to_string();
    assert!(e.contains("never edited"), "{e}");
    rx.recv().unwrap();
    // Shlink
    let (base, rx) = serve(2, |r| if r.method == "DELETE" { Reply { status: 422, headers: vec![], body: "{}".into() } } else { Reply::ok(r#"{"visitsSummary":{"total":3}}"#) });
    let env = env_with(&base, &[("instance", base.as_str())], &[("shlink.api_key", "SK")]);
    let r = kept("https://s.example/c1", &[("code", "c1"), ("domain", "s.example")]);
    assert_eq!(act("shlink", &env, &r, RemoteAction::Clicks).unwrap(), Done::Clicks(3));
    assert_eq!(rx.recv().unwrap().path, "/rest/v3/short-urls/c1?domain=s.example");
    assert!(act("shlink", &env, &r, RemoteAction::Delete).unwrap_err().to_string().contains("keeps this link"));
    rx.recv().unwrap();
    // YOURLS: clicks only, from an older entry's short link.
    let (base, rx) = serve(1, |_| Reply::ok(r#"{"link":{"clicks":"12"}}"#));
    let env = env_with(&base, &[("instance", base.as_str())], &[("yourls.signature", "SIG")]);
    let r = Remote { short_url: Some("https://sho.rt/kw".into()), ..Remote::default() };
    assert_eq!(remote::actions(&Registry::new(vec![]), "yourls", &r), vec![RemoteAction::Clicks]);
    assert_eq!(act("yourls", &env, &r, RemoteAction::Clicks).unwrap(), Done::Clicks(12));
    let f = form(&rx.recv().unwrap());
    assert_eq!((get(&f, "action").as_deref(), get(&f, "shorturl").as_deref()), (Some("url-stats"), Some("kw")));
}

#[test]
fn cloud_drives_stop_sharing_and_delete() {
    // Dropbox: a link already ended counts as done.
    let (base, rx) = serve(1, |_| Reply { status: 409, headers: vec![], body: r#"{"error_summary":"shared_link_not_found/"}"#.into() });
    let env = env_with(&base, &[], &[("dropbox.client_id", "c"), ("dropbox.access_token", "T")]);
    let r = kept("https://www.dropbox.com/s/x", &[("path", "Captare/a.png"), ("link", "https://www.dropbox.com/s/x")]);
    assert_eq!(act("dropbox", &env, &r, RemoteAction::StopSharing).unwrap(), Done::Done);
    let req = rx.recv().unwrap();
    assert_eq!((req.path.as_str(), json(&req)["url"].as_str()), ("/2/sharing/revoke_shared_link", Some("https://www.dropbox.com/s/x")));
    // OneDrive
    let (base, rx) = serve(1, |_| Reply { status: 204, headers: vec![], body: String::new() });
    let env = env_with(&base, &[], &[("onedrive.client_id", "c"), ("onedrive.access_token", "T")]);
    let r = kept("https://1drv.ms/x", &[("path", "Shots/a.png"), ("item_id", "I1"), ("permission_id", "P1")]);
    assert_eq!(act("onedrive", &env, &r, RemoteAction::StopSharing).unwrap(), Done::Done);
    let req = rx.recv().unwrap();
    assert_eq!((req.method.as_str(), req.path.as_str()), ("DELETE", "/v1.0/me/drive/items/I1/permissions/P1"));
    // Google Drive
    let (base, rx) = serve(1, |_| Reply { status: 204, headers: vec![], body: String::new() });
    let env = env_with(&base, &[], &[("google_drive.client_id", "c"), ("google_drive.access_token", "T")]);
    let r = kept("https://drive.google.com/file/d/F1/view", &[("path", "F1"), ("public", "1")]);
    assert_eq!(act("google_drive", &env, &r, RemoteAction::StopSharing).unwrap(), Done::Done);
    assert_eq!(rx.recv().unwrap().path, "/drive/v3/files/F1/permissions/anyoneWithLink?supportsAllDrives=true");
    // Box: deleting goes to its trash; ending the link clears it.
    let (base, rx) = serve(2, |_| Reply { status: 204, headers: vec![], body: String::new() });
    let env = env_with(&base, &[], &[("box.client_id", "c"), ("box.access_token", "T")]);
    let r = kept("https://app.box.com/s/x", &[("file_id", "123"), ("shared", "1")]);
    assert_eq!(act("box", &env, &r, RemoteAction::StopSharing).unwrap(), Done::Done);
    let req = rx.recv().unwrap();
    assert_eq!((req.method.as_str(), req.path.as_str()), ("PUT", "/2.0/files/123?fields=shared_link"));
    assert_eq!(json(&req), serde_json::json!({"shared_link": null}));
    assert_eq!(act("box", &env, &r, RemoteAction::Delete).unwrap(), Done::Done);
    assert_eq!(rx.recv().unwrap().method, "DELETE");
    // YouTube: an upload-only sign-in is asked to sign in again.
    let (base, rx) = serve(1, |_| Reply { status: 403, headers: vec![], body: r#"{"error":{"message":"Request had insufficient authentication scopes."}}"#.into() });
    let env = env_with(&base, &[], &[("youtube.client_id", "c"), ("youtube.access_token", "T")]);
    let e = act("youtube", &env, &kept("https://www.youtube.com/watch?v=V1", &[("video_id", "V1")]), RemoteAction::Delete).unwrap_err().to_string();
    assert!(e.contains("sign in again"), "{e}");
    assert_eq!(rx.recv().unwrap().path, "/youtube/v3/videos?id=V1");
}

#[test]
fn more_hosts_delete() {
    // puush
    let (base, rx) = serve(1, |_| Reply::ok("0,1,2"));
    let env = env_with(&base, &[], &[("puush.api_key", "PK")]);
    assert_eq!(act("puush", &env, &kept("https://puu.sh/a/b.png", &[("id", "77")]), RemoteAction::Delete).unwrap(), Done::Done);
    let req = rx.recv().unwrap();
    assert_eq!(req.path, "/api/del");
    assert_eq!(text_part(&parts(&req), "i"), "77");
    // transfer.sh: DELETE on the upload's own deletion link.
    let (base, rx) = serve(1, |_| Reply::ok(""));
    let r = Remote { url: Some(format!("{base}/t/a.png")), deletion_url: Some(format!("{base}/t/a.png/DTOKEN")), ..Remote::default() };
    assert_eq!(act("transfersh", &Env::new(), &r, RemoteAction::Delete).unwrap(), Done::Done);
    let req = rx.recv().unwrap();
    assert_eq!((req.method.as_str(), req.path.as_str()), ("DELETE", "/t/a.png/DTOKEN"));
    // s-ul deletes on its page, with the key from the settings (no longer kept in History).
    let env = env_with("http://127.0.0.1:9", &[], &[("sul.api_key", "SK")]);
    match act("sul", &env, &kept("https://s-ul.eu/abc.png", &[("file", "abc.png")]), RemoteAction::Delete).unwrap() {
        Done::Open(u) => assert_eq!(u, "https://s-ul.eu/delete.php?key=SK&file=abc.png"),
        d => panic!("{d:?}"),
    }
    // OneTimeSecret burns secrets made with the account.
    let (base, rx) = serve(1, |_| Reply::ok(r#"{"state":"burned"}"#));
    let env = env_with(&base, &[("username", "me")], &[("onetimesecret.api_key", "OK")]);
    assert_eq!(act("onetimesecret", &env, &kept("https://onetimesecret.com/secret/s1", &[("metadata_key", "M1"), ("account", "1")]), RemoteAction::Delete).unwrap(), Done::Done);
    let req = rx.recv().unwrap();
    assert_eq!(req.path, "/api/v1/private/M1/burn");
    assert!(req.header("authorization").is_some_and(|a| a.starts_with("Basic ")));
}

#[test]
fn shortening_keeps_what_manages_the_link() {
    let (base, _rx) = serve(1, |_| Reply::ok(r#"{"id":"u-9","link":"https://kutt.it/zz","address":"zz"}"#));
    let env = env_with(&base, &[("instance", base.as_str())], &[("kutt.api_key", "KK")]);
    let s = crate::shorten_link(&Registry::new(vec![]), "kutt", &env.ctx(), "https://long.example/a").unwrap();
    assert_eq!((s.url.as_str(), s.uploader.as_str()), ("https://kutt.it/zz", "kutt"));
    assert_eq!(s.handle.get("id").and_then(|v| v.as_str()), Some("u-9"));
}

#[test]
fn self_hosted_servers_delete_and_stop_sharing() {
    // Immich: to its trash; a key without the permission is told which one it needs.
    let (base, rx) = serve(2, |r| if r.path.starts_with("/api/shared-links/") { Reply { status: 403, headers: vec![], body: "{}".into() } } else { Reply { status: 204, headers: vec![], body: String::new() } });
    let env = env_with(&base, &[("url", base.as_str())], &[("immich.api_key", "IK")]);
    let r = kept(&format!("{base}/share/abc"), &[("asset_id", "0a-1b"), ("link_id", "L1")]);
    assert_eq!(act("immich", &env, &r, RemoteAction::Delete).unwrap(), Done::Done);
    let req = rx.recv().unwrap();
    assert_eq!((req.method.as_str(), req.path.as_str(), req.header("x-api-key")), ("DELETE", "/api/assets", Some("IK")));
    assert_eq!(json(&req), serde_json::json!({"ids": ["0a-1b"], "force": false}));
    let e = act("immich", &env, &r, RemoteAction::StopSharing).unwrap_err().to_string();
    assert!(e.contains("sharedLink.delete"), "{e}");
    rx.recv().unwrap();
    // Seafile: with the remembered token.
    let (base, rx) = serve(2, |_| Reply::ok(r#"{"success":true}"#));
    let env = env_with(&base, &[("url", base.as_str())], &[("seafile.token", "ST")]);
    let r = kept(&format!("{base}/f/t1/"), &[("repo", "ab-12"), ("path", "/Captare/a b.png"), ("share_token", "t1")]);
    assert_eq!(act("seafile", &env, &r, RemoteAction::Delete).unwrap(), Done::Done);
    let req = rx.recv().unwrap();
    assert_eq!((req.path.as_str(), req.header("authorization")), ("/api2/repos/ab-12/file/?p=%2FCaptare%2Fa%20b.png", Some("Token ST")));
    assert_eq!(act("seafile", &env, &r, RemoteAction::StopSharing).unwrap(), Done::Done);
    assert_eq!(rx.recv().unwrap().path, "/api/v2.1/share-links/t1/");
    // Plik: with the upload's own token.
    let (base, rx) = serve(1, |_| Reply::ok("ok"));
    let env = env_with(&base, &[("url", base.as_str())], &[]);
    assert_eq!(act("plik", &env, &kept(&format!("{base}/file/U1/F1/a.png"), &[("upload_id", "U1"), ("upload_token", "UT")]), RemoteAction::Delete).unwrap(), Done::Done);
    let req = rx.recv().unwrap();
    assert_eq!((req.path.as_str(), req.header("x-uploadtoken")), ("/upload/U1", Some("UT")));
}

#[test]
fn flickr_asks_older_sign_ins_to_sign_in_again() {
    let (base, rx) = serve(2, |r| {
        if String::from_utf8_lossy(&r.body).contains("photo_id=P2") { Reply::ok(r#"{"stat":"ok"}"#) } else { Reply::ok(r#"{"stat":"fail","code":99,"message":"Insufficient permissions"}"#) }
    });
    let env = env_with(&base, &[], &[("flickr.client_id", "k"), ("flickr.client_secret", "s"), ("flickr.oauth_token", "t"), ("flickr.oauth_token_secret", "ts")]);
    let e = act("flickr", &env, &kept("https://flic.kr/p/1", &[("photo_id", "P1")]), RemoteAction::Delete).unwrap_err().to_string();
    assert!(e.contains("sign in again"), "{e}");
    let req = rx.recv().unwrap();
    assert_eq!(get(&form(&req), "method").as_deref(), Some("flickr.photos.delete"));
    assert!(req.header("authorization").is_some_and(|a| a.starts_with("OAuth ")));
    assert_eq!(act("flickr", &env, &kept("https://flic.kr/p/2", &[("photo_id", "P2")]), RemoteAction::Delete).unwrap(), Done::Done);
}

// ------------------------------------------------------------------------------ broken connections and damaged copies

fn big(len: usize) -> UploadData {
    let data = (0..len).map(|i| (i % 251) as u8).collect();
    UploadData::Bytes { data: Arc::new(data), name: "big.mp4".into(), mime: "video/mp4".into() }
}

fn bytes(d: &UploadData) -> Vec<u8> {
    d.range(0, u64::MAX).unwrap()
}

fn status(status: u16, headers: &[(&str, &str)], body: &str) -> Reply {
    Reply { status, headers: headers.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(), body: body.into() }
}

/// `bytes 5-9/10` → 5.
fn range_start(r: &Received) -> usize {
    r.header("content-range").and_then(|v| v.trim_start_matches("bytes ").split('-').next()?.parse().ok()).unwrap_or(0)
}

#[test]
fn onedrive_goes_on_after_a_failed_part() {
    let data = big(12 << 20);
    let store = Arc::new(Mutex::new((Vec::<u8>::new(), 0)));
    let kept = store.clone();
    let (base, _rx) = serve_self(6, move |r, me| {
        let mut s = kept.lock().unwrap();
        if r.path.ends_with(":/createUploadSession") {
            return Reply::ok(&format!(r#"{{"uploadUrl":"{me}/session/abc"}}"#));
        }
        if r.method == "GET" {
            return Reply::ok(&format!(r#"{{"nextExpectedRanges":["{}-"]}}"#, s.0.len()));
        }
        s.1 += 1;
        if s.1 == 2 {
            // Only some of the second part arrived.
            s.0.extend_from_slice(&r.body[..1000]);
            return status(503, &[], "busy");
        }
        assert_eq!(range_start(r), s.0.len());
        s.0.extend_from_slice(&r.body);
        if s.0.len() == 12 << 20 { status(201, &[], r#"{"id":"I","size":12582912,"webUrl":"https://o.example/I"}"#) } else { status(202, &[], "{}") }
    });
    let mut env = env_with(&base, &[], &[("onedrive.client_id", "c"), ("onedrive.access_token", "TOK")]);
    env.options.insert("share".into(), false.into());
    env.settings.retries = 2;
    run("onedrive", &env, &data).unwrap();
    assert!(store.lock().unwrap().0 == bytes(&data));
}

#[test]
fn google_goes_on_where_the_connection_broke() {
    // What the service says it has: some, nothing, or everything (only the answer was lost).
    for have in [Some(1000), None, Some(5000)] {
        let data = big(5000);
        let store = Arc::new(Mutex::new((Vec::<u8>::new(), 0)));
        let kept = store.clone();
        let done = r#"{"id":"VID123"}"#;
        let (base, _rx) = serve_self(4, move |r, me| {
            let mut s = kept.lock().unwrap();
            if r.path.starts_with("/upload/youtube") {
                return status(200, &[("Location", &format!("{me}/session/1"))], "");
            }
            if r.header("content-range") == Some("bytes */5000") {
                return match s.0.len() {
                    5000 => Reply::ok(done),
                    0 => status(308, &[], ""),
                    n => status(308, &[("Range", &format!("bytes=0-{}", n - 1))], ""),
                };
            }
            s.1 += 1;
            if s.1 == 1 {
                s.0 = r.body[..have.unwrap_or(0)].to_vec();
                return status(503, &[], "busy");
            }
            assert_eq!(range_start(r), s.0.len());
            s.0.extend_from_slice(&r.body);
            Reply::ok(done)
        });
        let mut env = env_with(&base, &[("privacy", "private"), ("short_link", "false")], &[("youtube.client_id", "c"), ("youtube.access_token", "TOK")]);
        env.settings.retries = 2;
        let r = run("youtube", &env, &data).unwrap();
        assert_eq!(r.url.as_deref(), Some("https://www.youtube.com/watch?v=VID123"));
        assert!(store.lock().unwrap().0 == bytes(&data), "{have:?}");
    }
}

#[test]
fn dropbox_sends_big_files_in_parts() {
    let data = big((40 << 20) + 5);
    let hash = hex::encode(data.dropbox_hash().unwrap());
    let store = Arc::new(Mutex::new((Vec::<u8>::new(), 0)));
    let kept = store.clone();
    let size = data.len().unwrap();
    let (base, _rx) = serve(5, move |r| {
        let mut s = kept.lock().unwrap();
        let arg: serde_json::Value = serde_json::from_str(r.header("dropbox-api-arg").unwrap_or("null")).unwrap();
        if r.path.ends_with("/start") {
            s.0 = r.body.clone();
            return Reply::ok(r#"{"session_id":"S"}"#);
        }
        if !r.path.contains("/upload_session/") {
            return Reply::ok(r#"{"url":"https://www.dropbox.com/scl/fi/k/big.mp4?dl=0"}"#);
        }
        assert_eq!(arg["cursor"]["session_id"], "S");
        if arg["cursor"]["offset"].as_u64() != Some(s.0.len() as u64) {
            return status(409, &[], &format!(r#"{{"error":{{".tag":"incorrect_offset","correct_offset":{}}}}}"#, s.0.len()));
        }
        s.0.extend_from_slice(&r.body);
        s.1 += 1;
        if s.1 == 1 {
            // It has the part; the answer got lost.
            return status(500, &[], "oops");
        }
        assert!(r.path.ends_with("/finish") && arg["commit"]["path"].as_str().is_some_and(|p| p.ends_with("big.mp4")), "{arg}");
        Reply::ok(&format!(r#"{{"size":{size},"content_hash":"{hash}","path_display":"/big.mp4","id":"id:1"}}"#))
    });
    let mut env = env_with(&base, &[], &[("dropbox.client_id", "c"), ("dropbox.access_token", "TOK")]);
    env.settings.retries = 2;
    run("dropbox", &env, &data).unwrap();
    assert!(store.lock().unwrap().0 == bytes(&data));
}

#[test]
fn a_damaged_copy_is_an_error() {
    use base64::Engine;
    use md5::Digest;
    let good = md5::Md5::digest(b"PNGDATA").to_vec();
    let bad = md5::Md5::digest(b"PNGDATE").to_vec();
    for (hash, ok) in [(good, true), (bad, false)] {
        let b64 = base64::engine::general_purpose::STANDARD.encode(&hash);
        let (base, _rx) = serve(1, move |_| Reply::ok(&format!(r#"{{"name":"shot.png","size":"7","md5Hash":"{b64}"}}"#)));
        let r = run("gcs", &env_with(&base, &[("bucket", "pics")], &[("gcs.client_id", "c"), ("gcs.access_token", "TOK")]), &png());
        assert_eq!(r.is_ok(), ok, "{r:?}");
        if let Err(e) = r {
            assert!(crate::is_retryable(&e) && format!("{e:#}").contains("damaged"), "{e:#}");
        }
    }
}

#[test]
fn webdav_checks_the_stored_size() {
    for (size, ok) in [("7", true), ("3", false)] {
        let (base, _rx) = serve(2, move |r| match r.method.as_str() {
            "PUT" => status(201, &[], ""),
            _ => status(207, &[], &format!(r#"<d:multistatus xmlns:d="DAV:"><d:response><d:href>/shot.png</d:href><d:propstat><d:prop><d:getcontentlength>{size}</d:getcontentlength></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response></d:multistatus>"#)),
        });
        let r = run("webdav", &env_with(&base, &[("url", &base), ("username", "bob"), ("path", "")], &[("webdav.password", "pw")]), &png());
        assert_eq!(r.is_ok(), ok, "{r:?}");
    }
}

/// A refusal is final; a busy server is asked again.
#[test]
fn only_passing_failures_are_tried_again() {
    let slow = "<Error><Code>RequestTimeout</Code></Error>";
    for (code, body, again) in [(403, "no", false), (507, "full", true), (503, "busy", true), (400, slow, true), (400, "bad", false)] {
        let (base, _rx) = serve(1, move |_| status(code, &[], body));
        let mut env = env_with(&base, &[("bucket", "pics"), ("region", "eu-west-1")], &[("s3.access_key", "A"), ("s3.secret_key", "S")]);
        env.options.insert("endpoint".into(), base.clone().into());
        env.options.insert("path_style".into(), true.into());
        let e = run("s3", &env, &png()).unwrap_err();
        assert_eq!(crate::is_retryable(&e), again, "{code} {body}: {e:#}");
    }
}
