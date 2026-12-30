//! Each provider's requests, answers and errors against a server on this computer.

use captare_core::ai_providers::*;

use super::*;
use crate::mock::{insecure_settings, serve, Received, Reply};

fn png() -> Vec<u8> {
    let mut out = Vec::new();
    image::DynamicImage::ImageRgb8(image::RgbImage::new(4, 4)).write_to(&mut Cursor::new(&mut out), image::ImageFormat::Png).unwrap();
    out
}

fn key(k: &str) -> Credentials {
    Credentials { api_key: k.into(), ..Default::default() }
}

fn settings(provider: &str, base: &str, model: &str) -> AiSettings {
    AiSettings { provider: provider.into(), base_url: base.into(), model: model.into(), ..Default::default() }
}

fn body(r: &Received) -> Value {
    serde_json::from_slice(&r.body).unwrap()
}

/// Ask `provider` once, get `reply`, and return the answer and the request.
fn ask(provider: &str, path: &str, model: &str, reply: &str) -> (Result<String>, Received) {
    let reply = reply.to_string();
    let (base, rx) = serve(1, move |_| Reply::ok(&reply));
    let out = describe_image(&settings(provider, &format!("{base}{path}"), model), &key("k-1"), &insecure_settings(), &png(), "What?");
    (out, rx.recv().unwrap())
}

const CHAT: &str = r#"{"choices":[{"message":{"content":"Hi"},"finish_reason":"stop"}]}"#;
const RESPONSES: &str = r#"{"status":"completed","output":[{"type":"reasoning","summary":[]},{"type":"message","content":[{"type":"output_text","text":"Hi"}]}],"usage":{"input_tokens":5,"output_tokens":2}}"#;

#[test]
fn openai_and_xai_use_the_responses_api() {
    for p in [OPENAI, XAI] {
        let (out, r) = ask(p, "/v1", "m", RESPONSES);
        assert_eq!(out.unwrap(), "Hi", "{p}");
        assert_eq!((r.path.as_str(), r.header("authorization")), ("/v1/responses", Some("Bearer k-1")));
        let v = body(&r);
        assert_eq!((&v["model"], &v["max_output_tokens"], &v["store"]), (&json!("m"), &json!(8800), &json!(false)));
        let c = &v["input"][0]["content"];
        assert_eq!((&c[0]["type"], &c[0]["text"], &c[1]["type"]), (&json!("input_text"), &json!("What?"), &json!("input_image")));
        assert!(c[1]["image_url"].as_str().unwrap().starts_with("data:image/png;base64,iVBOR"));
    }
}

#[test]
fn nvidia_meta_mistral_deepseek_and_local_servers_use_chat_completions() {
    // Provider, name and value of its limit.
    for (p, field, max) in [(NVIDIA, "max_tokens", 800), (META, "max_completion_tokens", 8800), (MISTRAL, "max_tokens", 800), (DEEPSEEK, "max_tokens", 8800), (OLLAMA, "max_tokens", 800), (LM_STUDIO, "max_tokens", 800)] {
        let (out, r) = ask(p, "/v1", "m", CHAT);
        assert_eq!(out.unwrap(), "Hi", "{p}");
        assert_eq!((r.path.as_str(), r.header("authorization")), ("/v1/chat/completions", Some("Bearer k-1")));
        let v = body(&r);
        assert_eq!(v[field], max, "{p}");
        assert!(v["messages"][0]["content"][1]["image_url"]["url"].as_str().unwrap().starts_with("data:image/png;base64,iVBOR"));
    }
}

#[test]
fn google_uses_generate_content() {
    // Thoughts are not part of the answer.
    let reply = r#"{"candidates":[{"content":{"parts":[{"text":"hm","thought":true},{"text":"Hi "},{"text":"there"}]},"finishReason":"STOP"}]}"#;
    let (out, r) = ask(GOOGLE, "", "gemini-x", reply);
    assert_eq!(out.unwrap(), "Hi there");
    assert_eq!((r.path.as_str(), r.header("x-goog-api-key")), ("/v1beta/models/gemini-x:generateContent", Some("k-1")));
    assert!(r.header("authorization").is_none());
    let v = body(&r);
    assert_eq!(v["generationConfig"]["maxOutputTokens"], 8800);
    let parts = &v["contents"][0]["parts"];
    assert_eq!((&parts[0]["text"], &parts[1]["inlineData"]["mimeType"]), (&json!("What?"), &json!("image/png")));
    let (out, _) = ask(GOOGLE, "", "gemini-x", r#"{"promptFeedback":{"blockReason":"SAFETY"}}"#);
    assert!(out.unwrap_err().to_string().contains("declined"));
}

#[test]
fn microsoft_finds_the_right_interface() {
    // The address in any form the portal shows it.
    for path in ["", "/", "/openai/v1/", "/openai/deployments/x", "/api/projects/p"] {
        let (out, r) = ask(MICROSOFT, path, "my-gpt", CHAT);
        assert_eq!(out.unwrap(), "Hi");
        assert_eq!((r.path.as_str(), r.header("api-key"), r.header("authorization")), ("/openai/v1/chat/completions", Some("k-1"), None), "{path}");
        assert_eq!(body(&r)["max_completion_tokens"], 800);
    }
    let (out, r) = ask(MICROSOFT, "/openai/v1", "claude-opus-5-6", r#"{"content":[{"type":"text","text":"Hi"}]}"#);
    assert_eq!(out.unwrap(), "Hi");
    assert_eq!((r.path.as_str(), r.header("x-api-key")), ("/anthropic/v1/messages", Some("k-1")));
    // A model that only has the Responses API.
    let (base, rx) = serve(2, |r| {
        if r.path.ends_with("/responses") { Reply::ok(RESPONSES) } else { Reply { status: 400, headers: vec![], body: r#"{"error":{"message":"The requested operation is unsupported."}}"#.into() } }
    });
    assert_eq!(describe_image(&settings(MICROSOFT, &base, "pro"), &key("k"), &insecure_settings(), &png(), "").unwrap(), "Hi");
    assert_eq!(rx.iter().map(|r| r.path).collect::<Vec<_>>(), ["/openai/v1/chat/completions", "/openai/v1/responses"]);
    // Claude has its own address.
    let s = settings(MICROSOFT, "https://me.openai.azure.com/", "claude-x");
    let k = key("k");
    let c = Client::new(&s, &k, &insecure_settings()).unwrap();
    assert_eq!((c.anthropic_base().as_str(), c.openai_base().as_str()), ("https://me.services.ai.azure.com/anthropic", "https://me.openai.azure.com/openai/v1"));
    // Without an address nothing is sent.
    assert!(describe_image(&settings(MICROSOFT, "", "m"), &k, &insecure_settings(), &png(), "").unwrap_err().to_string().contains("no address"));
}

const CONVERSE: &str = r#"{"output":{"message":{"content":[{"reasoningContent":{"reasoningText":{"text":"hm"}}},{"text":"Hi"}]}},"stopReason":"end_turn","usage":{"inputTokens":3,"outputTokens":1}}"#;

#[test]
fn amazon_with_an_api_key() {
    let (out, r) = ask(AWS, "", "global.amazon.nova-2-lite-v1:0", CONVERSE);
    assert_eq!(out.unwrap(), "Hi");
    assert_eq!((r.path.as_str(), r.header("authorization")), ("/model/global.amazon.nova-2-lite-v1%3A0/converse", Some("Bearer k-1")));
    let v = body(&r);
    assert_eq!(v["inferenceConfig"]["maxTokens"], 8800);
    let c = &v["messages"][0]["content"];
    assert_eq!((&c[0]["image"]["format"], &c[1]["text"]), (&json!("png"), &json!("What?")));
    assert!(c[0]["image"]["source"]["bytes"].as_str().unwrap().starts_with("iVBOR"));
}

#[test]
fn amazon_with_an_access_key() {
    let (base, rx) = serve(1, |_| Reply::ok(CONVERSE));
    let s = AiSettings { aws_access_key: true, aws_region: "eu-west-1".into(), ..settings(AWS, &base, "amazon.nova-lite-v1:0") };
    let keys = Credentials { access_key: "AK".into(), secret_key: "SK".into(), session_token: "ST".into(), ..Default::default() };
    assert_eq!(describe_image(&s, &keys, &insecure_settings(), &png(), "").unwrap(), "Hi");
    let r = rx.recv().unwrap();
    // The server's side of the signature, from what arrived.
    let date = r.header("x-amz-date").unwrap();
    let now = chrono::NaiveDateTime::parse_from_str(date, "%Y%m%dT%H%M%SZ").unwrap().and_utc();
    let creds = sigv4::Credentials { access_key: "AK", secret_key: "SK", region: "eu-west-1", service: "bedrock" };
    let headers = [("host", r.header("host").unwrap()), ("x-amz-date", date), ("x-amz-security-token", "ST")];
    let expected = sigv4::authorization(&creds, "POST", "/model/amazon.nova-lite-v1%253A0/converse", &[], &headers, &sigv4::sha256_hex(&r.body), now);
    assert_eq!(r.header("authorization"), Some(expected.as_str()));
    assert_eq!(r.header("x-amz-security-token"), Some("ST"));
    assert_eq!(body(&r)["inferenceConfig"]["maxTokens"], 800);
    // Half of the key, or an odd region: nothing is sent.
    assert!(describe_image(&s, &key("unused"), &insecure_settings(), &png(), "").unwrap_err().to_string().contains("no access key"));
    let s = AiSettings { aws_region: "x.evil.example/".into(), base_url: String::new(), ..s };
    assert!(describe_image(&s, &keys, &insecure_settings(), &png(), "").unwrap_err().to_string().contains("not an AWS region"));
}

#[test]
fn the_real_addresses_are_https_and_right() {
    let url = |p: &str| {
        let s = settings(p, "", "m");
        let k = key("k");
        let c = Client::new(&s, &k, &UploadSettings::default()).unwrap();
        let img = Image { mime: "image/png", base64: String::new() };
        c.question(s.format(), "m", "", &img, Limit { tokens: 1, completion: false }).unwrap().url
    };
    assert_eq!(url(OPENAI), "https://api.openai.com/v1/responses");
    assert_eq!(url(AiSettings::ANTHROPIC), "https://api.anthropic.com/v1/messages");
    assert_eq!(url(GOOGLE), "https://generativelanguage.googleapis.com/v1beta/models/m:generateContent");
    assert_eq!(url(NVIDIA), "https://integrate.api.nvidia.com/v1/chat/completions");
    assert_eq!(url(META), "https://api.meta.ai/v1/chat/completions");
    assert_eq!(url(AWS), "https://bedrock-runtime.us-east-1.amazonaws.com/model/m/converse");
    assert_eq!(url(XAI), "https://api.grok.com/v1/responses");
    assert_eq!(url(MISTRAL), "https://api.mistral.ai/v1/chat/completions");
    assert_eq!(url(DEEPSEEK), "https://api.deepseek.com/chat/completions");
}

#[test]
fn errors_say_what_to_do() {
    let fail = |provider: &str, status: u16, said: &str| {
        let said = said.to_string();
        // Microsoft is asked a second way.
        let (base, _rx) = serve(2, move |_| Reply { status, headers: vec![], body: said.clone() });
        let e = describe_image(&settings(provider, &base, "m-1"), &key("sk-secret"), &insecure_settings(), &png(), "").unwrap_err().to_string();
        assert!(!e.contains("sk-secret"), "{e}");
        e
    };
    let all: Vec<&str> = PROVIDERS.iter().map(|p| p.id).collect();
    for p in &all {
        let name = find(p).unwrap().name;
        let e = fail(p, 401, r#"{"error":{"message":"Bad key"}}"#);
        assert!(e.contains(&format!("{name} does not accept the API key")) && e.contains("Bad key"), "{e}");
        let e = fail(p, 404, r#"{"error":{"message":"The model `m-1` does not exist"}}"#);
        assert!(e.contains(&format!("{name} does not have the model \"m-1\"")), "{e}");
        let e = fail(p, 429, r#"{"error":{"message":"Slow down"}}"#);
        assert!(e.contains("too many requests"), "{e}");
        assert!(fail(p, 503, "<html>").contains("try again later"));
    }
    // The ones that say it in their own way.
    assert!(fail(GOOGLE, 400, r#"{"error":{"code":400,"message":"API key not valid. Please pass a valid API key.","status":"INVALID_ARGUMENT"}}"#).contains("does not accept the API key"));
    assert!(fail(AWS, 400, r#"{"message":"The provided model identifier is invalid."}"#).contains("does not have the model"));
    assert!(fail(DEEPSEEK, 402, r#"{"error":{"message":"Insufficient Balance"}}"#).contains("no credit"));
    assert!(fail(OPENAI, 429, r#"{"error":{"message":"You exceeded your current quota, please check your plan"}}"#).contains("quota"));
    assert!(fail(XAI, 400, r#"{"code":"x","error":"Image input is not supported by this model"}"#).contains("can't read pictures"));
    assert!(fail(NVIDIA, 403, r#"{"detail":"Forbidden"}"#).contains("does not allow this key"));
    assert!(fail(MICROSOFT, 404, r#"{"error":{"code":"DeploymentNotFound","message":"The API deployment for this resource does not exist."}}"#).contains("does not have the model"));
}

#[test]
fn the_name_of_the_limit_is_switched_when_the_model_wants_the_other() {
    let (base, rx) = serve(2, |r| {
        let v: Value = serde_json::from_slice(&r.body).unwrap();
        if v["max_tokens"].is_null() {
            Reply::ok(CHAT)
        } else {
            Reply { status: 400, headers: vec![], body: r#"{"error":{"message":"Unsupported parameter: 'max_tokens' is not supported with this model. Use 'max_completion_tokens' instead."}}"#.into() }
        }
    });
    assert_eq!(describe_image(&settings(AiSettings::OPENAI, &base, "m"), &key("k"), &insecure_settings(), &png(), "").unwrap(), "Hi");
    let last = rx.iter().last().unwrap();
    assert_eq!((&body(&last)["max_completion_tokens"], &body(&last)["max_tokens"]), (&json!(800), &Value::Null));
}

#[test]
fn a_model_that_only_thought_gets_more_tokens_once() {
    const EMPTY: &str = r#"{"choices":[{"message":{"content":""},"finish_reason":"length"}]}"#;
    let (base, rx) = serve(2, |r| Reply::ok(if String::from_utf8_lossy(&r.body).contains(":8800") { CHAT } else { EMPTY }));
    assert_eq!(describe_image(&settings(AiSettings::OPENAI, &base, "m"), &key("k"), &insecure_settings(), &png(), "").unwrap(), "Hi");
    assert_eq!(rx.iter().count(), 2);
    let (base, rx) = serve(2, |_| Reply::ok(EMPTY));
    assert!(describe_image(&settings(OLLAMA, &base, "m"), &key(""), &insecure_settings(), &png(), "").unwrap_err().to_string().contains("for thinking"));
    assert_eq!(rx.iter().count(), 2);
    // A refusal is said as one.
    let (out, _) = ask(AiSettings::ANTHROPIC, "", "m", r#"{"content":[],"stop_reason":"refusal"}"#);
    assert!(out.unwrap_err().to_string().contains("Anthropic declined"));
    let (out, _) = ask(OPENAI, "", "m", r#"{"status":"completed","output":[{"type":"message","content":[{"type":"refusal","refusal":"No faces."}]}]}"#);
    assert!(out.unwrap_err().to_string().contains("No faces."));
}

#[test]
fn local_and_custom_servers_need_no_key() {
    for p in [OLLAMA, LM_STUDIO, AiSettings::OPENAI] {
        let (base, rx) = serve(1, |_| Reply::ok(CHAT));
        assert_eq!(describe_image(&settings(p, &base, "m"), &key(""), &insecure_settings(), &png(), "").unwrap(), "Hi", "{p}");
        assert!(rx.recv().unwrap().header("authorization").is_none());
    }
    let (base, rx) = serve(1, |_| Reply::ok(r#"{"content":[{"type":"text","text":"Hi"}]}"#));
    let mut s = settings("custom-1", &base, "m");
    s.custom.push(CustomProvider { id: "custom-1".into(), name: "Mine".into(), anthropic: true });
    assert_eq!(describe_image(&s, &key(""), &insecure_settings(), &png(), "").unwrap(), "Hi");
    let r = rx.recv().unwrap();
    assert_eq!((r.path.as_str(), r.header("x-api-key")), ("/v1/messages", None));
    // Those on the internet do, and one of the user's own must be https there.
    for p in PROVIDERS.iter().filter(|p| !p.local) {
        assert!(describe_image(&settings(p.id, p.base_url, "m"), &key(" "), &insecure_settings(), &png(), "").is_err(), "{}", p.id);
    }
    s.base_url = "http://ai.example.com/v1".into();
    assert!(describe_image(&s, &key("k"), &insecure_settings(), &png(), "").unwrap_err().to_string().contains("insecure"));
    // Nothing listens there.
    let e = describe_image(&settings(OLLAMA, "http://127.0.0.1:9/v1", "m"), &key(""), &insecure_settings(), &png(), "").unwrap_err().to_string();
    assert!(e.contains("Ollama") && e.contains("running"), "{e}");
    // No model: said before anything is sent.
    assert!(describe_image(&settings(OLLAMA, "", ""), &key(""), &insecure_settings(), &png(), "").unwrap_err().to_string().contains("no model"));
}

#[test]
fn names_in_the_local_network() {
    let at = |ips: &[&str]| {
        let ips: Vec<std::net::IpAddr> = ips.iter().map(|i| i.parse().unwrap()).collect();
        move |_: &str, _: u16| ips.clone()
    };
    assert_eq!(local_address("http://my-server:11434/v1", at(&["fe80::1", "192.168.1.9"])), ("http://192.168.1.9:11434/v1".into(), Some("my-server:11434".into())));
    assert_eq!(local_address("http://nas.local", at(&["10.0.0.2"])), ("http://10.0.0.2".into(), Some("nas.local".into())));
    // Left as they are (and refused later, being http): names that lead to the internet, in
    // part too, and names that aren't local ones.
    for (base, ips) in [("http://my-server/v1", vec!["8.8.8.8"]), ("http://my-server/v1", vec!["10.0.0.2", "8.8.8.8"]), ("http://my-server/v1", vec![]), ("http://ai.example.com/v1", vec!["10.0.0.2"]), ("https://my-server/v1", vec!["10.0.0.2"])] {
        assert_eq!(local_address(base, at(&ips)), (base.to_string(), None));
    }
    // The name still arrives at the server.
    let (base, rx) = serve(1, |_| Reply::ok(CHAT));
    let s = settings(OLLAMA, &base, "m");
    let k = key("");
    let mut c = Client::new(&s, &k, &insecure_settings()).unwrap();
    c.host = Some("my-server:11434".into());
    c.send(Request::get(format!("{base}/x"))).unwrap();
    let r = rx.recv().unwrap();
    assert_eq!(r.headers.iter().filter(|(k, _)| k.eq_ignore_ascii_case("host")).map(|(_, v)| v.as_str()).collect::<Vec<_>>(), ["my-server:11434"]);
}

#[test]
fn saved_credentials() {
    let mut secrets = Secrets::default();
    secrets.set("ai.api_key", "old");
    secrets.set("ai.aws.api_key", "bedrock");
    secrets.set("ai.aws.access_key", "AK");
    let s = AiSettings::default();
    assert_eq!(Credentials::saved(&s, &secrets).api_key, "old");
    let mut s = settings(AWS, "", "m");
    let k = Credentials::saved(&s, &secrets);
    assert!(k.complete(&s) && k.api_key == "bedrock" && k.access_key.is_empty());
    s.aws_access_key = true;
    let k = Credentials::saved(&s, &secrets);
    assert!(!k.complete(&s) && k.api_key.is_empty());
    secrets.set("ai.aws.secret_key", "SK");
    assert!(Credentials::saved(&s, &secrets).complete(&s));
}
