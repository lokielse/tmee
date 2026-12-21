//! The API providers against a local server.

mod common;

use std::time::{Duration, Instant};

use common::{Reply, Server, sse};
use tmee_ai::{AiError, ApiKey, Cancel, Completion, ProviderConfig, ProviderKind, Request, build, list_models, normalize_base_url, presets, sends_key_in_clear};

const KEY: &str = "sk-test-0123456789abcdef";

const API_KINDS: [ProviderKind; 5] =
    [ProviderKind::Anthropic, ProviderKind::OpenAi, ProviderKind::Gemini, ProviderKind::AzureOpenAi, ProviderKind::OpenAiCompatible];

fn config(kind: ProviderKind, url: &str) -> ProviderConfig {
    ProviderConfig { id: "test".into(), kind, name: "Test AI".into(), base_url: url.into(), model: "m-1".into(), cli: None }
}

fn request() -> Request {
    Request { system: "Be brief.".into(), user: "Hello".into(), max_output_tokens: 16_000 }
}

fn generate(kind: ProviderKind, url: &str, req: &Request) -> (Result<Completion, AiError>, Vec<String>) {
    let model = build(&config(kind, url), Some(ApiKey::new(KEY))).unwrap();
    let mut pieces = Vec::new();
    let r = model.generate(req, &Cancel::default(), &mut |t| pieces.push(t.to_string()));
    (r, pieces)
}

fn openai(url: &str) -> Result<Completion, AiError> {
    generate(ProviderKind::OpenAiCompatible, url, &request()).0
}

/// A whole answer on the OpenAI wire.
fn openai_ok(text: &str) -> Reply {
    sse(&[
        &serde_json::json!({"model": "m-1-2026", "choices": [{"delta": {"content": text}}]}).to_string(),
        r#"{"choices":[{"delta":{},"finish_reason":"stop"}]}"#,
        r#"{"choices":[],"usage":{"prompt_tokens":12,"completion_tokens":3}}"#,
        "[DONE]",
    ])
}

fn anthropic_reply(text: &str, stop_reason: &str) -> Reply {
    let events = [
        serde_json::json!({"type": "message_start", "message": {"id": "msg_1", "type": "message", "role": "assistant", "model": "m-1-2026",
            "content": [], "stop_reason": null, "stop_sequence": null, "usage": {"input_tokens": 12, "output_tokens": 1}}}),
        serde_json::json!({"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}}),
        serde_json::json!({"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": text}}),
        serde_json::json!({"type": "content_block_stop", "index": 0}),
        serde_json::json!({"type": "message_delta", "delta": {"stop_reason": stop_reason, "stop_sequence": null}, "usage": {"output_tokens": 5}}),
        serde_json::json!({"type": "message_stop"}),
    ];
    let body: String = events.iter().map(|e| format!("event: {}\ndata: {e}\n\n", e["type"].as_str().unwrap())).collect();
    Reply::new(200, "text/event-stream", vec![body.into_bytes()])
}

fn ok_for(kind: ProviderKind) -> Reply {
    if kind == ProviderKind::Anthropic { anthropic_reply("Hi", "end_turn") } else { openai_ok("Hi") }
}

#[test]
fn streams_text_split_across_packets() {
    let whole = openai_ok("会议 notes").body.concat();
    let at = whole.windows(3).position(|w| w == "会".as_bytes()).unwrap() + 1;
    let s = Server::start(vec![Reply::new(200, "text/event-stream", vec![whole[..at].to_vec(), whole[at..at + 9].to_vec(), whole[at + 9..].to_vec()])]);
    let (r, pieces) = generate(ProviderKind::OpenAiCompatible, &s.url, &request());
    assert_eq!(r.unwrap(), Completion { text: "会议 notes".into(), model: "m-1-2026".into() });
    assert_eq!(pieces.concat(), "会议 notes");
}

#[test]
fn sends_the_right_auth_header_per_kind() {
    for kind in API_KINDS {
        let s = Server::start(vec![ok_for(kind)]);
        generate(kind, &s.url, &request()).0.unwrap();
        let head = s.request(0).head.to_lowercase();
        let expected = match kind {
            ProviderKind::AzureOpenAi => format!("api-key: {KEY}"),
            // Anthropic's SDK sends an API key this way too.
            _ => format!("authorization: bearer {KEY}"),
        };
        assert!(head.contains(&format!("\r\n{expected}\r\n")), "{kind:?}: {head}");
        assert_eq!(head.matches(KEY).count(), 1, "{kind:?}");
    }
    let s = Server::start(vec![openai_ok("Hi")]);
    let model = build(&config(ProviderKind::OpenAiCompatible, &s.url), None).unwrap();
    model.generate(&request(), &Cancel::default(), &mut |_| {}).unwrap();
    assert!(!s.request(0).head.to_lowercase().contains("authorization"));
}

#[test]
fn the_output_limit_has_the_name_each_kind_knows() {
    for (kind, name) in [(ProviderKind::OpenAi, "max_completion_tokens"), (ProviderKind::AzureOpenAi, "max_completion_tokens"), (ProviderKind::Gemini, "max_tokens"), (ProviderKind::OpenAiCompatible, "max_tokens")] {
        let s = Server::start(vec![openai_ok("Hi")]);
        generate(kind, &s.url, &request()).0.unwrap();
        let body = s.request(0).json();
        assert_eq!(body[name], 16_000, "{kind:?}");
        assert_eq!(body["stream"], true);
        assert_eq!(body["stream_options"]["include_usage"], true);
        assert_eq!(body["messages"], serde_json::json!([{"role": "system", "content": "Be brief."}, {"role": "user", "content": "Hello"}]));
    }
}

#[test]
fn http_failures_map_to_kinds() {
    let fail = |kind, status, body: &str| generate(kind, &Server::start(vec![Reply::json(status, body); 4]).url, &request()).0.unwrap_err();
    let compat = ProviderKind::OpenAiCompatible;
    assert!(matches!(fail(compat, 401, r#"{"error":{"message":"bad key"}}"#), AiError::Auth(_)));
    assert!(matches!(fail(compat, 429, r#"{"error":{"message":"slow down"}}"#), AiError::Quota(_)));
    assert!(matches!(fail(compat, 404, r#"{"error":{"message":"The model `m-1` does not exist","code":"model_not_found"}}"#), AiError::UnknownModel(_)));
    assert!(matches!(fail(compat, 400, r#"{"error":{"message":"too many","code":"context_length_exceeded"}}"#), AiError::TooLong(_)));
    // Gemini answers with a list, and with 400 to a wrong key.
    let gemini = r#"[{"error":{"code":400,"message":"API key not valid. Please pass a valid API key.","status":"INVALID_ARGUMENT"}}]"#;
    assert!(matches!(fail(ProviderKind::Gemini, 400, gemini), AiError::Auth(_)));
    let AiError::Failed(m) = fail(compat, 404, "<html>nginx</html>") else { panic!() };
    assert!(m.starts_with("Nothing answers at http://127.0.0.1") && m.ends_with("Check the base URL."), "{m}");

    let anthropic = |status, kind: &str, message: &str| {
        fail(ProviderKind::Anthropic, status, &serde_json::json!({"type": "error", "error": {"type": kind, "message": message}}).to_string())
    };
    assert!(matches!(anthropic(401, "authentication_error", "invalid x-api-key"), AiError::Auth(_)));
    assert!(matches!(anthropic(404, "not_found_error", "model: m-1"), AiError::UnknownModel(_)));
    assert!(matches!(anthropic(400, "invalid_request_error", "prompt is too long: 1 tokens > 0 maximum"), AiError::TooLong(_)));
    assert!(matches!(anthropic(400, "invalid_request_error", "Your credit balance is too low to access the Anthropic API."), AiError::Quota(_)));

    let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
    for kind in [compat, ProviderKind::Anthropic] {
        assert!(matches!(generate(kind, &format!("http://{closed}"), &request()).0, Err(AiError::Network(_))), "{kind:?}");
    }
}

#[test]
fn an_error_inside_the_stream_is_an_error() {
    let s = Server::start(vec![sse(&[r#"{"choices":[{"delta":{"content":"Hi"}}]}"#, r#"{"error":{"message":"Provider overloaded","code":502}}"#])]);
    assert!(matches!(openai(&s.url), Err(AiError::Failed(m)) if m.contains("Provider overloaded")));
}

#[test]
fn a_prompt_read_only_in_part_is_an_error() {
    let long = Request { user: "word ".repeat(4_000), ..request() };
    let reply = |tokens: u32| {
        sse(&[
            r#"{"choices":[{"delta":{"content":"Hi"},"finish_reason":"stop"}]}"#,
            &format!(r#"{{"choices":[],"usage":{{"prompt_tokens":{tokens}}}}}"#),
            "[DONE]",
        ])
    };
    let run = |tokens| generate(ProviderKind::OpenAiCompatible, &Server::start(vec![reply(tokens)]).url, &long).0;
    assert!(matches!(run(2_048), Err(AiError::TooLong(m)) if m.contains("read only part")));
    assert!(run(4_100).is_ok());
    assert!(run(0).is_ok(), "0 means the server does not count");
}

/// Transcripts as they are sent, and about half of the tokens they have.
#[test]
fn half_a_transcript_is_noticed_in_any_language() {
    let transcript = |line: &str| (1..=600).map(|i| format!("[{i}] {}:{:02} Others: {line}\n", i / 10, i % 60)).collect::<String>();
    let ok = r#"{"choices":[{"delta":{"content":"Hi"},"finish_reason":"stop"}]}"#;
    for (line, all) in [
        ("We moved the release to Monday because the API isn't ready yet.", 14_400),
        ("我们把发布改到了周一，因为接口还没有准备好，测试环境周四才能用。", 18_600),
        ("Мы перенесли релиз на понедельник, потому что API ещё не готов.", 17_400),
    ] {
        let long = Request { user: transcript(line), ..request() };
        let run = |tokens: u32| {
            let usage = format!(r#"{{"choices":[],"usage":{{"prompt_tokens":{tokens}}}}}"#);
            generate(ProviderKind::OpenAiCompatible, &Server::start(vec![sse(&[ok, &usage, "[DONE]"])]).url, &long).0
        };
        assert!(matches!(run(all / 2), Err(AiError::TooLong(_))), "{line}");
        assert!(run(all).is_ok(), "{line}");
    }
}

/// Ollama cuts the prompt to exactly the context it loaded the model with.
#[test]
fn a_prompt_that_fills_ollamas_context_is_an_error() {
    let long = Request { user: "word ".repeat(9_000), ..request() };
    let run = |context: u32, model: &str| {
        let ps = format!(r#"{{"models":[{{"name":"other","context_length":10}},{{"name":"{model}","context_length":{context}}}]}}"#);
        let answer = sse(&[r#"{"choices":[{"delta":{"content":"Hi"},"finish_reason":"stop"}]}"#, r#"{"choices":[],"usage":{"prompt_tokens":9216}}"#, "[DONE]"]);
        let s = Server::start(vec![answer, Reply::json(200, &ps)]);
        let r = generate(ProviderKind::OpenAiCompatible, &format!("{}/v1", s.url), &long).0;
        assert!(s.request(1).head.starts_with("GET /api/ps "));
        r
    };
    assert!(matches!(run(9_216, "m-1:latest"), Err(AiError::TooLong(_))));
    assert!(run(32_768, "m-1").is_ok());
}

/// Some models allow fewer tokens than Tmee asks for.
#[test]
fn a_refused_output_limit_is_left_out() {
    let no = Reply::json(400, r#"{"error":{"message":"max_tokens is too large: 16000. This model supports at most 4096 completion tokens."}}"#);
    let s = Server::start(vec![no.clone(), no, openai_ok("Hi")]);
    assert_eq!(openai(&s.url).unwrap().text, "Hi");
    let body = s.request(2).json();
    assert!(body.get("max_tokens").is_none() && body.get("max_completion_tokens").is_none());
}

#[test]
fn finish_reason_length_is_cut() {
    let s = Server::start(vec![sse(&[r#"{"choices":[{"delta":{"content":"Hi"},"finish_reason":"length"}]}"#, "[DONE]"])]);
    assert!(matches!(openai(&s.url), Err(AiError::Cut(_))));
    let s = Server::start(vec![anthropic_reply("Hi", "max_tokens")]);
    assert!(matches!(generate(ProviderKind::Anthropic, &s.url, &request()).0, Err(AiError::Cut(_))));
}

#[test]
fn a_stream_that_ends_early_is_an_error() {
    let s = Server::start(vec![sse(&[r#"{"choices":[{"delta":{"content":"Hi"}}]}"#])]);
    assert!(matches!(openai(&s.url), Err(AiError::Network(_))));
    // Some servers finish without [DONE].
    let s = Server::start(vec![sse(&[r#"{"choices":[{"delta":{"content":"Hi"},"finish_reason":"stop"}]}"#])]);
    assert_eq!(openai(&s.url).unwrap().text, "Hi");
}

#[test]
fn an_empty_answer_is_an_error() {
    assert!(matches!(openai(&Server::start(vec![openai_ok(" ")]).url), Err(AiError::Failed(_))));
}

#[test]
fn cancel_stops_within_a_second() {
    for kind in [ProviderKind::OpenAiCompatible, ProviderKind::Anthropic] {
        let s = Server::start(vec![Reply::silent()]);
        let model = build(&config(kind, &s.url), Some(ApiKey::new(KEY))).unwrap();
        let cancel = Cancel::default();
        let c = cancel.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            c.cancel();
        });
        let start = Instant::now();
        assert_eq!(model.generate(&request(), &cancel, &mut |_| {}), Err(AiError::Cancelled));
        assert!(start.elapsed() < Duration::from_secs(1), "{kind:?}");
    }
}

#[test]
fn errors_never_contain_the_key() {
    for kind in API_KINDS {
        for status in [400, 401, 403, 404, 429, 500] {
            let s = Server::start(vec![Reply::json(status, &format!(r#"{{"error":{{"message":"Problem with {KEY}"}}}}"#)); 4]);
            let e = generate(kind, &s.url, &request()).0.unwrap_err();
            assert!(!format!("{e} {e:?}").contains(KEY), "{kind:?} {status}: {e}");
        }
    }
    assert_eq!(format!("{:?}", ApiKey::new(KEY)), "ApiKey(…)");
}

#[test]
fn base_urls_are_normalized() {
    use ProviderKind::*;
    for (kind, url, expected) in [
        (Anthropic, " https://api.anthropic.com/ ", "https://api.anthropic.com"),
        (Anthropic, "https://api.anthropic.com/v1/messages", "https://api.anthropic.com"),
        (Anthropic, "https://gw.example.com/anthropic/v1/", "https://gw.example.com/anthropic"),
        (OpenAi, "https://api.openai.com/v1/", "https://api.openai.com/v1"),
        (OpenAi, "https://gw.example.com/proxy/openai/v1", "https://gw.example.com/proxy/openai/v1"),
        (OpenAiCompatible, "http://localhost:11434/v1/chat/completions", "http://localhost:11434/v1"),
        (Gemini, "https://generativelanguage.googleapis.com/v1beta/openai/", "https://generativelanguage.googleapis.com/v1beta/openai"),
        (AzureOpenAi, "https://r.openai.azure.com/openai/v1//", "https://r.openai.azure.com/openai/v1"),
    ] {
        assert_eq!(normalize_base_url(kind, url).as_deref(), Ok(expected), "{url}");
    }
    for bad in ["", "localhost:11434/v1", "ftp://a.b", "https://user:pw@a.b", "https://a.b?x=1", "nonsense"] {
        assert!(matches!(normalize_base_url(OpenAiCompatible, bad), Err(AiError::NotConfigured(_))), "{bad}");
    }
}

#[test]
fn every_api_kind_uses_a_custom_base_url() {
    for kind in API_KINDS {
        let s = Server::start(vec![ok_for(kind)]);
        assert_eq!(generate(kind, &format!("{}/proxy/x/", s.url), &request()).0.unwrap().text, "Hi", "{kind:?}");
        let path = if kind == ProviderKind::Anthropic { "POST /proxy/x/v1/messages" } else { "POST /proxy/x/chat/completions" };
        assert!(s.request(0).head.starts_with(path), "{}", s.request(0).head);
    }
}

#[test]
fn a_gateway_gets_no_fallback_beta() {
    let s = Server::start(vec![anthropic_reply("Hi", "end_turn")]);
    generate(ProviderKind::Anthropic, &s.url, &request()).0.unwrap();
    let r = s.request(0);
    assert!(!r.head.to_lowercase().contains("anthropic-beta"));
    let body = r.json();
    assert!(body.get("fallbacks").is_none());
    assert_eq!(body["output_config"]["effort"], "medium");
    assert_eq!((&body["model"], &body["max_tokens"], &body["system"]), (&"m-1".into(), &16_000.into(), &"Be brief.".into()));
    assert!(body.get("temperature").is_none() && body.get("thinking").is_none());
}

#[test]
fn a_model_without_effort_is_retried() {
    let no = r#"{"type":"error","error":{"type":"invalid_request_error","message":"This model does not support the effort parameter."}}"#;
    let s = Server::start(vec![Reply::json(400, no), anthropic_reply("Hi", "end_turn")]);
    assert_eq!(generate(ProviderKind::Anthropic, &s.url, &request()).0.unwrap().text, "Hi");
    assert!(s.request(1).json().get("output_config").is_none());
}

#[test]
fn a_server_without_max_completion_tokens_is_retried() {
    let no = |name: &str| Reply::json(400, &format!(r#"{{"error":{{"message":"Unsupported parameter: '{name}'"}}}}"#));
    let s = Server::start(vec![no("max_completion_tokens"), openai_ok("Hi")]);
    assert_eq!(generate(ProviderKind::OpenAi, &s.url, &request()).0.unwrap().text, "Hi");
    let body = s.request(1).json();
    assert_eq!(body["max_tokens"], 16_000);
    assert!(body.get("max_completion_tokens").is_none());

    let s = Server::start(vec![no("stream_options"), openai_ok("Hi")]);
    assert_eq!(openai(&s.url).unwrap().text, "Hi");
    assert!(s.request(1).json().get("stream_options").is_none());

    // It does not go on forever.
    let s = Server::start(vec![no("max_tokens"); 5]);
    assert!(openai(&s.url).is_err());
    assert!(s.count() <= 3);
}

#[test]
fn redirects_to_another_host_are_refused() {
    for kind in [ProviderKind::OpenAiCompatible, ProviderKind::Anthropic] {
        let other = Server::start(vec![ok_for(kind)]);
        let s = Server::start(vec![Reply::redirect(307, &format!("{}/x", other.url.replace("127.0.0.1", "localhost")))]);
        let e = generate(kind, &s.url, &request()).0.unwrap_err();
        assert!(matches!(&e, AiError::Failed(m) if m.contains("localhost")), "{kind:?}: {e:?}");
        assert_eq!(other.count(), 0, "{kind:?}");
    }
}

#[test]
fn plain_http_outside_this_mac_is_flagged() {
    for url in ["http://192.168.1.5:11434/v1", "http://gw.example.com", "http://localhost.example.com"] {
        assert!(sends_key_in_clear(url), "{url}");
    }
    for url in ["http://localhost:1234/v1", "http://127.0.0.1:1", "http://[::1]:1/v1", "https://gw.example.com", "nonsense"] {
        assert!(!sends_key_in_clear(url), "{url}");
    }
}

#[test]
fn anthropic_streams_and_reports_refusal() {
    let s = Server::start(vec![anthropic_reply("会议 notes", "end_turn")]);
    let (r, pieces) = generate(ProviderKind::Anthropic, &s.url, &request());
    assert_eq!(r.unwrap(), Completion { text: "会议 notes".into(), model: "m-1-2026".into() });
    assert_eq!(pieces, ["会议 notes"]);
    let s = Server::start(vec![anthropic_reply("", "refusal")]);
    assert!(matches!(generate(ProviderKind::Anthropic, &s.url, &request()).0, Err(AiError::Refused(_))));
}

#[test]
fn models_are_listed_and_sorted() {
    let s = Server::start(vec![Reply::json(200, r#"{"object":"list","data":[{"id":"models/b"},{"id":"a"}]}"#)]);
    assert_eq!(list_models(&config(ProviderKind::Gemini, &s.url), Some(&ApiKey::new(KEY))).unwrap(), ["a", "b"]);
    assert!(s.request(0).head.starts_with("GET /models "));

    let model = |id: &str| serde_json::json!({"type": "model", "id": id, "display_name": id, "created_at": "2026-01-01T00:00:00Z"});
    let page = serde_json::json!({"data": [model("claude-b"), model("claude-a")], "has_more": false, "first_id": "claude-b", "last_id": "claude-a"});
    let s = Server::start(vec![Reply::json(200, &page.to_string())]);
    assert_eq!(list_models(&config(ProviderKind::Anthropic, &s.url), Some(&ApiKey::new(KEY))).unwrap(), ["claude-a", "claude-b"]);
}

#[test]
fn a_missing_part_says_what_to_do() {
    let error = |c: &ProviderConfig, key| build(c, key).err();
    let presets = presets();
    let preset = |id: &str| presets.iter().find(|p| p.id == id).unwrap().clone();
    let missing_key = error(&preset("anthropic"), None);
    assert!(matches!(missing_key, Some(AiError::NotConfigured(m)) if m.contains("API key")));
    let missing_model = error(&preset("openai"), Some(ApiKey::new(KEY)));
    assert!(matches!(missing_model, Some(AiError::NotConfigured(m)) if m.contains("model")));
    let missing_url = error(&ProviderConfig { model: "gpt".into(), ..preset("azure") }, Some(ApiKey::new(KEY)));
    assert!(matches!(missing_url, Some(AiError::NotConfigured(m)) if m.contains("base URL")));
    // An empty base URL is the default one, and a local server needs no key.
    assert_eq!(error(&ProviderConfig { base_url: "".into(), ..preset("anthropic") }, Some(ApiKey::new(KEY))), None);
    assert_eq!(error(&ProviderConfig { base_url: "".into(), model: "llama".into(), ..preset("ollama") }, None), None);
}
