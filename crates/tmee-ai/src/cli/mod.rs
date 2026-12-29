//! CLI agents, used with the plan the user already pays for.
//!
//! Tmee runs the vendor's own CLI, which is signed in with that plan. It never reads the CLI's
//! credentials, and it takes API keys out of the child's environment, so that a run is never billed
//! to an API account by surprise. The approach follows Orca (github.com/stablyai/orca, MIT).

mod env;
mod models;
mod output;
mod runner;
mod sign_in;
mod spec;
#[cfg(test)]
mod tests;

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

pub use self::env::forget_environment;
use self::env::Env;
use self::output::{Failure, Reader};
use self::runner::{Job, Output, Stop};
use self::spec::{Skip, arguments};
pub use self::spec::{AgentSpec, spec, specs};
use crate::provider::ProviderKind;
use crate::{AiError, Cancel, Completion, Request, TextModel, normalize_base_url};
use tmee_l10n::tr;

const RUN_TIMEOUT: Duration = Duration::from_secs(600);
const PROBE_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentId {
    Claude,
    Codex,
    Antigravity,
    Cursor,
    Custom,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CliConfig {
    pub agent: AgentId,
    /// Empty: the CLI's own default.
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub effort: Option<String>,
    /// Used instead of the binary Tmee finds.
    #[serde(default)]
    pub program: Option<String>,
    /// Never taken from the environment, only from here.
    #[serde(default)]
    pub base_url: Option<String>,
    /// The command line of `AgentId::Custom`.
    #[serde(default)]
    pub custom_command: Option<String>,
}

impl CliConfig {
    pub fn new(agent: AgentId) -> Self {
        CliConfig { agent, model: spec(agent).default_model.into(), effort: None, program: None, base_url: None, custom_command: None }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SignIn {
    Subscription { plan: Option<String> },
    /// Signed in, but runs are billed to an API account.
    ApiBilling,
    SignedOut,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentStatus {
    /// `None`: not installed.
    pub program: Option<PathBuf>,
    pub sign_in: SignIn,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentModel {
    pub id: String,
    pub label: String,
    /// What the CLI uses when it is not told.
    pub is_default: bool,
    pub efforts: Vec<String>,
}

/// Whether the agent is installed and signed in. Blocks for up to 10 seconds; asks no model.
pub fn status(c: &CliConfig) -> AgentStatus {
    status_in(c, &Env::login())
}

fn status_in(c: &CliConfig, env: &Env) -> AgentStatus {
    let Ok((program, _)) = command(c, env) else { return AgentStatus { program: None, sign_in: SignIn::Unknown } };
    let sign_in = sign_in::check(c.agent, &program, &env.for_agent(c));
    AgentStatus { program: Some(program), sign_in }
}

/// The models the agent offers: as listed by the CLI, else the ones Tmee knows. Blocks; asks no model.
pub fn agent_models(c: &CliConfig) -> Vec<AgentModel> {
    models_in(c, &Env::login())
}

fn models_in(c: &CliConfig, env: &Env) -> Vec<AgentModel> {
    let listed = command(c, env).map(|(program, _)| models::list(c.agent, &program, &env.for_agent(c))).unwrap_or_default();
    if listed.is_empty() { models::known(c.agent) } else { listed }
}

/// The executable: the user's own choice if there is one, else the first in the login shell's PATH
/// or in a directory where installers put it.
fn find_program(binary: &str, own: Option<&str>, env: &Env) -> Option<PathBuf> {
    let home = PathBuf::from(env.get("HOME").unwrap_or("/"));
    let is_program = |p: &Path| {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    };
    let name = own.map(str::trim).filter(|p| !p.is_empty()).unwrap_or(binary);
    if name.contains('/') {
        let path = name.strip_prefix("~/").map_or_else(|| PathBuf::from(name), |rest| home.join(rest));
        return Some(path).filter(|p| is_program(p));
    }
    env.search_path().into_iter().map(|dir| dir.join(name)).find(|p| is_program(p))
}

/// The program and the arguments that the user gave with it.
fn command(c: &CliConfig, env: &Env) -> Result<(PathBuf, Vec<String>), AiError> {
    let spec = spec(c.agent);
    if c.agent != AgentId::Custom {
        let missing = || AiError::NotConfigured(trf!("{name} isn't installed. Get it at {url}, then try again.", name = spec.label, url = spec.install_url));
        return Ok((find_program(spec.binary, c.program.as_deref(), env).ok_or_else(missing)?, Vec::new()));
    }
    let line = c.custom_command.as_deref().unwrap_or_default();
    let mut words = split_words(line).ok_or_else(|| AiError::NotConfigured(tr("A quote in the custom command is not closed. Fix it in Settings.").into()))?;
    if words.is_empty() {
        return Err(AiError::NotConfigured(tr("Enter the command to run in Settings.").into()));
    }
    let name = words.remove(0);
    let program = find_program(&name, None, env).ok_or_else(|| AiError::NotConfigured(trf!("There is no program “{name}”. Check the command in Settings.", name = name)))?;
    Ok((program, words))
}

/// Splits a command line at spaces, honouring quotes and backslashes. Nothing else is special.
fn split_words(line: &str) -> Option<Vec<String>> {
    let mut words = Vec::new();
    let mut word: Option<String> = None;
    let mut quote = None;
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (None | Some('"'), '\\') => word.get_or_insert_default().push(chars.next()?),
            (Some(_), c) => word.get_or_insert_default().push(c),
            (None, '\'' | '"') => {
                quote = Some(c);
                word.get_or_insert_default();
            }
            (None, c) if c.is_whitespace() => words.extend(word.take()),
            (None, c) => word.get_or_insert_default().push(c),
        }
    }
    words.extend(word);
    quote.is_none().then_some(words)
}

pub(crate) struct CliAgent {
    pub name: String,
    pub config: CliConfig,
    /// `None`: the login shell's. Tests bring their own.
    pub env: Option<Env>,
}

impl TextModel for CliAgent {
    fn name(&self) -> String {
        if self.config.agent == AgentId::Custom { self.name.clone() } else { spec(self.config.agent).label.into() }
    }

    fn generate(&self, req: &Request, cancel: &Cancel, on_text: &mut dyn FnMut(&str)) -> Result<Completion, AiError> {
        let mut c = self.config.clone();
        c.base_url = match c.base_url.as_deref().map(str::trim) {
            Some(url) if !url.is_empty() && spec(c.agent).takes_base_url() => {
                let kind = if c.agent == AgentId::Claude { ProviderKind::Anthropic } else { ProviderKind::OpenAi };
                Some(normalize_base_url(kind, url)?)
            }
            _ => None,
        };
        let env = self.env.clone().unwrap_or_else(Env::login);
        let (program, words) = command(&c, &env)?;
        let env = env.for_agent(&c);
        let probe = |args: &[&str]| {
            let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
            let job = Job { program: &program, args: &args, env: &env, stdin: Vec::new(), hold_stdin: false, timeout: PROBE_TIMEOUT, max_output: runner::MAX_TEXT };
            runner::run(&job, cancel, &mut |_| false).map_err(|s| self.stopped(s))
        };

        let mut servers = Vec::new();
        match c.agent {
            AgentId::Codex => {
                // Its MCP servers are tools, which a transcript must not be able to reach.
                let mut args = spec::CODEX_NO_PLUGINS.to_vec();
                args.extend(["mcp", "list", "--json"]);
                servers = models::codex_servers(&probe(&args)?.stdout)
                    .ok_or_else(|| AiError::Failed(tr("Codex could not be started without its tools. Update it, then try again.").into()))?;
            }
            AgentId::Antigravity => {
                let help = probe(&["--help"])?;
                let text = format!("{}\n{}", String::from_utf8_lossy(&help.stdout), help.stderr);
                if !text.lines().any(|l| l.trim_start().starts_with("--settings")) {
                    return Err(AiError::Failed(tr("This version of Antigravity cannot run without tools. Update it, then try again.").into()));
                }
            }
            _ => {}
        }

        let prompt = format!("{}\n\n{}", req.system, req.user);
        let stdin = if c.agent == AgentId::Antigravity { spec::antigravity_input(&prompt) } else { prompt };
        let mut skip = Skip::default();
        loop {
            let args = if c.agent == AgentId::Custom { words.clone() } else { arguments(&c, &skip, &servers) };
            let mut reader = Reader::new(c.agent);
            let job = Job {
                program: &program,
                args: &args,
                env: &env,
                stdin: stdin.clone().into_bytes(),
                hold_stdin: false,
                timeout: RUN_TIMEOUT,
                max_output: if reader.is_events() { runner::MAX_EVENTS } else { runner::MAX_TEXT },
            };
            let out = runner::run(&job, cancel, &mut |bytes| {
                reader.push(bytes, on_text);
                false
            })
            .map_err(|s| self.stopped(s))?;
            match reader.finish(&out, on_text) {
                Ok((text, model)) => return Ok(Completion { text, model: model.unwrap_or_else(|| c.model.clone()) }),
                Err(f) if skip.learn(&c, &f) => continue,
                Err(f) => return Err(self.failure(&c, f, &program, &env, &out)),
            }
        }
    }
}

impl CliAgent {
    fn stopped(&self, s: Stop) -> AiError {
        let name = self.name();
        match s {
            Stop::Cancelled => AiError::Cancelled,
            Stop::TimedOut => AiError::Failed(trf!("{name} took too long and was stopped. Try again.", name = name)),
            Stop::TooMuch => AiError::Failed(trf!("{name} wrote far more than a summary and was stopped.", name = name)),
            Stop::Io(e) => AiError::Failed(trf!("{name} could not be started: {error}", name = name, error = e)),
        }
    }

    fn failure(&self, c: &CliConfig, f: Failure, program: &Path, env: &Env, out: &Output) -> AiError {
        let spec = spec(c.agent);
        let name = self.name();
        if f.is_limit() && c.agent != AgentId::Custom {
            let next = match f.resets_at {
                Some(at) => trf!("It resets {when}.", when = output::reset_time(at)),
                None => tr("Try again later or choose another provider.").into(),
            };
            return AiError::Quota(trf!("You've reached your {account} plan's limit. {next}", account = spec.account, next = next));
        }
        if f.is_signed_out() || out.code != Some(0) && !spec.sign_in_command.is_empty() && sign_in::check(c.agent, program, env) == SignIn::SignedOut {
            return AiError::Auth(if spec.sign_in_command.is_empty() {
                trf!("{name} isn't signed in.", name = name)
            } else {
                trf!("{name} isn't signed in. Run “{command}” in Terminal, then try again.", name = name, command = spec.sign_in_command)
            });
        }
        if f.is_too_long() {
            return AiError::TooLong(trf!("This meeting is too long for {name}. Choose a model with a larger context.", name = name));
        }
        if f.is_unknown_model(&c.model) {
            return AiError::UnknownModel(trf!("{name} has no model called “{model}”. Choose another one in Settings.", name = name, model = c.model));
        }
        AiError::Failed(match f.said() {
            Some(said) => trf!("{name} stopped with an error. It said: {said}", name = name, said = said),
            None => trf!("{name} stopped without an answer. Try again.", name = name),
        })
    }
}
