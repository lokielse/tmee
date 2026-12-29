//! Which model to ask: the providers a user can set up.

use std::net::IpAddr;
use std::sync::Arc;

use reqwest::Url;
use serde::{Deserialize, Serialize};

use crate::cli::{CliAgent, CliConfig};
use crate::{AiError, TextModel, anthropic_api, openai};
use tmee_l10n::tr;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderKind {
    Anthropic,
    OpenAi,
    Gemini,
    AzureOpenAi,
    /// Any other server that speaks OpenAI's chat completions.
    OpenAiCompatible,
    /// A CLI agent on the user's plan.
    Cli,
}

/// A provider as saved in the settings. The key is not here: it lives in the Keychain.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderConfig {
    pub id: String,
    pub kind: ProviderKind,
    pub name: String,
    /// Empty: `default_base_url`.
    #[serde(default)]
    pub base_url: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub cli: Option<CliConfig>,
}

#[derive(Clone, PartialEq, Eq)]
pub struct ApiKey(String);

impl ApiKey {
    pub fn new(key: impl AsRef<str>) -> Self {
        ApiKey(key.as_ref().trim().into())
    }

    /// The key itself, for the Keychain and the request header only.
    pub fn expose(&self) -> &str {
        &self.0
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl std::fmt::Debug for ApiKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ApiKey(…)")
    }
}

/// The API providers offered in the settings. Only a verified model is filled in.
pub fn presets() -> Vec<ProviderConfig> {
    use ProviderKind::*;
    [
        ("anthropic", Anthropic, "Anthropic", "claude-opus-5-5"),
        ("openai", OpenAi, "OpenAI", ""),
        ("gemini", Gemini, "Google Gemini", ""),
        ("azure", AzureOpenAi, "Azure OpenAI", ""),
        ("openrouter", OpenAiCompatible, "OpenRouter", ""),
        ("ollama", OpenAiCompatible, "Ollama", ""),
        ("lmstudio", OpenAiCompatible, "LM Studio", ""),
        ("custom", OpenAiCompatible, "Custom", ""),
    ]
    .map(|(id, kind, name, model)| ProviderConfig {
        id: id.into(),
        kind,
        name: name.into(),
        base_url: default_url(id, kind).unwrap_or_default().into(),
        model: model.into(),
        cli: None,
    })
    .into()
}

/// The base URL that an empty field stands for. `None`: the user has to enter one.
pub fn default_base_url(c: &ProviderConfig) -> Option<&'static str> {
    default_url(&c.id, c.kind)
}

/// `id`: a preset's, or that of another one of its kind, like "ollama-2".
fn default_url(id: &str, kind: ProviderKind) -> Option<&'static str> {
    match (kind, id.split('-').next().unwrap_or(id)) {
        (ProviderKind::Anthropic, _) => Some("https://api.anthropic.com"),
        (ProviderKind::OpenAi, _) => Some("https://api.openai.com/v1"),
        (ProviderKind::Gemini, _) => Some("https://generativelanguage.googleapis.com/v1beta/openai"),
        (ProviderKind::OpenAiCompatible, "openrouter") => Some("https://openrouter.ai/api/v1"),
        (ProviderKind::OpenAiCompatible, "ollama") => Some("http://localhost:11434/v1"),
        (ProviderKind::OpenAiCompatible, "lmstudio") => Some("http://localhost:1234/v1"),
        _ => None,
    }
}

/// The URL that requests are built on: without spaces, trailing slashes and a pasted endpoint path.
pub fn normalize_base_url(kind: ProviderKind, url: &str) -> Result<String, AiError> {
    let wrong = |m: &str| Err(AiError::NotConfigured(m.into()));
    let url = url.trim().trim_end_matches('/');
    let Some(parsed) = Url::parse(url).ok().filter(|u| matches!(u.scheme(), "http" | "https") && u.has_host()) else {
        return wrong(tr("The base URL must be a web address that starts with https:// or http://."));
    };
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return wrong(tr("The base URL must not contain a user name or password."));
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return wrong(tr("The base URL must not contain ? or #."));
    }
    let mut url = url;
    let endpoint: &[&str] = if kind == ProviderKind::Anthropic { &["/messages", "/v1"] } else { &["/chat/completions"] };
    for end in endpoint {
        url = url.strip_suffix(end).unwrap_or(url).trim_end_matches('/');
    }
    Ok(url.into())
}

pub(crate) fn is_loopback(url: &str) -> bool {
    let Some(host) = Url::parse(url).ok().and_then(|u| u.host_str().map(str::to_lowercase)) else { return false };
    let ip = host.trim_start_matches('[').trim_end_matches(']').parse::<IpAddr>();
    host == "localhost" || host.ends_with(".localhost") || ip.is_ok_and(|ip| ip.is_loopback())
}

/// Whether the key and the transcript would cross the network unencrypted.
pub fn sends_key_in_clear(url: &str) -> bool {
    Url::parse(url.trim()).is_ok_and(|u| u.scheme() == "http") && !is_loopback(url.trim())
}

/// Everything needed to talk to an API provider, checked.
pub(crate) struct Endpoint {
    pub kind: ProviderKind,
    pub name: String,
    pub base_url: String,
    pub model: String,
    pub key: Option<ApiKey>,
}

fn endpoint(c: &ProviderConfig, key: Option<ApiKey>) -> Result<Endpoint, AiError> {
    let default = default_base_url(c);
    let base_url = match (c.base_url.trim(), default) {
        ("", None) => return Err(AiError::NotConfigured(trf!("Enter the base URL of {name} in Settings.", name = c.name))),
        ("", Some(url)) => url.into(),
        (url, _) => normalize_base_url(c.kind, url)?,
    };
    let key = key.filter(|k| !k.is_empty());
    // Local servers need no key, and a gateway may add its own.
    let needs_key = c.kind == ProviderKind::AzureOpenAi || default == Some(base_url.as_str()) && !is_loopback(&base_url);
    if key.is_none() && needs_key {
        return Err(AiError::NotConfigured(trf!("Add an API key for {name} in Settings.", name = c.name)));
    }
    Ok(Endpoint { kind: c.kind, name: c.name.clone(), base_url, model: c.model.trim().into(), key })
}

/// The model to ask. Fails with a sentence that says which setting is missing.
pub fn build(c: &ProviderConfig, key: Option<ApiKey>) -> Result<Arc<dyn TextModel>, AiError> {
    if c.kind == ProviderKind::Cli {
        let Some(cli) = &c.cli else {
            return Err(AiError::NotConfigured(trf!("Choose an agent for {name} in Settings.", name = c.name)));
        };
        return Ok(Arc::new(CliAgent { name: c.name.clone(), config: cli.clone(), env: None }));
    }
    let e = endpoint(c, key)?;
    if e.model.is_empty() {
        return Err(AiError::NotConfigured(trf!("Choose a model for {name} in Settings.", name = c.name)));
    }
    Ok(if c.kind == ProviderKind::Anthropic { Arc::new(anthropic_api::Anthropic(e)) } else { Arc::new(openai::OpenAi(e)) })
}

/// The ids of the models the provider offers, sorted. Blocks on the network.
pub fn list_models(c: &ProviderConfig, key: Option<&ApiKey>) -> Result<Vec<String>, AiError> {
    if c.kind == ProviderKind::Cli {
        return Ok(Vec::new());
    }
    let e = endpoint(c, key.cloned())?;
    let mut ids = if c.kind == ProviderKind::Anthropic { anthropic_api::models(&e)? } else { openai::models(&e)? };
    ids.sort();
    ids.dedup();
    Ok(ids)
}
