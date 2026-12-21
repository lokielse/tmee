//! CLI agents, used with the plan the user already pays for.

use serde::{Deserialize, Serialize};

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
    #[serde(default)]
    pub base_url: Option<String>,
    /// The command line of `AgentId::Custom`.
    #[serde(default)]
    pub custom_command: Option<String>,
}
