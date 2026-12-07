//! Opt-in AI image analysis ("Analyze image"): send one image plus a prompt to a
//! user-configured OpenAI-compatible or Anthropic endpoint and return the text reply.
//!
//! Nothing is sent unless the caller passes an API key. Requests go through the hardened
//! HTTP layer (HTTPS only unless insecure HTTP is explicitly allowed, validated redirects,
//! capped responses). Blocking: call from a background thread.

use std::io::Cursor;
use std::sync::atomic::AtomicBool;

use anyhow::{anyhow, bail, Context, Result};
use base64::Engine;
use captare_core::config::{AiSettings, UploadSettings};

use crate::http::{snippet, Http, Monitor, Request};

/// Longest image side sent to the provider.
pub const MAX_SIDE: u32 = 1568;
/// Encoded image size limit.
pub const MAX_BYTES: usize = 4 * 1024 * 1024;

/// An encoded image ready to send.
#[derive(Debug, Clone)]
pub struct Prepared {
    pub mime: &'static str,
    pub data: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

/// Downscale to at most [`MAX_SIDE`] px and re-encode (PNG, or JPEG when the PNG would
/// exceed [`MAX_BYTES`]).
pub fn prepare_image(png: &[u8]) -> Result<Prepared> {
    let mut reader = image::ImageReader::new(std::io::Cursor::new(png)).with_guessed_format().context("cannot decode image")?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(32_768);
    limits.max_image_height = Some(32_768);
    limits.max_alloc = Some(1 << 30);
    reader.limits(limits);
    let img = reader.decode().context("cannot decode image")?;
    let (w, h) = (img.width(), img.height());
    if w == 0 || h == 0 {
        bail!("empty image");
    }
    let resized = w.max(h) > MAX_SIDE;
    let img = if resized { img.resize(MAX_SIDE, MAX_SIDE, image::imageops::FilterType::Triangle) } else { img };
    if resized {
        log::debug!("image scaled from {w}x{h} to {}x{} for the provider", img.width(), img.height());
    }
    let is_png = png.starts_with(b"\x89PNG\r\n\x1a\n");
    if !resized && is_png && png.len() <= MAX_BYTES {
        return Ok(Prepared { mime: "image/png", data: png.to_vec(), width: w, height: h });
    }
    let (width, height) = (img.width(), img.height());
    let mut out = Vec::new();
    img.write_to(&mut Cursor::new(&mut out), image::ImageFormat::Png).context("encoding PNG")?;
    if out.len() <= MAX_BYTES {
        return Ok(Prepared { mime: "image/png", data: out, width, height });
    }
    let rgb = image::DynamicImage::ImageRgb8(img.to_rgb8());
    for q in [90u8, 80, 70, 55, 40] {
        let mut jpg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpg, q).encode_image(&rgb).context("encoding JPEG")?;
        log::debug!("the PNG is too large to send ({} bytes), JPEG quality {q}: {} bytes", out.len(), jpg.len());
        if jpg.len() <= MAX_BYTES {
            return Ok(Prepared { mime: "image/jpeg", data: jpg, width, height });
        }
    }
    bail!("image is too large to send even after compression")
}

/// Describe `png` with the configured provider. `prompt` falls back to the configured /
/// default prompt when empty.
pub fn describe_image(settings: &AiSettings, api_key: &str, http_settings: &UploadSettings, png: &[u8], prompt: &str) -> Result<String> {
    let key = api_key.trim();
    if key.is_empty() {
        bail!("no API key configured for image analysis");
    }
    let prompt = [prompt, settings.prompt.as_str(), AiSettings::DEFAULT_PROMPT].into_iter().find(|p| !p.trim().is_empty()).unwrap_or_default();
    let model = if settings.model.trim().is_empty() { AiSettings::default_model(&settings.provider) } else { settings.model.trim() };
    let base = if settings.base_url.trim().is_empty() { AiSettings::default_base_url(&settings.provider) } else { settings.base_url.trim() };
    let base = base.trim_end_matches('/');
    let max_tokens = settings.max_tokens.clamp(1, 32_000);
    let img = prepare_image(png)?;
    captare_core::logs::hide_values([key]);
    let start = std::time::Instant::now();
    log::info!(
        "asking {} ({}) with model {model}: {}x{} {} of {} bytes, prompt of {} characters, at most {max_tokens} tokens",
        settings.provider,
        crate::http::redact_url(base),
        img.width,
        img.height,
        img.mime,
        img.data.len(),
        prompt.chars().count()
    );
    let b64 = base64::engine::general_purpose::STANDARD.encode(&img.data);

    let (req, anthropic) = if settings.is_anthropic() {
        let base = base.strip_suffix("/v1").unwrap_or(base);
        let body = serde_json::json!({
            "model": model,
            "max_tokens": max_tokens,
            "messages": [{
                "role": "user",
                "content": [
                    {"type": "image", "source": {"type": "base64", "media_type": img.mime, "data": b64}},
                    {"type": "text", "text": prompt},
                ],
            }],
        });
        let req = Request::post(format!("{base}/v1/messages"))
            .header("x-api-key", key)
            .header("anthropic-version", "2023-06-01")
            .header("Accept", "application/json")
            .json(&body);
        (req, true)
    } else {
        let body = serde_json::json!({
            "model": model,
            "max_tokens": max_tokens,
            "messages": [{
                "role": "user",
                "content": [
                    {"type": "text", "text": prompt},
                    {"type": "image_url", "image_url": {"url": format!("data:{};base64,{b64}", img.mime)}},
                ],
            }],
        });
        let req = Request::post(format!("{base}/chat/completions"))
            .header("Authorization", format!("Bearer {key}"))
            .header("Accept", "application/json")
            .json(&body);
        (req, false)
    };

    // The API key goes with every request: never over plain http to the internet, even
    // with "Allow insecure HTTP" on (a local server such as Ollama still works).
    let http = Http::new(&UploadSettings { allow_insecure_http: false, ..http_settings.clone() })?;
    let cancel = AtomicBool::new(false);
    let noop = |_: u64, _: u64| {};
    let resp = http.send(req, &Monitor { progress: &noop, cancel: &cancel })?;
    let v: serde_json::Value = serde_json::from_str(&resp.body).unwrap_or_else(|e| {
        log::debug!("the answer is not JSON: {e}");
        serde_json::Value::Null
    });
    if !resp.is_success() {
        let msg = v.pointer("/error/message").and_then(|m| m.as_str()).map(str::to_string).unwrap_or_else(|| snippet(&resp.body));
        bail!("the AI provider returned HTTP {}: {msg}", resp.status);
    }
    if v.is_null() {
        bail!("invalid JSON response: {}", snippet(&resp.body));
    }
    let text = if anthropic { parse_anthropic(&v) } else { parse_openai(&v) };
    let text = text.map(|t| t.trim().to_string()).filter(|t| !t.is_empty());
    let why = v["stop_reason"].as_str().or_else(|| v.pointer("/choices/0/finish_reason")?.as_str()).unwrap_or("unknown");
    let used = |a: &str, b: &str| v["usage"][a].as_u64().or_else(|| v["usage"][b].as_u64()).map_or("?".to_string(), |n| n.to_string());
    log::info!(
        "answer of {} characters in {} ms (ended by {why}; tokens: {} in, {} out)",
        text.as_deref().map_or(0, |t| t.chars().count()),
        start.elapsed().as_millis(),
        used("input_tokens", "prompt_tokens"),
        used("output_tokens", "completion_tokens")
    );
    text.ok_or_else(|| anyhow!("the AI provider returned no text: {}", snippet(&resp.body)))
}

fn parse_anthropic(v: &serde_json::Value) -> Option<String> {
    let parts: Vec<&str> = v["content"]
        .as_array()?
        .iter()
        .filter(|c| c["type"].as_str() == Some("text"))
        .filter_map(|c| c["text"].as_str())
        .collect();
    Some(parts.join("\n"))
}

fn parse_openai(v: &serde_json::Value) -> Option<String> {
    let content = &v.pointer("/choices/0/message")?["content"];
    match content {
        serde_json::Value::String(s) => Some(s.clone()),
        serde_json::Value::Array(parts) => Some(parts.iter().filter_map(|p| p["text"].as_str()).collect::<Vec<_>>().join("\n")),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mock::{insecure_settings, serve, Reply};

    fn png(w: u32, h: u32) -> Vec<u8> {
        let img = image::RgbaImage::from_fn(w, h, |x, y| image::Rgba([(x % 256) as u8, (y % 256) as u8, 128, 255]));
        let mut out = Vec::new();
        image::DynamicImage::ImageRgba8(img).write_to(&mut Cursor::new(&mut out), image::ImageFormat::Png).unwrap();
        out
    }

    #[test]
    fn small_images_pass_through_and_large_ones_shrink() {
        let small = png(20, 10);
        let p = prepare_image(&small).unwrap();
        assert_eq!((p.mime, p.data.len()), ("image/png", small.len()));
        let p = prepare_image(&png(3000, 1000)).unwrap();
        assert_eq!((p.width, p.height), (1568, 523));
        assert!(p.data.len() <= MAX_BYTES);
    }

    #[test]
    fn openai_request_shape() {
        let (base, rx) = serve(1, |_| Reply::ok(r#"{"choices":[{"message":{"role":"assistant","content":"A red square."}}]}"#));
        let s = AiSettings { base_url: format!("{base}/v1/"), model: "m1".into(), max_tokens: 50, ..Default::default() };
        let out = describe_image(&s, "sk-test", &insecure_settings(), &png(4, 4), "What is it?").unwrap();
        assert_eq!(out, "A red square.");
        let r = rx.recv().unwrap();
        assert_eq!(r.method, "POST");
        assert_eq!(r.path, "/v1/chat/completions");
        assert_eq!(r.header("authorization"), Some("Bearer sk-test"));
        let v: serde_json::Value = serde_json::from_slice(&r.body).unwrap();
        assert_eq!(v["model"], "m1");
        assert_eq!(v["max_tokens"], 50);
        let content = &v["messages"][0]["content"];
        assert_eq!(content[0]["text"], "What is it?");
        assert_eq!(content[1]["type"], "image_url");
        assert!(content[1]["image_url"]["url"].as_str().unwrap().starts_with("data:image/png;base64,iVBOR"));
    }

    #[test]
    fn anthropic_request_shape() {
        let (base, rx) = serve(1, |_| Reply::ok(r#"{"content":[{"type":"text","text":"Line 1"},{"type":"text","text":"Line 2"}],"stop_reason":"end_turn"}"#));
        let s = AiSettings { provider: AiSettings::ANTHROPIC.into(), base_url: base.clone(), model: "claude-x".into(), ..Default::default() };
        let out = describe_image(&s, "key-1", &insecure_settings(), &png(4, 4), "").unwrap();
        assert_eq!(out, "Line 1\nLine 2");
        let r = rx.recv().unwrap();
        assert_eq!(r.path, "/v1/messages");
        assert_eq!(r.header("x-api-key"), Some("key-1"));
        assert_eq!(r.header("anthropic-version"), Some("2023-06-01"));
        assert!(r.header("authorization").is_none());
        let v: serde_json::Value = serde_json::from_slice(&r.body).unwrap();
        assert_eq!(v["max_tokens"], 800);
        let content = &v["messages"][0]["content"];
        assert_eq!(content[0]["type"], "image");
        assert_eq!(content[0]["source"]["type"], "base64");
        assert_eq!(content[0]["source"]["media_type"], "image/png");
        assert_eq!(content[1]["text"], AiSettings::DEFAULT_PROMPT);
    }

    #[test]
    fn errors_and_safety() {
        let (base, _rx) = serve(1, |_| Reply { status: 401, headers: vec![], body: r#"{"error":{"message":"invalid x-api-key"}}"#.into() });
        let s = AiSettings { provider: AiSettings::ANTHROPIC.into(), base_url: base, ..Default::default() };
        let e = describe_image(&s, "bad", &insecure_settings(), &png(2, 2), "").unwrap_err();
        assert!(format!("{e:#}").contains("invalid x-api-key"));
        // No key → nothing sent; plain http refused by default.
        assert!(describe_image(&AiSettings::default(), " ", &insecure_settings(), &png(2, 2), "").is_err());
        let s = AiSettings { base_url: "http://example.invalid/v1".into(), ..Default::default() };
        let e = describe_image(&s, "k", &UploadSettings::default(), &png(2, 2), "").unwrap_err();
        assert!(format!("{e:#}").contains("insecure"));
    }
}
