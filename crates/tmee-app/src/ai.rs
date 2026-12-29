//! What the app needs from AI providers, replaceable in tests. Everything here may block (network,
//! subprocesses, a Keychain prompt): background threads only.

use std::sync::Arc;

use tmee_ai::cli::{self, AgentModel, AgentStatus, CliConfig};
use tmee_ai::{AiError, ApiKey, Cancel, ProviderConfig, ProviderKind, Request, TextModel, default_base_url, sends_key_in_clear};

use crate::keychain::KeyStore;

pub trait AiBackend: Send + Sync {
    fn agent_status(&self, c: &CliConfig) -> AgentStatus;
    fn agent_models(&self, c: &CliConfig) -> Vec<AgentModel>;
    fn list_models(&self, c: &ProviderConfig, key: Option<&ApiKey>) -> Result<Vec<String>, AiError>;
    fn build(&self, c: &ProviderConfig, key: Option<ApiKey>) -> Result<Arc<dyn TextModel>, AiError>;
    /// Looks at the login shell's environment again: an agent may have been installed.
    fn forget_environment(&self) {}
}

/// The real providers and agents.
pub struct SystemAi;

impl AiBackend for SystemAi {
    fn agent_status(&self, c: &CliConfig) -> AgentStatus {
        cli::status(c)
    }
    fn agent_models(&self, c: &CliConfig) -> Vec<AgentModel> {
        cli::agent_models(c)
    }
    fn list_models(&self, c: &ProviderConfig, key: Option<&ApiKey>) -> Result<Vec<String>, AiError> {
        tmee_ai::list_models(c, key)
    }
    fn build(&self, c: &ProviderConfig, key: Option<ApiKey>) -> Result<Arc<dyn TextModel>, AiError> {
        tmee_ai::build(c, key)
    }
    fn forget_environment(&self) {
        cli::forget_environment();
    }
}

#[derive(Clone)]
pub struct Ai {
    pub backend: Arc<dyn AiBackend>,
    pub keys: Arc<dyn KeyStore>,
}

impl Ai {
    /// The provider's saved key; `None` for agents, which never get one.
    pub fn key(&self, c: &ProviderConfig) -> Result<Option<ApiKey>, AiError> {
        if c.kind == ProviderKind::Cli { Ok(None) } else { self.keys.get(&c.id).map_err(AiError::Failed) }
    }

    /// The model to ask, with its saved key.
    pub fn model(&self, c: &ProviderConfig) -> Result<Arc<dyn TextModel>, AiError> {
        self.backend.build(c, self.key(c)?)
    }
}

/// The host in `url`, and whether it is this Mac.
pub fn host(url: &str) -> (String, bool) {
    let host = url.split("://").nth(1).unwrap_or(url).split('/').next().unwrap_or_default().to_string();
    let here = !host.is_empty() && !url.starts_with("https") && !sends_key_in_clear(url);
    (host, here)
}

/// One sentence on where a summary by this provider sends the transcript.
pub fn destination(p: &ProviderConfig) -> String {
    let url = p.cli.as_ref().map_or(p.base_url.as_str(), |c| c.base_url.as_deref().unwrap_or_default());
    let (host, here) = host(url);
    if here && p.cli.is_none() {
        // What it does with the text is its own business: some models of Ollama run elsewhere.
        return trf!("Sends the transcript text to {name} on this Mac.", name = p.name);
    }
    // Named when it is not the provider's own address.
    if host.is_empty() || default_base_url(p) == Some(url) {
        trf!("Sends the transcript text to {name}. Audio stays on this Mac.", name = p.name)
    } else {
        trf!("Sends the transcript text to {name} at {host}. Audio stays on this Mac.", name = p.name, host = host)
    }
}

/// Asks for one word, to see whether the settings work.
pub fn try_out(model: &dyn TextModel, cancel: &Cancel) -> Result<(), AiError> {
    // Room for models that think first.
    let request = Request { system: "Answer with one word.".into(), user: "Say OK.".into(), max_output_tokens: 1000 };
    match model.generate(&request, cancel, &mut |_| {}) {
        // It answered, only at length.
        Ok(_) | Err(AiError::Cut(_)) => Ok(()),
        Err(e) => Err(e),
    }
}

/// Fakes for tests of the windows.
#[cfg(test)]
pub(crate) mod test_support {
    use std::collections::HashMap;
    use std::path::PathBuf;
    use std::sync::Mutex;

    use tmee_ai::cli::{AgentId, SignIn};
    use tmee_ai::fake::FakeModel;

    use super::*;
    use crate::keychain::MemoryKeys;

    #[derive(Default)]
    pub struct FakeAi {
        pub status: Mutex<HashMap<AgentId, AgentStatus>>,
        pub models: Vec<String>,
        /// What the next `build` gives; "OK" once they are used up.
        pub next: Mutex<Vec<Result<Arc<FakeModel>, AiError>>>,
        /// The providers and keys that were built.
        pub built: Mutex<Vec<(ProviderConfig, Option<ApiKey>)>>,
    }

    struct Shared(Arc<FakeModel>);

    impl TextModel for Shared {
        fn name(&self) -> String {
            self.0.name()
        }
        fn generate(&self, r: &Request, c: &Cancel, f: &mut dyn FnMut(&str)) -> Result<tmee_ai::Completion, AiError> {
            self.0.generate(r, c, f)
        }
    }

    impl AiBackend for FakeAi {
        fn agent_status(&self, c: &CliConfig) -> AgentStatus {
            self.status.lock().unwrap().get(&c.agent).cloned().unwrap_or(AgentStatus { program: None, sign_in: SignIn::Unknown })
        }
        fn agent_models(&self, _: &CliConfig) -> Vec<AgentModel> {
            vec![AgentModel { id: "sonnet".into(), label: "Sonnet 5.5".into(), is_default: false, efforts: vec!["low".into(), "medium".into()] }]
        }
        fn list_models(&self, _: &ProviderConfig, _: Option<&ApiKey>) -> Result<Vec<String>, AiError> {
            Ok(self.models.clone())
        }
        fn build(&self, c: &ProviderConfig, key: Option<ApiKey>) -> Result<Arc<dyn TextModel>, AiError> {
            self.built.lock().unwrap().push((c.clone(), key));
            let mut next = self.next.lock().unwrap();
            let model = if next.is_empty() { Arc::new(FakeModel::answering(&["OK"])) } else { next.remove(0)? };
            Ok(Arc::new(Shared(model)))
        }
    }

    pub fn installed(sign_in: SignIn) -> AgentStatus {
        AgentStatus { program: Some(PathBuf::from("/bin/agent")), sign_in }
    }

    pub fn ai(backend: &Arc<FakeAi>) -> Ai {
        Ai { backend: backend.clone(), keys: Arc::new(MemoryKeys::default()) }
    }
}

#[cfg(test)]
mod tests {
    use tmee_ai::cli::AgentId;

    use super::*;

    #[test]
    fn the_destination_is_named() {
        let mut p = tmee_ai::presets().into_iter().find(|p| p.id == "openai").unwrap();
        assert_eq!(destination(&p), "Sends the transcript text to OpenAI. Audio stays on this Mac.");
        p.base_url = String::new();
        assert_eq!(destination(&p), "Sends the transcript text to OpenAI. Audio stays on this Mac.");
        p.base_url = "https://ai.example.com/v1".into();
        assert_eq!(destination(&p), "Sends the transcript text to OpenAI at ai.example.com. Audio stays on this Mac.");
        let ollama = tmee_ai::presets().into_iter().find(|p| p.id == "ollama").unwrap();
        assert_eq!(destination(&ollama), "Sends the transcript text to Ollama on this Mac.");
        p.base_url = "http://192.168.1.9:8000/v1".into();
        assert!(destination(&p).contains("at 192.168.1.9:8000"));
        let agent = ProviderConfig { id: "claude".into(), kind: ProviderKind::Cli, name: "Claude Code".into(), base_url: String::new(), model: String::new(), cli: Some(CliConfig::new(AgentId::Claude)) };
        assert_eq!(destination(&agent), "Sends the transcript text to Claude Code. Audio stays on this Mac.");
    }
}
