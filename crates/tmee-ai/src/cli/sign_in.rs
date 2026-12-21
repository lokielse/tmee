//! Whether an agent is signed in, as told by its own CLI. What it prints is never logged or kept:
//! it holds the user's email address.

use std::path::Path;

use serde_json::Value;

use super::env::Env;
use super::output::strip_controls;
use super::runner::{self, Job};
use super::{AgentId, PROBE_TIMEOUT, SignIn};
use crate::Cancel;

pub(crate) fn check(agent: AgentId, program: &Path, env: &Env) -> SignIn {
    let args = match agent {
        AgentId::Claude => ["auth".to_string(), "status".into()],
        AgentId::Codex => ["login".to_string(), "status".into()],
        _ => return SignIn::Unknown,
    };
    let job = Job { program, args: &args, env, stdin: Vec::new(), hold_stdin: false, timeout: PROBE_TIMEOUT, max_output: runner::MAX_TEXT };
    let Ok(out) = runner::run(&job, &Cancel::default(), &mut |_| false) else { return SignIn::Unknown };
    let stdout = String::from_utf8_lossy(&out.stdout);
    if agent == AgentId::Claude {
        let Ok(v) = serde_json::from_str::<Value>(&stdout) else { return SignIn::Unknown };
        return match (v["loggedIn"].as_bool(), v["authMethod"].as_str()) {
            (Some(false), _) => SignIn::SignedOut,
            (Some(true), Some("claude.ai")) => SignIn::Subscription { plan: v["subscriptionType"].as_str().map(Into::into) },
            (Some(true), _) => SignIn::ApiBilling,
            _ => SignIn::Unknown,
        };
    }
    let said = strip_controls(&format!("{stdout}\n{}", out.stderr)).to_lowercase();
    if out.code != Some(0) {
        SignIn::SignedOut
    } else if said.contains("chatgpt") {
        SignIn::Subscription { plan: None }
    } else if said.contains("api key") {
        SignIn::ApiBilling
    } else {
        SignIn::Unknown
    }
}
