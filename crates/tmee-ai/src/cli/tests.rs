//! The agents against shell scripts that stand in for the real CLIs.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use super::env::Env;
use super::spec::{Skip, arguments};
use super::*;
use crate::{AiError, Cancel, Completion, Request, TextModel};

struct Machine {
    dir: tempfile::TempDir,
    env: Env,
}

impl Machine {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().display().to_string();
        Machine { env: Env::new([("HOME", home.as_str()), ("PATH", "/usr/bin:/bin")]), dir }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    /// Puts an executable script at `name`. `$D` is the machine's directory.
    fn script(&self, name: &str, body: &str) -> PathBuf {
        let p = self.path(name);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, format!("#!/bin/sh\nD='{}'\n{body}\n", self.dir.path().display())).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        p
    }

    fn read(&self, name: &str) -> String {
        std::fs::read_to_string(self.path(name)).unwrap_or_default()
    }

    fn agent(&self, config: CliConfig) -> CliAgent {
        CliAgent { name: "Agent".into(), config, env: Some(self.env.clone()) }
    }

    fn run(&self, config: CliConfig) -> (Result<Completion, AiError>, Vec<String>) {
        let mut pieces = Vec::new();
        let r = self.agent(config).generate(&request(), &Cancel::default(), &mut |t| pieces.push(t.into()));
        (r, pieces)
    }

    /// An agent whose binary is a script in `~/.local/bin`.
    fn run_script(&self, agent: AgentId, body: &str) -> (Result<Completion, AiError>, Vec<String>) {
        self.script(&format!(".local/bin/{}", spec(agent).binary), body);
        self.run(CliConfig::new(agent))
    }
}

fn request() -> Request {
    Request { system: "Be brief.".into(), user: "Hello 会议".into(), max_output_tokens: 16_000 }
}

fn config(agent: AgentId, model: &str, effort: Option<&str>) -> CliConfig {
    CliConfig { model: model.into(), effort: effort.map(Into::into), ..CliConfig::new(agent) }
}

const CLAUDE_OK: &str = r#"cat >/dev/null
echo '{"type":"system","subtype":"init","model":"claude-sonnet-5-5"}'
echo '{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"thinking_delta","thinking":"hm"}}}'
echo '{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"Hel"}}}'
echo '{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"lo"}}}'
echo '{"type":"result","subtype":"success","is_error":false,"result":"Hello"}'"#;

#[test]
fn each_agent_gets_its_exact_command() {
    let args = |c: &CliConfig| arguments(c, &Skip::default(), &[]).join(" ");
    for (c, expected) in [
        (
            config(AgentId::Claude, "sonnet", Some("low")),
            "-p --no-session-persistence --output-format stream-json --verbose --include-partial-messages --model sonnet --tools  --permission-mode dontAsk --strict-mcp-config --safe-mode --effort low",
        ),
        (
            config(AgentId::Claude, "", None),
            "-p --no-session-persistence --output-format stream-json --verbose --include-partial-messages --tools  --permission-mode dontAsk --strict-mcp-config --safe-mode",
        ),
        (
            config(AgentId::Codex, "gpt-5.5", Some("low")),
            "exec --ephemeral --skip-git-repo-check -s read-only --model gpt-5.5 -c model_reasoning_effort=low -c features.shell_tool=false -c features.unified_exec=false -c features.view_image=false -c web_search=\"disabled\" -c features.plugins=false -c features.apps=false -c mcp_servers={}",
        ),
        (
            config(AgentId::Codex, "", None),
            "exec --ephemeral --skip-git-repo-check -s read-only -c features.shell_tool=false -c features.unified_exec=false -c features.view_image=false -c web_search=\"disabled\" -c features.plugins=false -c features.apps=false -c mcp_servers={}",
        ),
        (config(AgentId::Cursor, "auto", None), "--print --mode ask --trust --output-format text --model auto"),
        (config(AgentId::Cursor, "", None), "--print --mode ask --trust --output-format text"),
    ] {
        assert_eq!(args(&c), expected);
    }
    let servers = ["a b".to_string(), "x\"y".to_string()];
    let codex = arguments(&config(AgentId::Codex, "", None), &Skip::default(), &servers);
    for off in ["features.shell_tool=false", "features.unified_exec=false", "features.view_image=false", "web_search=\"disabled\""] {
        assert!(codex.iter().any(|a| a == off), "{off}");
    }
    assert_eq!(codex.last().unwrap(), r#"mcp_servers={"a b"={enabled=false},"x\"y"={enabled=false}}"#);

    let agy = arguments(&config(AgentId::Antigravity, "gemini-x", None), &Skip::default(), &[]);
    assert_eq!(agy[..5], ["--print=", "--input-format=stream-json", "--output-format=stream-json", "--sandbox", "--settings"]);
    assert_eq!(agy[6..], ["--model", "gemini-x"]);
    let settings: serde_json::Value = serde_json::from_str(&agy[5]).unwrap();
    assert_eq!(settings["toolPermission"], "strict");
    assert_eq!(settings["allowNonWorkspaceAccess"], false);
    assert_eq!(settings["permissions"]["allow"], serde_json::json!([]));
    assert_eq!(settings["permissions"]["ask"], serde_json::json!([]));
    for tool in ["read_file", "write_file", "command", "mcp", "read_url", "execute_url", "unsandboxed"] {
        assert!(settings["permissions"]["deny"].as_array().unwrap().contains(&format!("{tool}(*)").into()), "{tool}");
    }
}

#[test]
fn api_key_variables_never_reach_an_agent() {
    let mut m = Machine::new();
    for name in [
        "ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN", "ANTHROPIC_BASE_URL", "CLAUDE_CODE_USE_BEDROCK", "CLAUDE_CODE_USE_VERTEX",
        "OPENAI_API_KEY", "CODEX_API_KEY", "GEMINI_API_KEY", "GOOGLE_API_KEY", "CURSOR_API_KEY",
        "CLAUDE_CODE_OAUTH_TOKEN", "CLAUDE_CONFIG_DIR", "CODEX_HOME", "HTTPS_PROXY",
    ] {
        m.env.set(name, "from-the-shell");
    }
    m.run_script(AgentId::Claude, &format!("env > $D/env\n{CLAUDE_OK}")).0.unwrap();
    let env = m.read("env");
    let mut kept: Vec<&str> = env.lines().filter_map(|l| l.strip_suffix("=from-the-shell")).collect();
    kept.sort();
    assert_eq!(kept, ["CLAUDE_CODE_OAUTH_TOKEN", "CLAUDE_CONFIG_DIR", "CODEX_HOME", "HTTPS_PROXY"]);
}

#[test]
fn parent_session_variables_are_removed() {
    let mut m = Machine::new();
    for name in ["CLAUDECODE", "CLAUDE_CODE_SESSION_ID", "CODEX_THREAD_ID", "OPENAI_API_KEY"] {
        m.env.set(name, "parent");
    }
    m.script("mine", "env > $D/env; echo ok");
    let custom = CliConfig { custom_command: Some(m.path("mine").display().to_string()), ..CliConfig::new(AgentId::Custom) };
    m.run(custom).0.unwrap();
    // A custom command may well be meant to use a key.
    assert_eq!(m.read("env").lines().filter(|l| l.ends_with("=parent")).collect::<Vec<_>>(), ["OPENAI_API_KEY=parent"]);
}

#[test]
fn a_base_url_reaches_the_agent_only_from_settings() {
    let mut m = Machine::new();
    m.env.set("ANTHROPIC_BASE_URL", "https://shell.example.com");
    m.script(".local/bin/claude", &format!("env > $D/env\n{CLAUDE_OK}"));
    let url = Some("https://gw.example.com/anthropic/".to_string());
    m.run(CliConfig { base_url: url.clone(), ..CliConfig::new(AgentId::Claude) }).0.unwrap();
    assert!(m.read("env").contains("ANTHROPIC_BASE_URL=https://gw.example.com/anthropic\n"));

    let codex = arguments(&CliConfig { base_url: url, ..CliConfig::new(AgentId::Codex) }, &Skip::default(), &[]).join(" ");
    assert!(codex.contains(r#"-c openai_base_url="https://gw.example.com/anthropic""#), "{codex}");
    assert!(!spec(AgentId::Cursor).takes_base_url() && !spec(AgentId::Antigravity).takes_base_url());
}

#[test]
fn claude_status_tells_plan_api_and_signed_out() {
    let m = Machine::new();
    let status = |body: &str| {
        m.script(".local/bin/claude", body);
        status_in(&CliConfig::new(AgentId::Claude), &m.env).sign_in
    };
    assert_eq!(
        status(r#"[ "$*" = "auth status" ] && echo '{"loggedIn":true,"authMethod":"claude.ai","subscriptionType":"max"}'"#),
        SignIn::Subscription { plan: Some("max".into()) }
    );
    assert_eq!(status(r#"echo '{"loggedIn":true,"authMethod":"api_key"}'"#), SignIn::ApiBilling);
    assert_eq!(status(r#"echo '{"loggedIn":false,"authMethod":"none"}'; exit 1"#), SignIn::SignedOut);
    assert_eq!(status("echo what; exit 3"), SignIn::Unknown);
}

#[test]
fn codex_status_tells_plan_api_and_signed_out() {
    let m = Machine::new();
    let status = |body: &str| {
        m.script(".local/bin/codex", body);
        status_in(&CliConfig::new(AgentId::Codex), &m.env).sign_in
    };
    assert_eq!(status(r#"[ "$*" = "login status" ] && echo 'Logged in using ChatGPT' >&2"#), SignIn::Subscription { plan: None });
    assert_eq!(status("echo 'Logged in using an API key - sk-***' >&2"), SignIn::ApiBilling);
    assert_eq!(status("echo 'Not logged in' >&2; exit 1"), SignIn::SignedOut);
}

#[test]
fn status_never_exposes_the_email() {
    let m = Machine::new();
    m.script(".local/bin/claude", r#"echo '{"loggedIn":true,"authMethod":"claude.ai","email":"me@example.com","orgName":"me@example.com"}'"#);
    assert!(!format!("{:?}", status_in(&CliConfig::new(AgentId::Claude), &m.env)).contains("example.com"));
}

#[test]
fn claude_models_are_listed_without_a_turn() {
    let m = Machine::new();
    m.script(
        ".local/bin/claude",
        r#"read line; case "$line" in *list_models*) ;; *) exit 1;; esac
echo '{"type":"control_response","response":{"subtype":"success","response":{"models":[{"value":"default","resolvedModel":"claude-opus-5-5","displayName":"Default"},{"value":"opus","resolvedModel":"claude-opus-5-5","displayName":"Opus 5.5","supportedEffortLevels":["low","high"]},{"value":"sonnet","resolvedModel":"claude-sonnet-5-5","displayName":"Sonnet 5.5"}]}}}'"#,
    );
    let models = models_in(&CliConfig::new(AgentId::Claude), &m.env);
    assert_eq!(
        models,
        [
            AgentModel { id: "opus".into(), label: "Opus 5.5".into(), is_default: true, efforts: vec!["low".into(), "high".into()] },
            AgentModel { id: "sonnet".into(), label: "Sonnet 5.5".into(), is_default: false, efforts: vec![] },
        ]
    );
    // An old CLI that cannot list them: the known ones.
    m.script(".local/bin/claude", "exit 1");
    assert!(models_in(&CliConfig::new(AgentId::Claude), &m.env).iter().any(|m| m.id == "sonnet"));
}

#[test]
fn the_other_agents_list_their_models() {
    let m = Machine::new();
    m.script(".local/bin/cursor-agent", "echo 'Available models'; echo; echo 'auto - Auto (current, default)'; echo 'gpt-5 - GPT-5'; echo 'Tip: use --model'");
    let ids = |agent| models_in(&CliConfig::new(agent), &m.env).into_iter().map(|m| (m.id, m.label, m.is_default)).collect::<Vec<_>>();
    assert_eq!(ids(AgentId::Cursor), [("auto".into(), "Auto".into(), true), ("gpt-5".into(), "GPT-5".into(), false)]);
    m.script(".local/bin/agy", "[ \"$1\" = models ] && printf 'gemini-3-pro\\tGemini 3 Pro\\n'");
    assert_eq!(ids(AgentId::Antigravity), [("gemini-3-pro".into(), "Gemini 3 Pro".into(), false)]);
    m.script(
        ".local/bin/codex",
        r#"while read line; do case "$line" in
*'"initialize"'*) echo '{"id":1,"result":{}}';;
*model/list*) echo '{"id":2,"result":{"data":[{"id":"gpt-5.5","model":"gpt-5.5","displayName":"GPT-5.5","isDefault":true,"supportedReasoningEfforts":[{"reasoningEffort":"low"}]},{"id":"old","model":"old","displayName":"Old","hidden":true}]}}';;
esac; done"#,
    );
    assert_eq!(
        models_in(&CliConfig::new(AgentId::Codex), &m.env),
        [AgentModel { id: "gpt-5.5".into(), label: "GPT-5.5".into(), is_default: true, efforts: vec!["low".into()] }]
    );
}

#[test]
fn streams_claude_events() {
    let (r, pieces) = Machine::new().run_script(AgentId::Claude, CLAUDE_OK);
    assert_eq!(r.unwrap(), Completion { text: "Hello".into(), model: "claude-sonnet-5-5".into() });
    assert_eq!(pieces, ["Hel", "lo"]);
}

#[test]
fn plain_stdout_agents_return_the_final_text() {
    let m = Machine::new();
    let codex = r#"[ "$*" = "-c features.plugins=false -c features.apps=false mcp list --json" ] && { echo '[{"name":"github"}]'; exit; }
echo "$*" > $D/args; cat >/dev/null; echo working >&2; printf '\033[1mDone 会议\033[0m\n'"#;
    let (r, pieces) = m.run_script(AgentId::Codex, codex);
    assert_eq!(r.unwrap().text, "Done 会议");
    assert_eq!(pieces.concat(), "Done 会议");
    assert!(m.read("args").contains(r#"mcp_servers={"github"={enabled=false}}"#));
    assert_eq!(m.run_script(AgentId::Cursor, "cat >/dev/null; echo Done").0.unwrap().text, "Done");
}

#[test]
fn codex_without_a_server_list_does_not_run() {
    let m = Machine::new();
    let (r, _) = m.run_script(AgentId::Codex, "[ \"$1\" = exec ] && touch $D/ran; echo nonsense");
    assert!(matches!(r, Err(AiError::Failed(_))), "{r:?}");
    assert!(!m.path("ran").exists());
}

#[test]
fn antigravity_reads_the_result_event() {
    let m = Machine::new();
    let agy = |result: &str| {
        format!(
            r#"[ "$1" = --help ] && {{ echo '  --settings string   Settings'; exit; }}
cat > $D/stdin
echo '{{"event":"init"}}'
echo '{{"event":"result","result":{result}}}'"#
        )
    };
    let (r, _) = m.run_script(AgentId::Antigravity, &agy(r#"{"status":"SUCCESS","response":"Done"}"#));
    assert_eq!(r.unwrap().text, "Done");
    let sent: serde_json::Value = serde_json::from_str(&m.read("stdin")).unwrap();
    assert_eq!(sent["message"]["content"][0]["text"], "Be brief.\n\nHello 会议");
    let (r, _) = m.run_script(AgentId::Antigravity, &agy(r#"{"status":"ERROR","error":"Boom"}"#));
    assert!(matches!(r, Err(AiError::Failed(m)) if m.contains("Boom")));
    // Without --settings its tools cannot be turned off.
    let (r, _) = m.run_script(AgentId::Antigravity, "[ \"$1\" = --help ] || touch $D/ran; echo '  --print'");
    assert!(matches!(r, Err(AiError::Failed(m)) if m.contains("Update")));
    assert!(!m.path("ran").exists());
}

#[test]
fn finds_an_agent_outside_path() {
    let mut m = Machine::new();
    for dir in [".local/bin", ".bun/bin", ".npm-global/bin"] {
        let m = Machine::new();
        let p = m.script(&format!("{dir}/claude"), "true");
        assert_eq!(find_program("claude", None, &m.env), Some(p));
    }
    let on_path = m.script("tools/claude", "true");
    m.script(".local/bin/claude", "true");
    m.env.set("PATH", &format!("/usr/bin:{}", m.path("tools").display()));
    assert_eq!(find_program("claude", None, &m.env), Some(on_path));
    let own = m.script("own claude", "true");
    assert_eq!(find_program("claude", Some("~/own claude"), &m.env), Some(own));
    // A wrong path is not replaced by another program.
    assert_eq!(find_program("claude", Some("/nowhere/claude"), &m.env), None);
    std::fs::write(m.path("tools/codex"), "").unwrap();
    assert_eq!(find_program("codex", None, &m.env), None, "not executable");
}

#[test]
fn the_login_shell_gives_the_environment() {
    let m = Machine::new();
    // Startup files may print things and hang on to the terminal.
    let sh = m.script("sh", "echo Welcome; export PATH=/from/shell TWO_LINES='a\nPATH=/no'; exec /bin/sh -c \"$2\"");
    let env = Env::from_shell(&sh, Duration::from_secs(5)).unwrap();
    assert_eq!(env.get("PATH"), Some("/from/shell"));
    assert_eq!(env.get("TWO_LINES"), Some("a\nPATH=/no"));
    let slow = m.script("slow", "sleep 20");
    let start = Instant::now();
    assert!(Env::from_shell(&slow, Duration::from_millis(200)).is_none());
    assert!(start.elapsed() < Duration::from_secs(3));
}

#[test]
fn a_missing_agent_says_how_to_fix_it() {
    // Not in PATH, but /opt/homebrew/bin and /usr/local/bin are real directories: use a name nobody has.
    let config = CliConfig { program: Some("/nowhere/claude".into()), ..CliConfig::new(AgentId::Claude) };
    let m = Machine::new();
    let (r, _) = m.run(config.clone());
    assert!(matches!(r, Err(AiError::NotConfigured(m)) if m.starts_with("Claude Code isn't installed.") && m.contains("https://")));
    assert_eq!(status_in(&config, &m.env), AgentStatus { program: None, sign_in: SignIn::Unknown });
}

#[test]
fn signed_out_says_which_command_to_run() {
    let m = Machine::new();
    let signed_out = r#"cat >/dev/null; echo '{"type":"result","subtype":"success","is_error":true,"result":"Not logged in · Please run /login"}'; exit 1"#;
    let expected = AiError::Auth("Claude Code isn't signed in. Run “claude auth login” in Terminal, then try again.".into());
    assert_eq!(m.run_script(AgentId::Claude, signed_out).0, Err(expected));
    let (r, _) = m.run_script(AgentId::Cursor, "cat >/dev/null; echo 'Error: Authentication required. Please run cursor-agent login' >&2; exit 1");
    assert!(matches!(r, Err(AiError::Auth(m)) if m.contains("cursor-agent login")));
}

#[test]
fn a_plan_limit_shows_when_it_resets() {
    let m = Machine::new();
    let at = 1_797_800_000;
    let limit = |info: &str| {
        format!(
            r#"cat >/dev/null
echo '{{"type":"rate_limit_event","rate_limit_info":{info}}}'
echo '{{"type":"result","is_error":true,"result":"You have hit your limit"}}'; exit 1"#
        )
    };
    let (r, _) = m.run_script(AgentId::Claude, &limit(&format!(r#"{{"status":"rejected","resetsAt":{at}}}"#)));
    let expected = format!("You've reached your Claude plan's limit. It resets {}.", super::output::reset_time(at));
    assert_eq!(r, Err(AiError::Quota(expected)));
    let (r, _) = m.run_script(AgentId::Claude, &limit("{}"));
    assert_eq!(r, Err(AiError::Quota("You've reached your Claude plan's limit. Try again later or choose another provider.".into())));
}

#[test]
fn an_old_claude_is_retried_without_the_unknown_option() {
    let m = Machine::new();
    m.script(
        ".local/bin/claude",
        &format!(
            r#"echo x >> $D/runs
for a in "$@"; do case "$a" in --safe-mode|--effort|--no-session-persistence) echo "error: unknown option '$a'" >&2; exit 1;; esac; done
echo "$*" > $D/args
{CLAUDE_OK}"#
        ),
    );
    m.run(config(AgentId::Claude, "sonnet", Some("low"))).0.unwrap();
    assert_eq!(m.read("runs").lines().count(), 4);
    let args = m.read("args");
    assert!(!args.contains("low"), "the option's value goes too: {args}");
    assert!(args.contains(r#"{"disableAllHooks":true}"#), "hooks stay off without --safe-mode: {args}");

    m.script(".local/bin/claude", "[ \"$1\" = auth ] && exit; echo x >> $D/other; echo \"error: unknown option '--model'\" >&2; exit 1");
    assert!(matches!(m.run(CliConfig::new(AgentId::Claude)).0, Err(AiError::Failed(m)) if m.contains("--model")));
    assert_eq!(m.read("other").lines().count(), 1);
}

#[test]
fn tools_are_never_enabled_by_a_retry() {
    let m = Machine::new();
    let refusing = r#"case "$*" in *--strict-mcp-config*) echo 'You cannot use --strict-mcp-config when an enterprise MCP config is present' >&2; exit 1;; esac"#;
    m.run_script(AgentId::Claude, &format!("{refusing}\nfor a in \"$@\"; do echo \"[$a]\"; done > $D/args\n{CLAUDE_OK}")).0.unwrap();
    assert!(m.read("args").contains("[--tools]\n[]\n"));
    assert!(m.read("args").contains("[--disallowedTools]\n[mcp__*]\n"));

    // One that does not know --tools is not run without it.
    let (r, _) = m.run_script(AgentId::Claude, "[ \"$1\" = auth ] && exit; echo x >> $D/runs; echo \"error: unknown option '--tools'\" >&2; exit 1");
    assert!(matches!(r, Err(AiError::Failed(_))));
    assert_eq!(m.read("runs").lines().count(), 1);
}

#[test]
fn a_model_codex_refuses_is_left_to_codex() {
    let m = Machine::new();
    m.script(
        ".local/bin/codex",
        r#"case "$*" in *mcp\ list*) echo '[]'; exit;; *--model*) echo "ERROR: The model 'gone' does not exist" >&2; exit 1;; esac; cat >/dev/null; echo Done"#,
    );
    assert_eq!(m.run(config(AgentId::Codex, "gone", Some("low"))).0.unwrap().text, "Done");
}

#[test]
fn prompt_goes_through_stdin_not_argv() {
    let m = Machine::new();
    m.run_script(AgentId::Claude, &format!("echo \"$*\" > $D/args; cat > $D/stdin; {CLAUDE_OK}")).0.unwrap();
    assert_eq!(m.read("stdin"), "Be brief.\n\nHello 会议");
    assert!(!m.read("args").contains("Hello"));
}

#[test]
fn runs_in_an_empty_directory() {
    let m = Machine::new();
    m.run_script(AgentId::Claude, &format!("pwd > $D/cwd; ls -A > $D/files; {CLAUDE_OK}")).0.unwrap();
    assert_eq!(m.read("files"), "");
    let cwd = m.read("cwd");
    assert!(!cwd.trim().is_empty() && !Path::new(cwd.trim()).exists(), "it is removed afterwards");
}

#[test]
fn cancel_kills_the_process_group() {
    let m = Machine::new();
    // The child ignores the polite signal and holds the output open.
    m.script(".local/bin/claude", "sh -c 'trap \"\" TERM; echo $$ > '\"$D\"'/pid; while :; do sleep 0.1; done' &\nwait");
    let cancel = Cancel::default();
    let (c, pid) = (cancel.clone(), m.path("pid"));
    std::thread::spawn(move || {
        while std::fs::read_to_string(&pid).unwrap_or_default().trim().is_empty() {
            std::thread::sleep(Duration::from_millis(10));
        }
        c.cancel();
    });
    let start = Instant::now();
    let r = m.agent(CliConfig::new(AgentId::Claude)).generate(&request(), &cancel, &mut |_| {});
    assert_eq!(r, Err(AiError::Cancelled));
    assert!(start.elapsed() < Duration::from_secs(5));
    let pid: i32 = m.read("pid").trim().parse().unwrap();
    let gone = (0..100).any(|_| {
        std::thread::sleep(Duration::from_millis(20));
        unsafe { libc::kill(pid, 0) != 0 }
    });
    assert!(gone, "the child still runs");
}

#[test]
fn a_large_prompt_does_not_deadlock() {
    let m = Machine::new();
    // It writes more than a pipe holds before it reads anything.
    m.script(".local/bin/cursor-agent", "head -c 300000 /dev/zero | tr '\\0' 'x'; cat | wc -c");
    let req = Request { user: "x".repeat(1 << 20), ..request() };
    let r = m.agent(CliConfig::new(AgentId::Cursor)).generate(&req, &Cancel::default(), &mut |_| {}).unwrap();
    assert!(r.text.trim_end().ends_with(&(req.user.len() + "Be brief.\n\n".len()).to_string()));
}

#[test]
fn a_custom_command_is_not_run_by_a_shell() {
    let m = Machine::new();
    m.script("my agent", "for a in \"$@\"; do echo \"[$a]\"; done; cat");
    let run = |args: &str| {
        let line = format!("\"{}\" {args}", m.path("my agent").display());
        m.run(CliConfig { custom_command: Some(line), ..CliConfig::new(AgentId::Custom) }).0
    };
    assert_eq!(run(r#"a 'b c' "$HOME" ; x\ y '' > f"#).unwrap().text, "[a]\n[b c]\n[$HOME]\n[;]\n[x y]\n[]\n[>]\n[f]\nBe brief.\n\nHello 会议");
    assert!(matches!(run("'open"), Err(AiError::NotConfigured(_))));
    assert!(matches!(m.run(CliConfig::new(AgentId::Custom)).0, Err(AiError::NotConfigured(_))));
}

#[test]
fn an_error_shows_its_last_line_without_secrets() {
    let m = Machine::new();
    let (r, _) = m.run_script(AgentId::Cursor, "cat >/dev/null; printf 'first\\n\\033[31mBad thing with sk-abcdefghij0123456789\\033[0m\\n\\n' >&2; exit 2");
    let Err(AiError::Failed(e)) = r else { panic!("{r:?}") };
    assert!(e.contains("Bad thing with …") && !e.contains("first") && !e.contains('\u{1b}'), "{e}");
}

/// Uses a little of the plan of whoever runs it.
#[test]
#[ignore]
fn claude_code_summarizes_for_real() {
    let transcript = "<transcript>\n[1] 0:01 Others: Can we ship on Friday?\n[2] 0:04 Me: No, the login bug is still open.\n[3] 0:09 Others: Then we ship on Monday.\n[4] 0:12 Me: I will fix the login bug by Thursday.\n[5] 0:16 Others: Good, thanks.\n</transcript>";
    let req = Request { system: "Write two bullets about this meeting, each ending with a line number like [3].".into(), user: transcript.into(), max_output_tokens: 500 };
    let agent = CliAgent { name: "Claude Code".into(), config: config(AgentId::Claude, "haiku", Some("low")), env: None };
    let mut streamed = String::new();
    let r = agent.generate(&req, &Cancel::default(), &mut |t| streamed += t).unwrap();
    println!("{}: {}", r.model, r.text);
    assert!(r.text.contains("Monday") && r.text.contains("[3]"));
    assert_eq!(streamed.trim(), r.text.trim());
    println!("{:?}", status(&CliConfig::new(AgentId::Claude)));
}
