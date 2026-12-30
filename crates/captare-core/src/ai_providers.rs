//! The AI providers "Analyze Image" can use: where each one is, how it is spoken to, and
//! which of its settings and keys belong together.

use serde::{Deserialize, Serialize};

use crate::config::{AiSettings, Secrets};

/// How requests to a provider look.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    /// OpenAI's Chat Completions, which most providers and local servers understand.
    Chat,
    /// OpenAI's Responses API.
    Responses,
    /// Anthropic's Messages API.
    Messages,
    /// Google's `generateContent`.
    Gemini,
}

pub struct Provider {
    pub id: &'static str,
    /// A brand name, the same in every language.
    pub name: &'static str,
    /// Empty when only the user knows it.
    pub base_url: &'static str,
    /// Empty when only the user knows which models there are.
    pub model: &'static str,
    pub format: Format,
    /// Runs on this computer or in the local network: needs no key.
    pub local: bool,
}

pub const GOOGLE: &str = "google";
pub const MICROSOFT: &str = "microsoft";
pub const NVIDIA: &str = "nvidia";
pub const META: &str = "meta";
pub const XAI: &str = "xai";
pub const MISTRAL: &str = "mistral";
pub const DEEPSEEK: &str = "deepseek";
pub const OPENROUTER: &str = "openrouter";
pub const OPENAI: &str = "openai";
pub const OLLAMA: &str = "ollama";
pub const LM_STUDIO: &str = "lmstudio";
/// Amazon Bedrock, which was removed. Settings saved before can still name it.
pub const REMOVED_AWS: &str = "aws";

const fn cloud(id: &'static str, name: &'static str, base_url: &'static str, model: &'static str, format: Format) -> Provider {
    Provider { id, name, base_url, model, format, local: false }
}

/// In the order they are shown.
pub const PROVIDERS: &[Provider] = &[
    cloud(OPENAI, "OpenAI", "https://api.openai.com/v1", "gpt-6-luna", Format::Responses),
    cloud(AiSettings::ANTHROPIC, "Anthropic", "https://api.anthropic.com", "claude-haiku-5-5", Format::Messages),
    cloud(GOOGLE, "Google DeepMind", "https://generativelanguage.googleapis.com", "gemini-3.5-flash-lite", Format::Gemini),
    cloud(MICROSOFT, "Microsoft", "", "gpt-6-luna", Format::Chat),
    cloud(NVIDIA, "NVIDIA", "https://integrate.api.nvidia.com/v1", "nvidia/nemotron-3-nano-omni-30b-a3b-reasoning", Format::Chat),
    cloud(META, "Meta", "https://api.meta.ai/v1", "muse-spark-1.3", Format::Chat),
    cloud(XAI, "xAI", "https://api.grok.com/v1", "grok-4.7", Format::Responses),
    cloud(MISTRAL, "Mistral AI", "https://api.mistral.ai/v1", "mistral-small-2603", Format::Chat),
    cloud(DEEPSEEK, "DeepSeek", "https://api.deepseek.com", "deepseek-flash", Format::Chat),
    cloud(OPENROUTER, "OpenRouter", "https://openrouter.ai/api/v1", "openai/gpt-4o-mini", Format::Chat),
    Provider { id: OLLAMA, name: "Ollama", base_url: "http://localhost:11434/v1", model: "", format: Format::Chat, local: true },
    Provider { id: LM_STUDIO, name: "LM Studio", base_url: "http://localhost:1234/v1", model: "", format: Format::Chat, local: true },
    // Before the providers had entries of their own, this was the one for all of them.
    // Its defaults stay as they were: settings saved then can depend on them.
    cloud(AiSettings::OPENAI, "OpenAI-compatible", "https://api.openai.com/v1", "gpt-4o-mini", Format::Chat),
];

/// The built-in provider `id`; `None` for a custom one.
pub fn find(id: &str) -> Option<&'static Provider> {
    PROVIDERS.iter().find(|p| p.id == id)
}

/// A provider the user added. Its address and model are kept like every other provider's.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CustomProvider {
    /// `custom-1`, `custom-2`, … (never used again for another one, see `next_custom_id`).
    pub id: String,
    pub name: String,
    /// It speaks Anthropic's Messages API instead of OpenAI's Chat Completions.
    pub anthropic: bool,
}

/// The address and model last used with a provider.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AiChoice {
    pub base_url: String,
    pub model: String,
}

/// The one key there was before every provider had its own.
pub const OLD_KEY: &str = "ai.api_key";

/// Name of a provider's secret `field` (`api_key`).
pub fn secret(id: &str, field: &str) -> String {
    format!("ai.{id}.{field}")
}

fn host(url: &str) -> String {
    let rest = url.trim().split_once("://").map_or("", |(_, r)| r);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let host_port = authority.rsplit('@').next().unwrap_or(authority).to_ascii_lowercase();
    let stripped = host_port.strip_suffix(":443").or_else(|| host_port.strip_suffix(":80")).unwrap_or(&host_port);
    stripped.trim_end_matches('.').to_string()
}

impl AiSettings {
    pub fn custom(&self, id: &str) -> Option<&CustomProvider> {
        self.custom.iter().find(|c| c.id == id)
    }

    pub fn format(&self) -> Format {
        match (find(&self.provider), self.custom(&self.provider)) {
            (Some(p), _) => p.format,
            (None, Some(c)) if c.anthropic => Format::Messages,
            _ => Format::Chat,
        }
    }

    pub fn provider_name(&self, id: &str) -> String {
        if id == REMOVED_AWS {
            return "Amazon Bedrock".into();
        }
        find(id).map(|p| p.name.to_string()).or_else(|| self.custom(id).map(|c| c.name.clone())).unwrap_or_else(|| id.to_string())
    }

    /// The provider in use is one Captare no longer has: nothing can be asked until the
    /// user chooses another.
    pub fn provider_removed(&self) -> bool {
        self.provider == REMOVED_AWS
    }

    /// The address and model in use, or last used, with provider `id`.
    pub fn choice(&self, id: &str) -> AiChoice {
        if id == self.provider {
            return AiChoice { base_url: self.base_url.clone(), model: self.model.clone() };
        }
        self.saved.get(id).cloned().unwrap_or_else(|| AiChoice { base_url: Self::default_base_url(id).into(), model: Self::default_model(id).into() })
    }

    /// Use provider `id` from now on, with its own address and model. Those of the
    /// provider used until now are kept for when it is chosen again.
    pub fn select(&mut self, id: &str) {
        if id == self.provider {
            return;
        }
        if self.old_key_provider.is_empty() {
            self.old_key_provider = self.provider.clone();
        }
        let next = self.choice(id);
        let now = self.choice(&self.provider);
        self.saved.insert(std::mem::replace(&mut self.provider, id.to_string()), now);
        self.saved.remove(id);
        self.base_url = next.base_url;
        self.model = next.model;
    }

    /// An id for a new custom provider that none has and no saved key belongs to.
    pub fn next_custom_id(&self, secrets: &Secrets) -> String {
        (1..).map(|n| format!("custom-{n}")).find(|id| self.custom(id).is_none() && !secrets.has_any_for(&format!("ai.{id}"))).unwrap_or_default()
    }

    /// Remove a provider the user added. If it is in use, OpenAI's entry takes its place.
    pub fn forget_custom(&mut self, id: &str) {
        self.custom.retain(|c| c.id != id);
        if self.provider == id {
            self.select(OPENAI);
        }
        self.saved.remove(id);
    }

    /// Whether [`OLD_KEY`] is the key of provider `id`: of the one that was in use when
    /// there was only that key, and of OpenAI itself if that one was set to its address.
    pub fn owns_old_key(&self, id: &str) -> bool {
        let owner = if self.old_key_provider.is_empty() { &self.provider } else { &self.old_key_provider };
        match owner.as_str() {
            Self::ANTHROPIC => id == Self::ANTHROPIC,
            Self::OPENAI => id == Self::OPENAI || (id == OPENAI && host(&self.choice(Self::OPENAI).base_url) == "api.openai.com"),
            _ => false,
        }
    }

    pub fn api_key<'a>(&self, secrets: &'a Secrets, id: &str) -> Option<&'a str> {
        secrets.get(&secret(id, "api_key")).or_else(|| if self.owns_old_key(id) { secrets.get(OLD_KEY) } else { None })
    }

    /// Nothing was ever set up: the settings are the first ones and there is no key.
    pub fn is_unused(&self, secrets: &Secrets) -> bool {
        *self == Self::default() && !secrets.has_any_for("ai")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn secrets(values: &[(&str, &str)]) -> Secrets {
        let mut s = Secrets::default();
        for (k, v) in values {
            s.set(*k, *v);
        }
        s
    }

    #[test]
    fn settings_saved_before_the_providers_still_work() {
        // As written by 0.1.33.
        let saved = "provider = \"openai_compatible\"\nbase_url = \"http://192.168.1.5:11434/v1\"\nmodel = \"llava\"\nprompt = \"What is it?\"\nmax_tokens = 300\n";
        let s: AiSettings = toml::from_str(saved).unwrap();
        assert_eq!((s.provider.as_str(), s.base_url.as_str(), s.model.as_str(), s.max_tokens), ("openai_compatible", "http://192.168.1.5:11434/v1", "llava", 300));
        assert_eq!(s.format(), Format::Chat);
        let keys = secrets(&[(OLD_KEY, "sk-old")]);
        assert_eq!(s.api_key(&keys, AiSettings::OPENAI), Some("sk-old"));
        // The key goes to no other provider.
        for p in PROVIDERS.iter().filter(|p| p.id != AiSettings::OPENAI) {
            assert_eq!(s.api_key(&keys, p.id), None, "{}", p.id);
        }
        let s: AiSettings = toml::from_str("provider = \"anthropic\"\nbase_url = \"https://api.anthropic.com\"\nmodel = \"claude-haiku-5-5\"").unwrap();
        assert_eq!((s.format(), s.api_key(&keys, "anthropic"), s.api_key(&keys, AiSettings::OPENAI)), (Format::Messages, Some("sk-old"), None));
        // And they are written back with the same values.
        let again: AiSettings = toml::from_str(&toml::to_string(&s).unwrap()).unwrap();
        assert_eq!(again, s);
    }

    #[test]
    fn every_provider_keeps_its_own_address_model_and_key() {
        let mut s = AiSettings { base_url: "https://ai.example/v1".into(), model: "m".into(), ..Default::default() };
        let keys = secrets(&[(OLD_KEY, "old"), ("ai.google.api_key", "g")]);
        s.select(GOOGLE);
        assert_eq!((s.base_url.as_str(), s.format()), (AiSettings::default_base_url(GOOGLE), Format::Gemini));
        s.model = "gemini-x".into();
        s.select(XAI);
        assert_eq!(s.model, "grok-4.7");
        assert_eq!((s.api_key(&keys, GOOGLE), s.api_key(&keys, XAI), s.api_key(&keys, AiSettings::OPENAI)), (Some("g"), None, Some("old")));
        // Another server than OpenAI's: its key isn't OpenAI's.
        assert_eq!(s.api_key(&keys, OPENAI), None);
        s.select(GOOGLE);
        assert_eq!(s.model, "gemini-x");
        s.select(AiSettings::OPENAI);
        assert_eq!((s.base_url.as_str(), s.model.as_str()), ("https://ai.example/v1", "m"));
        let again: AiSettings = toml::from_str(&toml::to_string(&s).unwrap()).unwrap();
        assert_eq!(again, s);
    }

    #[test]
    fn a_key_for_openai_itself_works_with_its_own_entry() {
        let mut s = AiSettings::default();
        let keys = secrets(&[(OLD_KEY, "sk")]);
        assert!(!s.is_unused(&keys) && s.is_unused(&Secrets::default()));
        s.select(OPENAI);
        assert_eq!((s.api_key(&keys, OPENAI), s.model.as_str()), (Some("sk"), "gpt-6-luna"));
    }

    #[test]
    fn settings_that_name_bedrock_still_load() {
        // As written by 0.1.48.
        let saved = "provider = \"aws\"\nbase_url = \"\"\nmodel = \"global.amazon.nova-2-lite-v1:0\"\nprompt = \"What is it?\"\naws_region = \"eu-west-1\"\naws_access_key = true\n\n[saved.anthropic]\nbase_url = \"https://api.anthropic.com\"\nmodel = \"claude-x\"\n";
        let mut s: AiSettings = toml::from_str(saved).unwrap();
        assert!(s.provider_removed() && find(&s.provider).is_none());
        assert_eq!((s.provider_name(&s.provider), s.prompt.as_str()), ("Amazon Bedrock".to_string(), "What is it?"));
        // Choosing another one ends that, with what was saved for it.
        s.select(AiSettings::ANTHROPIC);
        assert!(!s.provider_removed());
        assert_eq!(s.model, "claude-x");
    }

    #[test]
    fn custom_providers() {
        let mut s = AiSettings::default();
        let keys = secrets(&[("ai.custom-1.api_key", "left over")]);
        // Never the id of one whose key is still there.
        assert_eq!(s.next_custom_id(&keys), "custom-2");
        s.custom.push(CustomProvider { id: "custom-1".into(), name: "Home Server".into(), anthropic: true });
        s.select("custom-1");
        assert_eq!((s.base_url.as_str(), s.model.as_str(), s.format()), ("", "", Format::Messages));
        assert_eq!(s.provider_name("custom-1"), "Home Server");
        assert_eq!(s.next_custom_id(&Secrets::default()), "custom-2");
        let mut gone = s.clone();
        gone.forget_custom("custom-1");
        assert!(gone.custom.is_empty() && gone.provider == OPENAI && !gone.saved.contains_key("custom-1") && gone.base_url == "https://api.openai.com/v1");
        let again: AiSettings = toml::from_str(&toml::to_string(&s).unwrap()).unwrap();
        assert_eq!(again, s);
    }
}
