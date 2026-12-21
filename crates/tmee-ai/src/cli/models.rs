//! The models an agent offers, asked without a model turn.

use std::path::Path;
use std::time::Duration;

use serde_json::{Value, json};

use super::env::Env;
use super::output::{Lines, strip_controls};
use super::runner::{self, Job};
use super::{AgentId, AgentModel};
use crate::Cancel;

const TIMEOUT: Duration = Duration::from_secs(15);

/// For when the CLI cannot list them. Aliases, which follow the newest version.
pub(crate) fn known(agent: AgentId) -> Vec<AgentModel> {
    let models: &[(&str, &str)] = match agent {
        AgentId::Claude => &[("sonnet", "Sonnet"), ("opus", "Opus"), ("haiku", "Haiku")],
        AgentId::Cursor => &[("auto", "Auto")],
        _ => &[],
    };
    models.iter().map(|(id, label)| AgentModel { id: (*id).into(), label: (*label).into(), is_default: false, efforts: Vec::new() }).collect()
}

/// Empty when it cannot tell.
pub(crate) fn list(agent: AgentId, program: &Path, env: &Env) -> Vec<AgentModel> {
    let run = |args: &[&str], stdin: String, hold: bool, done: &mut dyn FnMut(&[u8]) -> bool| {
        let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
        let job = Job { program, args: &args, env, stdin: stdin.into_bytes(), hold_stdin: hold, timeout: TIMEOUT, max_output: runner::MAX_TEXT };
        runner::run(&job, &Cancel::default(), done).ok().map(|o| strip_controls(&String::from_utf8_lossy(&o.stdout)))
    };
    // Waits for one JSON line, then ends the agent.
    let ask = |args: &[&str], stdin: String, is_answer: &dyn Fn(&Value) -> bool| {
        let (mut lines, mut answer) = (Lines::default(), None);
        run(args, stdin, true, &mut |bytes| {
            answer = lines.push(bytes).into_iter().find(is_answer);
            answer.is_some()
        });
        answer.unwrap_or_default()
    };
    match agent {
        AgentId::Claude => {
            let request = json!({"type": "control_request", "request_id": "tmee-models", "request": {"subtype": "list_models"}});
            let args = ["-p", "--input-format", "stream-json", "--output-format", "stream-json", "--verbose", "--strict-mcp-config", "--settings", r#"{"disableAllHooks":true}"#];
            claude(&ask(&args, format!("{request}\n"), &|v| v["type"] == "control_response"))
        }
        AgentId::Codex => {
            let version = env!("CARGO_PKG_VERSION");
            let requests = [
                json!({"id": 1, "method": "initialize", "params": {"clientInfo": {"name": "tmee", "title": "Tmee", "version": version}}}),
                json!({"method": "initialized"}),
                json!({"id": 2, "method": "model/list", "params": {}}),
            ];
            codex(&ask(&["app-server"], requests.map(|r| format!("{r}\n")).concat(), &|v| v["id"] == 2))
        }
        AgentId::Antigravity => antigravity(&run(&["models"], String::new(), false, &mut |_| false).unwrap_or_default()),
        AgentId::Cursor => cursor(&run(&["--list-models"], String::new(), false, &mut |_| false).unwrap_or_default()),
        AgentId::Custom => Vec::new(),
    }
}

fn string(v: &Value) -> String {
    v.as_str().unwrap_or_default().into()
}

fn claude(v: &Value) -> Vec<AgentModel> {
    let Some(rows) = v["response"]["response"]["models"].as_array() else { return Vec::new() };
    // "default" is not a model of its own but says which one it is.
    let default = rows.iter().find(|r| r["value"] == "default").map(|r| string(&r["resolvedModel"])).unwrap_or_default();
    let mut models: Vec<AgentModel> = Vec::new();
    for r in rows.iter().filter(|r| r["value"] != "default") {
        let id = string(&r["value"]);
        if id.is_empty() || models.iter().any(|m| m.id == id) {
            continue;
        }
        let label = Some(string(&r["displayName"])).filter(|l| !l.is_empty()).unwrap_or_else(|| id.clone());
        let is_default = !default.is_empty() && r["resolvedModel"] == default.as_str() && models.iter().all(|m| !m.is_default);
        let efforts = r["supportedEffortLevels"].as_array().map(|e| e.iter().map(string).collect()).unwrap_or_default();
        models.push(AgentModel { id, label, is_default, efforts });
    }
    models
}

fn codex(v: &Value) -> Vec<AgentModel> {
    let Some(rows) = v["result"]["data"].as_array() else { return Vec::new() };
    rows.iter()
        .filter(|r| r["hidden"] != true)
        .filter_map(|r| {
            let id = r["model"].as_str().or(r["id"].as_str())?.to_string();
            let efforts = r["supportedReasoningEfforts"].as_array().map(|e| e.iter().filter_map(|e| e["reasoningEffort"].as_str().or(e.as_str())).map(Into::into).collect());
            Some(AgentModel { label: r["displayName"].as_str().unwrap_or(&id).into(), id, is_default: r["isDefault"] == true, efforts: efforts.unwrap_or_default() })
        })
        .collect()
}

/// Rows like `gemini-3-pro<TAB>Gemini 3 Pro`.
fn antigravity(out: &str) -> Vec<AgentModel> {
    out.lines()
        .filter_map(|l| l.trim().split_once('\t'))
        .map(|(id, label)| (id.trim(), label.trim()))
        .filter(|(id, label)| !id.is_empty() && !label.is_empty() && !id.contains(' '))
        .map(|(id, label)| AgentModel { id: id.into(), label: label.into(), is_default: false, efforts: Vec::new() })
        .collect()
}

/// Rows like `auto - Auto (current, default)`.
fn cursor(out: &str) -> Vec<AgentModel> {
    out.lines()
        .filter_map(|l| l.trim().split_once(" - "))
        .filter(|(id, _)| !id.is_empty() && !id.contains(' '))
        .map(|(id, rest)| {
            let (label, notes) = match rest.rsplit_once(" (") {
                Some((label, notes)) if notes.starts_with("current") || notes.starts_with("default") => (label, notes),
                _ => (rest, ""),
            };
            AgentModel { id: id.into(), label: label.trim().into(), is_default: notes.contains("default"), efforts: Vec::new() }
        })
        .collect()
}

/// The names in the answer to `codex mcp list --json`; `None` when it is not a list.
pub(crate) fn codex_servers(stdout: &[u8]) -> Option<Vec<String>> {
    let v: Value = serde_json::from_slice(stdout).ok()?;
    v.as_array()?.iter().map(|s| s["name"].as_str().map(Into::into)).collect()
}
