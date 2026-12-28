use captare_core::ai_providers::*;

use super::*;
use crate::mock::{insecure_settings, serve, Received, Reply};

fn settings(provider: &str, base: &str) -> AiSettings {
    AiSettings { provider: provider.into(), base_url: base.into(), ..Default::default() }
}

fn key() -> Credentials {
    Credentials { api_key: "k-1".into(), ..Default::default() }
}

/// The ids `provider` lists when its server answers with `answer(path)`, and the requests.
fn listed(provider: &str, path: &str, requests: usize, answer: impl Fn(&Received) -> Option<&'static str> + Send + 'static) -> (Vec<String>, Vec<Received>) {
    let (base, rx) = serve(requests, move |r| answer(r).map_or(Reply { status: 404, headers: vec![], body: "{}".into() }, Reply::ok));
    let found = list(&settings(provider, &format!("{base}{path}")), &key(), &insecure_settings()).unwrap();
    (found.into_iter().map(|m| m.id).collect(), rx.iter().collect())
}

#[test]
fn every_provider_has_a_model_to_start_with() {
    for p in PROVIDERS.iter().filter(|p| !p.local && p.id != AiSettings::OPENAI) {
        let models = built_in(p.id);
        assert!(models.contains(&p.model), "{}: {}", p.id, p.model);
        let mut unique = models.to_vec();
        unique.sort();
        unique.dedup();
        assert_eq!(unique.len(), models.len(), "{} has a model twice", p.id);
    }
}

#[test]
fn openai_leaves_out_what_does_not_read_pictures() {
    let (ids, r) = listed(OPENAI, "/v1", 1, |_| {
        Some(r#"{"data":[{"id":"gpt-7-new"},{"id":"gpt-5.5"},{"id":"gpt-5.5-2026-04-24"},{"id":"gpt-6-luna"},{"id":"gpt-oss-120b"},{"id":"gpt-3.5-turbo"},{"id":"gpt-image-2"},{"id":"gpt-realtime-2"},{"id":"gpt-4o-transcribe"},{"id":"gpt-4o"},{"id":"text-embedding-3-large"},{"id":"whisper-1"},{"id":"chat-latest"}]}"#)
    });
    assert_eq!(ids, ["gpt-7-new", "gpt-5.5", "gpt-6-luna", "gpt-4o", "chat-latest"]);
    assert_eq!((r[0].path.as_str(), r[0].header("authorization")), ("/v1/models", Some("Bearer k-1")));
}

#[test]
fn anthropic_and_xai_say_it_themselves() {
    let (ids, r) = listed(AiSettings::ANTHROPIC, "", 1, |_| {
        Some(r#"{"data":[{"id":"claude-a","display_name":"Claude A","capabilities":{"image_input":{"supported":true}}},{"id":"claude-b","capabilities":{"image_input":{"supported":false}}},{"id":"claude-c","capabilities":null}]}"#)
    });
    assert_eq!(ids, ["claude-a", "claude-c"]);
    assert_eq!((r[0].path.as_str(), r[0].header("x-api-key"), r[0].header("anthropic-version")), ("/v1/models?limit=1000", Some("k-1"), Some("2023-06-01")));
    let (ids, r) = listed(XAI, "/v1", 1, |_| {
        Some(r#"{"models":[{"id":"grok-a","input_modalities":["text","image"],"output_modalities":["text"]},{"id":"grok-b","input_modalities":["text"],"output_modalities":["text"]}]}"#)
    });
    assert_eq!((ids, r[0].path.as_str()), (vec!["grok-a".to_string()], "/v1/language-models"));
}

#[test]
fn google_meta_mistral_deepseek_and_nvidia() {
    let (ids, r) = listed(GOOGLE, "", 1, |_| {
        Some(r#"{"models":[{"name":"models/gemini-9-pro","displayName":"Gemini 9","supportedGenerationMethods":["generateContent"]},{"name":"models/gemini-9-tts","supportedGenerationMethods":["generateContent"]},{"name":"models/gemini-embedding-2","supportedGenerationMethods":["embedContent"]},{"name":"models/gemini-helium","supportedGenerationMethods":["generateContent"]}]}"#)
    });
    assert_eq!(ids, ["gemini-9-pro", "gemini-helium"]);
    assert_eq!((r[0].path.as_str(), r[0].header("x-goog-api-key")), ("/v1beta/models?pageSize=1000", Some("k-1")));
    let (ids, _) = listed(META, "/v1", 1, |_| Some(r#"{"data":[{"id":"muse-spark-2"},{"id":"muse-image-1"},{"id":"muse-voice-1"},{"id":"sam-4"}]}"#));
    assert_eq!(ids, ["muse-spark-2"]);
    // The documentation shows a bare list too.
    for body in [
        r#"{"data":[{"id":"a","capabilities":{"vision":true,"completion_chat":true}},{"id":"b","capabilities":{"vision":false,"completion_chat":true}},{"id":"ocr","capabilities":{"vision":true,"completion_chat":false}}]}"#,
        r#"[{"id":"a","capabilities":{"vision":true}},{"id":"b","capabilities":{"vision":false}}]"#,
    ] {
        assert_eq!(listed(MISTRAL, "/v1", 1, move |_| Some(body)).0, ["a"]);
    }
    let (ids, r) = listed(DEEPSEEK, "", 1, |_| Some(r#"{"data":[{"id":"deepseek-flash"},{"id":"deepseek-v4-pro"}]}"#));
    assert_eq!((ids, r[0].path.as_str()), (vec!["deepseek-flash".to_string()], "/models"));
    let (ids, _) = listed(NVIDIA, "/v1", 1, |_| Some(r#"{"data":[{"id":"nvidia/new-vl-9b"},{"id":"moonshotai/kimi-k3.1-pro"},{"id":"nvidia/nemotron-3.5-decision-8b"},{"id":"nvidia/embed-vl-1b"}]}"#));
    assert_eq!(ids, ["nvidia/new-vl-9b", "moonshotai/kimi-k3.1-pro"]);
}

#[test]
fn amazon_lists_models_by_the_id_they_are_reached_with() {
    let (ids, r) = listed(AWS, "", 2, |r| {
        Some(if r.path.starts_with("/foundation-models") {
            r#"{"modelSummaries":[
                {"modelId":"amazon.nova-pro-v1:0","providerName":"Amazon","modelName":"Nova Pro","inputModalities":["TEXT","IMAGE"],"outputModalities":["TEXT"],"inferenceTypesSupported":["ON_DEMAND"]},
                {"modelId":"anthropic.claude-x","providerName":"Anthropic","modelName":"Claude X","inputModalities":["TEXT","IMAGE"],"outputModalities":["TEXT"],"inferenceTypesSupported":["INFERENCE_PROFILE"]},
                {"modelId":"meta.llama-y","inputModalities":["TEXT","IMAGE"],"outputModalities":["TEXT"],"inferenceTypesSupported":["INFERENCE_PROFILE"]},
                {"modelId":"z.provisioned","inputModalities":["TEXT","IMAGE"],"outputModalities":["TEXT"],"inferenceTypesSupported":["PROVISIONED"]},
                {"modelId":"amazon.nova-micro-v1:0","inputModalities":["TEXT"],"outputModalities":["TEXT"],"inferenceTypesSupported":["ON_DEMAND"]}]}"#
        } else {
            r#"{"inferenceProfileSummaries":[
                {"inferenceProfileId":"us.anthropic.claude-x","models":[{"modelArn":"arn:aws:bedrock:us-east-1::foundation-model/anthropic.claude-x"},{"modelArn":"arn:aws:bedrock:us-west-2::foundation-model/anthropic.claude-x"}]},
                {"inferenceProfileId":"global.anthropic.claude-x","models":[{"modelArn":"arn:aws:bedrock:::foundation-model/anthropic.claude-x"}]},
                {"inferenceProfileId":"us.meta.llama-y","models":[{"modelArn":"arn:aws:bedrock:us-east-1::foundation-model/meta.llama-y"}]}]}"#
        })
    });
    assert_eq!(ids, ["amazon.nova-pro-v1:0", "global.anthropic.claude-x", "us.meta.llama-y"]);
    assert_eq!(r[0].path, "/foundation-models?byOutputModality=TEXT");
    assert_eq!(r[1].path, "/inference-profiles?maxResults=1000");
}

#[test]
fn ollama_and_lm_studio_tell_which_models_read_pictures() {
    let ollama = |r: &Received| match r.path.as_str() {
        "/api/tags" => Some(r#"{"models":[{"name":"llava:7b"},{"name":"qwen3:8b"}]}"#),
        "/api/show" if String::from_utf8_lossy(&r.body).contains("llava") => Some(r#"{"capabilities":["completion","vision"]}"#),
        "/api/show" => Some(r#"{"capabilities":["completion"]}"#),
        _ => None,
    };
    assert_eq!(listed(OLLAMA, "/v1", 3, ollama).0, ["llava:7b"]);
    let lm = |r: &Received| (r.path == "/api/v1/models").then_some(r#"{"models":[{"type":"llm","key":"google/gemma-3","display_name":"Gemma 3","capabilities":{"vision":true}},{"type":"llm","key":"qwen","capabilities":{"vision":false}},{"type":"embedding","key":"nomic"}]}"#);
    assert_eq!(listed(LM_STUDIO, "/v1", 1, lm).0, ["google/gemma-3"]);
    // Any other server: its plain list, without what surely can't. Both are found behind
    // the older entry and custom ones too.
    let other = |r: &Received| (r.path == "/v1/models").then_some(r#"{"data":[{"id":"my-model"},{"id":"nomic-embed-text"}]}"#);
    assert_eq!(listed(AiSettings::OPENAI, "/v1", 3, other).0, ["my-model"]);
    assert_eq!(listed(AiSettings::OPENAI, "/v1", 4, ollama).0, ["llava:7b"]);
}

#[test]
fn a_bad_key_is_said() {
    let (base, _rx) = serve(1, |_| Reply { status: 401, headers: vec![], body: r#"{"error":{"message":"nope"}}"#.into() });
    let e = list(&settings(OPENAI, &base), &key(), &insecure_settings()).unwrap_err().to_string();
    assert!(e.contains("OpenAI does not accept the API key"), "{e}");
    assert!(list(&settings(OPENAI, &base), &Credentials::default(), &insecure_settings()).is_err());
    assert!(!can_list(&settings(MICROSOFT, "")));
}

#[test]
fn lists_are_kept_for_a_day() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("cache/ai-models.json");
    let (a, b) = (settings(OPENAI, "https://a.example/v1"), settings(OPENAI, "https://b.example/v1"));
    assert!(cached_in(&file, &a).is_none());
    let models = vec![Model::new("m", "Model M"), Model::new("n", "n")];
    keep_in(&file, &a, &models).unwrap();
    assert_eq!(cached_in(&file, &a), Some((models.clone(), true)));
    assert!(cached_in(&file, &b).is_none(), "another address has other models");
    // Two days old: still shown, but asked for again.
    let mut all = read_cache(&file);
    all.values_mut().for_each(|k| k.at -= 2 * 24 * 3600);
    std::fs::write(&file, serde_json::to_vec(&all).unwrap()).unwrap();
    assert_eq!(cached_in(&file, &a), Some((models, false)));
    // A damaged file counts as none.
    std::fs::write(&file, "{").unwrap();
    assert!(cached_in(&file, &a).is_none());
    keep_in(&file, &b, &[Model::new("x", "")]).unwrap();
    assert!(cached_in(&file, &b).is_some());
}
