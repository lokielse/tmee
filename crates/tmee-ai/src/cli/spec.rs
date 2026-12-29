//! What each agent is called and how it is started for one answer, without tools.

use serde_json::json;

use super::output::Failure;
use super::{AgentId, CliConfig};

pub struct AgentSpec {
    pub id: AgentId,
    pub label: &'static str,
    pub binary: &'static str,
    /// The plans it runs on.
    pub plan: &'static str,
    /// Whose plan it is: "your … plan".
    pub account: &'static str,
    pub install_url: &'static str,
    pub sign_in_command: &'static str,
    /// Empty: the CLI's own default.
    pub default_model: &'static str,
}

impl AgentSpec {
    /// Whether it documents a way to use another address.
    pub fn takes_base_url(&self) -> bool {
        matches!(self.id, AgentId::Claude | AgentId::Codex)
    }
}

static SPECS: [AgentSpec; 5] = [
    AgentSpec {
        id: AgentId::Claude,
        label: "Claude Code",
        binary: "claude",
        plan: "Claude Pro or Max",
        account: "Claude",
        install_url: "https://claude.com/claude-code",
        sign_in_command: "claude auth login",
        default_model: "sonnet",
    },
    AgentSpec {
        id: AgentId::Codex,
        label: "Codex",
        binary: "codex",
        plan: "ChatGPT",
        account: "ChatGPT",
        install_url: "https://developers.openai.com/codex/cli",
        sign_in_command: "codex login",
        default_model: "",
    },
    AgentSpec {
        id: AgentId::Antigravity,
        label: "Antigravity",
        binary: "agy",
        plan: "Google AI",
        account: "Google AI",
        install_url: "https://antigravity.google",
        sign_in_command: "agy",
        default_model: "",
    },
    AgentSpec {
        id: AgentId::Cursor,
        label: "Cursor",
        binary: "cursor-agent",
        plan: "Cursor",
        account: "Cursor",
        install_url: "https://cursor.com/cli",
        sign_in_command: "cursor-agent login",
        default_model: "auto",
    },
    AgentSpec { id: AgentId::Custom, label: t!("Custom command"), binary: "", plan: "", account: "", install_url: "", sign_in_command: "", default_model: "" },
];

pub fn specs() -> &'static [AgentSpec] {
    &SPECS
}

pub fn spec(id: AgentId) -> &'static AgentSpec {
    SPECS.iter().find(|s| s.id == id).unwrap_or(&SPECS[0])
}

pub(crate) const CODEX_NO_PLUGINS: [&str; 4] = ["-c", "features.plugins=false", "-c", "features.apps=false"];

/// The read-only sandbox still lets commands read every file, so there are no commands. From
/// codex-rs/features and codex-rs/core/config.schema.json.
const CODEX_NO_TOOLS: [&str; 8] =
    ["-c", "features.shell_tool=false", "-c", "features.unified_exec=false", "-c", "features.view_image=false", "-c", "web_search=\"disabled\""];

/// Options that this version of the CLI turned out not to take. What switches tools off is never
/// among them without a replacement.
#[derive(Default)]
pub(crate) struct Skip {
    safe_mode: bool,
    effort: bool,
    persistence: bool,
    strict_mcp: bool,
    trust: bool,
    model: bool,
}

impl Skip {
    /// Notes the option that made the run fail. `false`: nothing to try again without.
    pub fn learn(&mut self, c: &CliConfig, f: &Failure) -> bool {
        let unknown = |option: &str| f.mentions(&format!("unknown option '{option}'"));
        let flag = match c.agent {
            AgentId::Claude if unknown("--safe-mode") => &mut self.safe_mode,
            AgentId::Claude if unknown("--effort") => &mut self.effort,
            AgentId::Claude if unknown("--no-session-persistence") => &mut self.persistence,
            AgentId::Claude if f.mentions("cannot use --strict-mcp-config when an enterprise MCP config is present") => &mut self.strict_mcp,
            AgentId::Cursor if unknown("--trust") => &mut self.trust,
            // A stale choice, or one of another account.
            AgentId::Codex if !c.model.is_empty() && f.is_unknown_model(&c.model) => &mut self.model,
            _ => return false,
        };
        !std::mem::replace(flag, true)
    }
}

/// The arguments for one answer to a prompt on stdin. `servers`: the MCP servers Codex knows.
pub(crate) fn arguments(c: &CliConfig, skip: &Skip, servers: &[String]) -> Vec<String> {
    let mut a: Vec<String> = Vec::new();
    let mut add = |args: &[&str]| a.extend(args.iter().map(|s| s.to_string()));
    let model = Some(c.model.trim()).filter(|m| !m.is_empty() && !skip.model);
    let effort = c.effort.as_deref().map(str::trim).filter(|e| !e.is_empty() && !skip.effort && !skip.model);
    match c.agent {
        AgentId::Claude => {
            add(&["-p"]);
            if !skip.persistence {
                add(&["--no-session-persistence"]);
            }
            add(&["--output-format", "stream-json", "--verbose", "--include-partial-messages"]);
            if let Some(m) = model {
                add(&["--model", m]);
            }
            add(&["--tools", "", "--permission-mode", "dontAsk"]);
            // `--tools` is about built-in tools only.
            if skip.strict_mcp { add(&["--disallowedTools", "mcp__*"]) } else { add(&["--strict-mcp-config"]) }
            if skip.safe_mode { add(&["--settings", r#"{"disableAllHooks":true}"#]) } else { add(&["--safe-mode"]) }
            if let Some(e) = effort {
                add(&["--effort", e]);
            }
        }
        AgentId::Codex => {
            add(&["exec", "--ephemeral", "--skip-git-repo-check", "-s", "read-only"]);
            if let Some(m) = model {
                add(&["--model", m]);
            }
            if let Some(e) = effort {
                add(&["-c", &format!("model_reasoning_effort={e}")]);
            }
            if let Some(url) = &c.base_url {
                // From codex-rs/core/config.schema.json: "Base URL override for the built-in `openai` model provider."
                add(&["-c", &format!("openai_base_url={}", json!(url.trim().trim_end_matches('/')))]);
            }
            add(&CODEX_NO_TOOLS);
            add(&CODEX_NO_PLUGINS);
            let off: Vec<String> = servers.iter().map(|s| format!("{}={{enabled=false}}", json!(s))).collect();
            add(&["-c", &format!("mcp_servers={{{}}}", off.join(","))]);
        }
        AgentId::Antigravity => {
            let deny = ["read_file", "write_file", "command", "mcp", "read_url", "execute_url", "unsandboxed"].map(|t| format!("{t}(*)"));
            let settings = json!({
                "toolPermission": "strict",
                "allowNonWorkspaceAccess": false,
                "permissions": {"allow": [], "ask": [], "deny": deny},
            });
            add(&["--print=", "--input-format=stream-json", "--output-format=stream-json", "--sandbox", "--settings", &settings.to_string()]);
            if let Some(m) = model {
                add(&["--model", m]);
            }
        }
        AgentId::Cursor => {
            add(&["--print", "--mode", "ask"]);
            if !skip.trust {
                add(&["--trust"]);
            }
            add(&["--output-format", "text"]);
            if let Some(m) = model {
                add(&["--model", m]);
            }
        }
        AgentId::Custom => {}
    }
    a
}

/// The prompt as Antigravity reads it with `--input-format=stream-json`.
pub(crate) fn antigravity_input(prompt: &str) -> String {
    let event = json!({"event": "user", "message": {"role": "user", "content": [{"type": "text", "text": prompt}]}});
    format!("{event}\n")
}
