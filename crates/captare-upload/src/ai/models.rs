//! The models of each AI provider that can read pictures.
//!
//! [`list`] asks the provider with the user's own key, so new models appear without a new
//! version of Captare. The answer is kept for a day ([`cached`]); before there is one, and
//! for providers that can't be asked, [`built_in`] has the models of December 2026, taken
//! from each provider's own documentation.
//!
//! Models that only take text are left out. Where a provider's list doesn't say what a
//! model takes, its name and the documentation decide.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::*;

/// How long a list is used before the provider is asked again.
pub const MAX_AGE: Duration = Duration::from_secs(24 * 3600);
/// No provider has nearly as many; a list from a broken server stays bounded.
const MAX_MODELS: usize = 1000;
/// Local models are asked about one by one.
const MAX_LOCAL: usize = 200;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Model {
    pub id: String,
    /// The provider's name for it; empty when it has none but the id.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
}

impl Model {
    fn new(id: &str, name: &str) -> Model {
        Model { id: id.to_string(), name: if name == id { String::new() } else { name.trim().to_string() } }
    }
}

/// The models of `provider` that take pictures, as documented in December 2026. For
/// Microsoft they are the usual names of the user's own deployments.
pub fn built_in(provider: &str) -> &'static [&'static str] {
    match provider {
        // https://developers.openai.com/api/docs/models
        providers::OPENAI => &[
            "gpt-6.3-astra",
            "gpt-6.2-astra",
            "gpt-6.2-sol",
            "gpt-6.1-sol",
            "gpt-6.1-terra",
            "gpt-6-astra",
            "gpt-6-sol",
            "gpt-6-luna",
            "gpt-5.6-sol",
            "gpt-5.6-terra",
            "gpt-5.6-luna",
            "gpt-5.5",
            "gpt-5.5-pro",
            "gpt-5.4",
            "gpt-5.4-pro",
            "gpt-5.4-mini",
            "gpt-5.4-nano",
            "gpt-5.3-codex",
            "gpt-5.2",
            "gpt-5.2-pro",
            "gpt-5.1",
            "chat-latest",
            "gpt-6.2-cyber",
            "gpt-6-cyber",
            "gpt-5.6-cyber",
            "gpt-4.1",
            "gpt-4.1-mini",
            "gpt-4o",
            "gpt-4o-mini",
        ],
        // https://platform.claude.com/docs/en/about-claude/models/overview
        AiSettings::ANTHROPIC => &[
            "claude-fable-5-2",
            "claude-opus-5-6",
            "claude-sonnet-5-6",
            "claude-haiku-5-5",
            "claude-fable-5-1",
            "claude-fable-5",
            "claude-opus-5-5",
            "claude-opus-5",
            "claude-opus-4-8",
            "claude-opus-4-7",
            "claude-opus-4-6",
            "claude-opus-4-5",
            "claude-sonnet-5-5",
            "claude-sonnet-5",
            "claude-sonnet-4-6",
            "claude-haiku-4-5",
            "claude-mythos-5-2",
            "claude-mythos-5-1",
            "claude-mythos-5",
        ],
        // https://aistudio.google.com/docs/models
        providers::GOOGLE => &[
            "gemini-4-carbon",
            "gemini-4-neon",
            "gemini-4-argon",
            "gemini-4-hydrogen",
            "gemini-helium",
            "gemini-3.8-flash",
            "gemini-3.6-flash",
            "gemini-3.5-flash-lite",
            "gemini-3.1-pro-preview",
            "gemini-3.1-flash-lite",
            "gemini-3-flash-preview",
            "gemini-2.5-pro",
            "gemini-2.5-flash",
            "gemini-2.5-flash-lite",
        ],
        // https://learn.microsoft.com/azure/foundry/foundry-models/concepts/models-sold-directly-by-azure
        // and .../models-from-partners
        providers::MICROSOFT => &[
            "model-router",
            "gpt-chat-latest",
            "gpt-6.3-astra",
            "gpt-6.2-astra",
            "gpt-6.2-sol",
            "gpt-6.1-sol",
            "gpt-6.1-terra",
            "gpt-6-astra",
            "gpt-6-sol",
            "gpt-6-luna",
            "gpt-5.6-sol",
            "gpt-5.6-terra",
            "gpt-5.6-luna",
            "gpt-5.5",
            "gpt-5.4",
            "gpt-5.4-pro",
            "gpt-5.4-mini",
            "gpt-5.4-nano",
            "gpt-5.3-codex",
            "gpt-5.2",
            "gpt-5.2-codex",
            "gpt-5.1",
            "gpt-5.1-codex",
            "gpt-5.1-codex-max",
            "gpt-5.1-codex-mini",
            "gpt-5",
            "gpt-5-pro",
            "gpt-5-codex",
            "gpt-5-mini",
            "gpt-5-nano",
            "gpt-4.1",
            "gpt-4.1-mini",
            "gpt-4.1-nano",
            "gpt-4o",
            "gpt-4o-mini",
            "o4-mini",
            "o3",
            "o3-pro",
            "o1",
            "codex-mini",
            "Phi-4-multimodal-instruct",
            "claude-fable-5-2",
            "claude-fable-5-2-fast",
            "claude-fable-5-1",
            "claude-fable-5",
            "claude-opus-5-6",
            "claude-opus-5-5",
            "claude-opus-5-5-fast",
            "claude-opus-5",
            "claude-opus-4-8",
            "claude-opus-4-7",
            "claude-opus-4-6",
            "claude-opus-4-5",
            "claude-sonnet-5-6",
            "claude-sonnet-5-5",
            "claude-sonnet-5",
            "claude-sonnet-4-6",
            "claude-sonnet-4-5",
            "claude-haiku-5-5",
            "claude-haiku-4-5",
            "muse-wonder-1.0",
            "muse-spark-1.3",
            "muse-ember-1.1",
            "Llama-4-Maverick-17B-128E-Instruct-FP8",
            "Llama-4-Scout-17B-16E-Instruct",
            "mistral-large-4-latest",
            "Mistral-Large-3",
            "mistral-medium-3-5",
            "mistral-medium-2505",
            "grok-4.7",
            "grok-4.6",
            "grok-4.1-fast-reasoning",
            "grok-4.1-fast-non-reasoning",
            "Kimi-K3.1-Pro",
            "Kimi-K2.7-Code",
            "Kimi-K2.6",
            "Kimi-K2.5",
        ],
        // https://integrate.api.nvidia.com/v1/models with the model cards on build.nvidia.com
        providers::NVIDIA => &[
            "nvidia/nemotron-3.5-super-vl-120b-a12b",
            "nvidia/nemotron-3-nano-omni-30b-a3b-reasoning",
            "nvidia/cosmos-reason2-8b",
            "nvidia/ising-calibration-1.5-31b",
            "moonshotai/kimi-k3.1-pro",
            "minimaxai/minimax-m3.1-flash",
            "qwen/qwen4-35b-a3b",
            "stepfun-ai/step-5-preview",
            "thinkingmachines/inkling-2-small",
            "thinkingmachines/inkling-2-mini",
            "z-ai/glm-5.3-flash",
            "google/gemma-3-12b-it",
            "google/gemma-3-4b-it",
        ],
        // https://dev.meta.ai
        providers::META => &["muse-wonder-1.0", "muse-spark-1.3", "muse-spark-1.2", "muse-spark-1.1", "muse-ember-1.1", "muse-ember-1.0"],
        // https://docs.aws.amazon.com/bedrock/latest/userguide (the model cards)
        providers::AWS => &[
            "global.anthropic.claude-fable-5-2",
            "global.anthropic.claude-opus-5-6",
            "global.anthropic.claude-sonnet-5-6",
            "global.anthropic.claude-haiku-5-5",
            "global.anthropic.claude-fable-5-1",
            "global.anthropic.claude-fable-5",
            "global.anthropic.claude-opus-5-5",
            "global.anthropic.claude-opus-5",
            "global.anthropic.claude-opus-4-8",
            "global.anthropic.claude-opus-4-7",
            "global.anthropic.claude-opus-4-6-v1",
            "global.anthropic.claude-opus-4-5-20251101-v1:0",
            "us.anthropic.claude-opus-4-1-20250805-v1:0",
            "global.anthropic.claude-sonnet-5-5",
            "global.anthropic.claude-sonnet-5",
            "global.anthropic.claude-sonnet-4-6",
            "global.anthropic.claude-sonnet-4-5-20250929-v1:0",
            "global.anthropic.claude-haiku-4-5-20251001-v1:0",
            "global.anthropic.claude-mythos-5-2",
            "global.anthropic.claude-mythos-5-1",
            "global.openai.gpt-6.3-astra",
            "global.openai.gpt-6.2-astra",
            "global.openai.gpt-6.2-sol",
            "global.openai.gpt-6.1-sol",
            "global.openai.gpt-6.1-terra",
            "global.openai.gpt-6-astra",
            "global.openai.gpt-6-sol",
            "global.openai.gpt-6-luna",
            "global.openai.gpt-5.6-sol",
            "global.openai.gpt-5.6-terra",
            "global.openai.gpt-5.6-luna",
            "global.openai.gpt-5.6-cyber",
            "global.openai.gpt-5.5",
            "global.openai.gpt-5.4",
            "global.openai.gpt-daybreak-blue-6-sol",
            "global.openai.gpt-daybreak-blue-6-luna",
            "global.openai.gpt-daybreak-blue-5.6-sol",
            "global.amazon.nova-2-lite-v1:0",
            "amazon.nova-pro-v1:0",
            "amazon.nova-lite-v1:0",
            "global.xai.grok-4.7",
            "global.xai.grok-4.6",
            "global.zai.glm-5.4",
            "global.moonshotai.kimi-k3.1",
            "global.moonshotai.kimi-k3",
            "moonshotai.kimi-k2.5",
            "mistral.mistral-large-3-675b-instruct",
            "mistral.magistral-small-2509",
            "us.mistral.pixtral-large-2502-v1:0",
            "mistral.ministral-3-14b-instruct",
            "mistral.ministral-3-8b-instruct",
            "mistral.ministral-3-3b-instruct",
            "qwen.qwen3-vl-235b-a22b",
            "writer.palmyra-vision-7b",
            "nvidia.nemotron-nano-12b-v2",
            "google.gemma-3-27b-it",
            "google.gemma-3-12b-it",
            "google.gemma-3-4b-it",
            "us.meta.llama4-maverick-17b-instruct-v1:0",
            "us.meta.llama4-scout-17b-instruct-v1:0",
        ],
        // https://docs.x.ai
        providers::XAI => &["grok-4.7", "grok-4.6", "grok-4.5", "grok-4.3", "grok-4.20-multi-agent-0309", "grok-4.20-0309-reasoning", "grok-4.20-0309-non-reasoning"],
        // https://docs.mistral.ai
        providers::MISTRAL => &[
            "mistral-large-4-0",
            "mistral-small-2603",
            "mistral-5-flash",
            "mistral-5-nano",
            "ministral-14b-2512",
            "ministral-8b-2512",
            "ministral-3b-2512",
            "mistral-medium-3-5",
            "mistral-large-2512",
            "deepseek-v4-1-flash-1017",
        ],
        // https://api-docs.deepseek.com
        providers::DEEPSEEK => &["deepseek-flash"],
        // https://openrouter.ai/models (popular vision models; live list loads with a key)
        providers::OPENROUTER => &[
            "openai/gpt-4o-mini",
            "openai/gpt-4o",
            "anthropic/claude-sonnet-4.5",
            "google/gemini-2.5-flash",
            "x-ai/grok-4",
            "qwen/qwen2.5-vl-72b-instruct",
        ],
        _ => &[],
    }
}

/// Whether the provider can be asked for its models. Microsoft's list has every model it
/// offers, not the deployments of the user, and only those can be used.
pub fn can_list(settings: &AiSettings) -> bool {
    settings.provider != providers::MICROSOFT
}

/// Whether a model of that name takes pictures, for the lists that don't say.
fn reads_pictures(provider: &str, id: &str) -> bool {
    if built_in(provider).contains(&id) {
        return true;
    }
    let id = id.to_ascii_lowercase();
    let has = |words: &[&str]| words.iter().any(|w| id.contains(w));
    match provider {
        // Every general model since GPT-4.1 does; the others say in their name what they are for.
        providers::OPENAI => {
            let model = ["gpt-4.1", "gpt-4o", "gpt-4-turbo"].iter().any(|m| id.starts_with(m)) || id.strip_prefix("gpt-").and_then(|v| v.split(['.', '-']).next()?.parse::<u32>().ok()).is_some_and(|v| v >= 5) || id == "chat-latest";
            model && !has(&["image", "audio", "realtime", "live", "tts", "transcribe", "translate", "whisper", "search", "embedding", "moderation"])
        }
        providers::GOOGLE => {
            id.starts_with("gemini-")
                && !has(&["image", "banana", "tts", "live", "audio", "embedding", "transcribe", "robotics", "omni", "decision", "research", "computer-use", "translate", "video"])
        }
        providers::META => id.starts_with("muse-") && !has(&["image", "video", "voice", "audio", "realtime"]),
        providers::DEEPSEEK => has(&["flash", "vision", "-vl"]),
        providers::NVIDIA => has(&["-vl", "vision", "-omni", "multimodal", "cosmos-reason", "llava", "pixtral"]) && !has(&["embed", "rerank", "parse", "guard", "safety"]),
        // A server of the user's own: only leave out what surely can't.
        _ => !has(&["embed", "rerank", "whisper", "tts"]),
    }
}

/// `gpt-5.5-2026-04-24` is `gpt-5.5`: leave out a dated name when the plain one is listed.
fn is_dated_twin(id: &str, all: &[Model]) -> bool {
    let Some((at, _)) = id.char_indices().rev().nth(10) else { return false };
    let (plain, date) = id.split_at(at);
    let is_date = date.char_indices().all(|(i, c)| if matches!(i, 0 | 5 | 8) { c == '-' } else { c.is_ascii_digit() });
    is_date && all.iter().any(|m| m.id == plain)
}

/// Ask the provider which of its models take pictures.
pub fn list(settings: &AiSettings, keys: &Credentials, http: &UploadSettings) -> Result<Vec<Model>> {
    // A list comes at once, however slow the models are.
    let http = UploadSettings { timeout_secs: http.timeout_secs.min(60), ..http.clone() };
    let mut client = Client::new(settings, keys, &http)?;
    client.http = Http::new(&UploadSettings { allow_insecure_http: false, ..http })?;
    let mut found = match settings.format() {
        Format::Converse => client.bedrock_models()?,
        Format::Gemini => client.google_models()?,
        Format::Messages => client.anthropic_models()?,
        _ if settings.provider == providers::XAI => client.xai_models()?,
        Format::Chat | Format::Responses => client.openai_models()?,
    };
    let mut seen = std::collections::HashSet::new();
    found.retain(|m| !m.id.trim().is_empty() && m.id.len() <= 300 && !m.id.chars().any(char::is_control) && seen.insert(m.id.clone()));
    let all = found.clone();
    found.retain(|m| !is_dated_twin(&m.id, &all));
    found.truncate(MAX_MODELS);
    log::info!("{} has {} models that read pictures", settings.provider, found.len());
    Ok(found)
}

impl Client<'_> {
    fn ask(&self, req: Request) -> Result<Value> {
        let resp = self.send(req)?;
        if !resp.is_success() {
            return Err(self.error(&resp, ""));
        }
        serde_json::from_str(&resp.body).map_err(|_| anyhow!("{} has no list of its models at this address", self.name))
    }

    /// OpenAI's own list and the ones made after it.
    fn openai_models(&self) -> Result<Vec<Model>> {
        let provider = self.settings.provider.as_str();
        let probe_local = providers::find(provider).is_some_and(|p| p.local)
            || Url::parse(self.base.trim()).is_ok_and(|u| may_be_local(&u));
        if key_is_optional(self.settings) && probe_local && let Some(found) = self.local_models() {
            return Ok(found);
        }
        let v = self.ask(self.bearer(Request::get(format!("{}/models", self.openai_base()))))?;
        let list = v["data"].as_array().or_else(|| v["models"].as_array()).or_else(|| v.as_array()).ok_or_else(|| anyhow!("{} has no list of its models at this address", self.name))?;
        Ok(list
            .iter()
            .filter_map(|m| {
                let id = m["id"].as_str()?;
                // Mistral and some servers say what a model can do.
                let yes = m["capabilities"]["vision"].as_bool().unwrap_or_else(|| reads_pictures(provider, id));
                let chats = m["capabilities"]["completion_chat"].as_bool().unwrap_or(true);
                (yes && chats).then(|| Model::new(id, m["name"].as_str().or(m["display_name"].as_str()).unwrap_or_default()))
            })
            .collect())
    }

    /// LM Studio and Ollama tell which models read pictures, but only at addresses of
    /// their own. `None` when the server is neither.
    fn local_models(&self) -> Option<Vec<Model>> {
        let root = self.base.strip_suffix("/v1").unwrap_or(&self.base);
        let get = |path: &str| self.ask(self.bearer(Request::get(format!("{root}{path}")))).inspect_err(|e| log::debug!("no models at {path}: {e:#}")).ok();
        let lm_studio = || {
            let v = get("/api/v1/models")?;
            let list = v["models"].as_array()?;
            // Empty or another server's list doesn't prove LM Studio; fall through.
            (!list.is_empty() && list.iter().all(|m| m["key"].is_string() && m["type"].is_string())).then(|| {
                list.iter().filter(|m| m["capabilities"]["vision"] == true).filter_map(|m| Some(Model::new(m["key"].as_str()?, m["display_name"].as_str().unwrap_or_default()))).collect()
            })
        };
        let ollama = || {
            let v = get("/api/tags")?;
            let names = v["models"].as_array()?.iter().filter_map(|m| m["name"].as_str());
            let reads = |name: &str| {
                let req = self.bearer(Request::post(format!("{root}/api/show"))).json(&json!({"model": name}));
                self.ask(req).is_ok_and(|v| v["capabilities"].as_array().is_some_and(|c| c.iter().any(|c| c == "vision")))
            };
            Some(names.take(MAX_LOCAL).filter(|n| reads(n)).map(|n| Model::new(n, "")).collect())
        };
        if self.settings.provider == providers::OLLAMA { ollama() } else { lm_studio().or_else(ollama) }
    }

    fn anthropic_models(&self) -> Result<Vec<Model>> {
        let v = self.ask(self.anthropic(Request::get(format!("{}/v1/models?limit=1000", self.anthropic_base()))))?;
        let list = v["data"].as_array().ok_or_else(|| anyhow!("{} has no list of its models at this address", self.name))?;
        Ok(list.iter().filter(|m| m["capabilities"]["image_input"]["supported"] != false).filter_map(|m| Some(Model::new(m["id"].as_str()?, m["display_name"].as_str().unwrap_or_default()))).collect())
    }

    fn google_models(&self) -> Result<Vec<Model>> {
        let v = self.ask(self.google(Request::get(format!("{}/v1beta/models?pageSize=1000", self.base))))?;
        let answers = |m: &Value| m["supportedGenerationMethods"].as_array().is_some_and(|a| a.iter().any(|x| x == "generateContent"));
        let list = v["models"].as_array().ok_or_else(|| anyhow!("{} has no list of its models at this address", self.name))?;
        Ok(list
            .iter()
            .filter(|m| answers(m))
            .filter_map(|m| {
                let id = m["name"].as_str()?;
                let id = id.strip_prefix("models/").unwrap_or(id);
                reads_pictures(providers::GOOGLE, id).then(|| Model::new(id, m["displayName"].as_str().unwrap_or_default()))
            })
            .collect())
    }

    fn xai_models(&self) -> Result<Vec<Model>> {
        let v = self.ask(self.bearer(Request::get(format!("{}/language-models", self.base))))?;
        let has = |list: &Value, what: &str| list.as_array().is_some_and(|a| a.iter().any(|x| x == what));
        let list = v["models"].as_array().ok_or_else(|| anyhow!("{} has no list of its models at this address", self.name))?;
        Ok(list.iter().filter(|m| has(&m["input_modalities"], "image") && has(&m["output_modalities"], "text")).filter_map(|m| Some(Model::new(m["id"].as_str()?, ""))).collect())
    }

    /// Many of Amazon's models are only reached through an "inference profile", whose id
    /// is the model's with the area in front (`global.`, `us.`, …).
    fn bedrock_models(&self) -> Result<Vec<Model>> {
        let v = self.ask(self.bedrock("bedrock", &["foundation-models"], &[("byOutputModality", "TEXT")], None)?)?;
        let summaries = v["modelSummaries"].as_array().ok_or_else(|| anyhow!("{} has no list of its models at this address", self.name))?;
        let profiles = self.bedrock("bedrock", &["inference-profiles"], &[("maxResults", "1000")], None).and_then(|r| self.ask(r)).unwrap_or_else(|e| {
            log::warn!("no list of inference profiles: {e:#}");
            Value::Null
        });
        let mut through: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        for p in profiles["inferenceProfileSummaries"].as_array().into_iter().flatten() {
            let Some(id) = p["inferenceProfileId"].as_str() else { continue };
            for model in p["models"].as_array().into_iter().flatten().filter_map(|m| m["modelArn"].as_str()?.rsplit('/').next()) {
                let ids = through.entry(model).or_default();
                if !ids.contains(&id) {
                    ids.push(id);
                }
            }
        }
        let has = |list: &Value, what: &str| list.as_array().is_some_and(|a| a.iter().any(|x| x == what));
        let mut out = Vec::new();
        for m in summaries.iter().filter(|m| has(&m["inputModalities"], "IMAGE") && has(&m["outputModalities"], "TEXT")) {
            let Some(id) = m["modelId"].as_str() else { continue };
            let name = format!("{} {}", m["providerName"].as_str().unwrap_or_default(), m["modelName"].as_str().unwrap_or_default());
            let ids = through.get(id).map(Vec::as_slice).unwrap_or_default();
            if let Some(best) = ids.iter().find(|p| p.starts_with("global.")).or(ids.first()) {
                out.push(Model::new(best, &name));
            } else if has(&m["inferenceTypesSupported"], "ON_DEMAND") {
                out.push(Model::new(id, &name));
            }
        }
        Ok(out)
    }
}

#[derive(Default, Serialize, Deserialize)]
struct Kept {
    /// Seconds since 1970.
    at: u64,
    models: Vec<Model>,
}

fn cache_file() -> PathBuf {
    captare_core::paths::cache_dir().join("ai-models.json")
}

fn read_cache(file: &Path) -> BTreeMap<String, Kept> {
    std::fs::read(file).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

/// The list belongs to the provider at that address and API format, not to what it was asked with.
fn cache_key(settings: &AiSettings) -> String {
    let place = if settings.format() == Format::Converse { settings.aws_region.trim() } else { settings.base_url.trim().trim_end_matches('/') };
    format!("{} {:?} {place}", settings.provider, settings.format())
}

fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// The list the provider gave last, and whether it is new enough not to ask again.
pub fn cached(settings: &AiSettings) -> Option<(Vec<Model>, bool)> {
    cached_in(&cache_file(), settings)
}

fn cached_in(file: &Path, settings: &AiSettings) -> Option<(Vec<Model>, bool)> {
    let kept = read_cache(file).remove(&cache_key(settings))?;
    let fresh = now().checked_sub(kept.at).is_some_and(|age| age < MAX_AGE.as_secs());
    (!kept.models.is_empty()).then_some((kept.models, fresh))
}

/// Keep a list for [`cached`].
pub fn keep(settings: &AiSettings, models: &[Model]) {
    if let Err(e) = keep_in(&cache_file(), settings, models) {
        log::warn!("cannot keep the list of models: {e:#}");
    }
}

fn keep_in(file: &Path, settings: &AiSettings, models: &[Model]) -> Result<()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut all = read_cache(file);
    // Lists of servers that aren't used any more go after a while.
    let limit = now().saturating_sub(90 * 24 * 3600);
    all.retain(|_, k| k.at > limit);
    all.insert(cache_key(settings), Kept { at: now(), models: models.to_vec() });
    if let Some(dir) = file.parent() {
        captare_core::fsutil::ensure_private_dir(dir)?;
    }
    captare_core::fsutil::atomic_write(file, &serde_json::to_vec(&all)?, 0o600)?;
    Ok(())
}

#[cfg(test)]
mod tests;
