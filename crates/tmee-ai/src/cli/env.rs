//! The environment agents run in: the login shell's, without what does not belong to them.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use super::runner::{self, Job};
use super::{AgentId, CliConfig};
use crate::Cancel;

/// Marks a session of an agent that started Tmee (or its terminal). A new agent is not part of it.
const PARENT_SESSION: &[&str] = &[
    "CLAUDECODE",
    "CLAUDE_CODE_CHILD_SESSION",
    "CLAUDE_CODE_SESSION_ID",
    "CLAUDE_CODE_BRIDGE_SESSION_ID",
    "CLAUDE_CODE_HOST_SESSION_ID",
    "CLAUDE_CODE_SESSION_ATTENDED",
    "CLAUDE_CODE_MESSAGING_SOCKET",
    "CLAUDE_CODE_MESSAGING_TOKEN",
    "CLAUDE_CODE_EXECPATH",
    "CLAUDE_CODE_ENTRYPOINT",
    "CLAUDE_CODE_DESKTOP_APP_VERSION",
    "CLAUDE_EFFORT",
    "CLAUDE_PID",
    "CLAUDE_AGENT_SDK_VERSION",
    "CODEX_THREAD_ID",
    "CODEX_SESSION_ID",
    "CODEX_TOOL_CALL_ID",
    "CODEX_VERSION",
    "CODEX_CI",
    "CODEX_PERMISSION_PROFILE",
    "CODEX_APPLY_PATCH_PRESERVE_LINE_ENDINGS",
    "CODEX_PLUGIN_METRICS_OUTPUT",
];

/// Would bill an API account instead of the plan, or send the plan's sign-in to another address.
const API_BILLING: &[&str] = &[
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "ANTHROPIC_BASE_URL",
    "ANTHROPIC_CUSTOM_HEADERS",
    "CLAUDE_CODE_USE_BEDROCK",
    "CLAUDE_CODE_USE_VERTEX",
    "CLAUDE_CODE_USE_FOUNDRY",
    "OPENAI_API_KEY",
    "OPENAI_BASE_URL",
    "CODEX_API_KEY",
    "GEMINI_API_KEY",
    "GOOGLE_API_KEY",
    "GOOGLE_GENAI_USE_VERTEXAI",
    "CURSOR_API_KEY",
];

const MARK: &str = "__tmee_env__";
const SHELL_TIMEOUT: Duration = Duration::from_secs(5);

/// Has no `Debug`: it holds secrets.
#[derive(Clone)]
pub(crate) struct Env(BTreeMap<String, String>);

static LOGIN: Mutex<Option<Env>> = Mutex::new(None);

/// Reads the login shell's environment again at the next use, e.g. after an agent was installed.
pub fn forget_environment() {
    *LOGIN.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

impl Env {
    #[cfg(test)]
    pub fn new<'a>(vars: impl IntoIterator<Item = (&'a str, &'a str)>) -> Self {
        Env(vars.into_iter().map(|(k, v)| (k.into(), v.into())).collect())
    }

    fn own() -> Self {
        Env(std::env::vars_os().filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?))).collect())
    }

    /// The login shell's environment, read once. An app started from the Finder has almost none.
    pub fn login() -> Self {
        let mut cached = LOGIN.lock().unwrap_or_else(|e| e.into_inner());
        cached
            .get_or_insert_with(|| {
                let shell = std::env::var_os("SHELL").map_or_else(|| PathBuf::from("/bin/zsh"), PathBuf::from);
                Env::from_shell(&shell, SHELL_TIMEOUT).unwrap_or_else(Env::own)
            })
            .clone()
    }

    /// Interactive, because many installers extend PATH in the file for interactive shells.
    pub fn from_shell(shell: &Path, timeout: Duration) -> Option<Self> {
        let script = format!("printf '{MARK}\\0'; /usr/bin/env -0; printf '{MARK}\\0'");
        let job = Job { program: shell, args: &["-ilc".into(), script], env: &Env::own(), stdin: Vec::new(), hold_stdin: false, timeout, max_output: runner::MAX_TEXT };
        let out = runner::run(&job, &Cancel::default(), &mut |_| false).ok()?;
        let text = String::from_utf8_lossy(&out.stdout);
        // Startup files may print before the first mark.
        let mut parts = text.split('\0').skip_while(|p| !p.ends_with(MARK)).skip(1);
        let vars: BTreeMap<_, _> = parts.by_ref().take_while(|p| !p.ends_with(MARK)).filter_map(|p| p.split_once('=')).map(|(k, v)| (k.into(), v.into())).collect();
        vars.contains_key("PATH").then_some(Env(vars))
    }

    pub fn get(&self, name: &str) -> Option<&str> {
        self.0.get(name).map(String::as_str)
    }

    pub fn set(&mut self, name: &str, value: &str) {
        self.0.insert(name.into(), value.into());
    }

    pub fn iter(&self) -> impl Iterator<Item = (&String, &String)> {
        self.0.iter()
    }

    /// PATH, and where installers put agents without telling the shell.
    pub fn search_path(&self) -> Vec<PathBuf> {
        let mut dirs: Vec<PathBuf> = std::env::split_paths(self.get("PATH").unwrap_or_default()).filter(|d| d.is_absolute()).collect();
        let home = PathBuf::from(self.get("HOME").unwrap_or("/"));
        for dir in [home.join(".local/bin"), "/opt/homebrew/bin".into(), "/usr/local/bin".into(), home.join(".npm-global/bin"), home.join(".bun/bin")] {
            if !dirs.contains(&dir) {
                dirs.push(dir);
            }
        }
        dirs
    }

    /// What this agent gets to see.
    pub fn for_agent(&self, c: &CliConfig) -> Env {
        let mut env = self.clone();
        // Agents that are scripts look for their interpreter there too.
        if let Ok(path) = std::env::join_paths(self.search_path()) {
            env.set("PATH", &path.to_string_lossy());
        }
        for name in PARENT_SESSION {
            env.0.remove(*name);
        }
        if c.agent != AgentId::Custom {
            for name in API_BILLING {
                env.0.remove(*name);
            }
        }
        if let (AgentId::Claude, Some(url)) = (c.agent, &c.base_url) {
            env.set("ANTHROPIC_BASE_URL", url);
        }
        env
    }
}
