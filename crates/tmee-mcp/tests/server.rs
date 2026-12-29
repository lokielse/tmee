use std::path::Path;

use serde_json::{Value, json};
use tempfile::TempDir;
use tmee_model::live::{Segment, SegmentId, Speaker};
use tmee_model::{AudioPreset, MeetingId, SummaryId, TrackKind};
use tmee_mcp::Server;
use tmee_store::{Citation, Library, NewMeeting, Summary};

struct Fixture {
    dir: TempDir,
    standup: MeetingId,
    review: MeetingId,
}

/// Two folders, two meetings; the stand-up has a translated, diarized transcript and a summary.
fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let lib = Library::open(&dir.path().join("tmee.sqlite"), &dir.path().join("Library")).unwrap();
    let work = lib.create_folder("Work").unwrap();
    let new = |folder, title: &str, started_at| {
        lib.create_meeting(NewMeeting { folder, title: title.into(), started_at, audio_preset: AudioPreset::SystemAndMic, video: None })
            .unwrap()
            .id
    };
    let standup = new(work.clone(), "Daily stand-up", 1_766_138_400_000);
    let review = new(lib.inbox(), "Design review", 1_766_052_000_000);
    lib.finish_meeting(&standup, 1_766_139_300_000, 900_000).unwrap();
    let seg = |m: &MeetingId, track, start_ms, text: &str, translation: Option<&str>, speaker: Option<&str>| Segment {
        speaker: speaker.map(|n| Speaker { cluster: 1, name: n.into() }),
        id: SegmentId::new(),
        meeting: m.clone(),
        track,
        start_ms,
        end_ms: start_ms + 2000,
        text: text.into(),
        translation: translation.map(Into::into),
    };
    lib.add_segment(&seg(&standup, TrackKind::Mic, 1000, "我们周一发布新版本。", Some("We ship the new release on Monday."), None)).unwrap();
    lib.add_segment(&seg(&standup, TrackKind::System, 65_000, "预算还需要批准。", Some("The budget still needs approval."), Some("Alice"))).unwrap();
    lib.add_segment(&seg(&review, TrackKind::System, 3000, "The release notes need a review.", None, None)).unwrap();
    lib.save_summary(&Summary {
        id: SummaryId::new(),
        meeting: standup.clone(),
        created_at: 1_766_139_400_000,
        provider: "Claude Code".into(),
        model: "sonnet".into(),
        template_id: "default".into(),
        template_name: "Default".into(),
        prompt_version: 1,
        language: "en".into(),
        body: "- Release ships Monday [1](tmee://cite/1)".into(),
        citations: vec![Citation { n: 1, start_ms: 1000, speaker: "Me".into(), text: "我们周一发布新版本。".into() }],
    })
    .unwrap();
    Fixture { dir, standup, review }
}

/// Feeds the lines to a server over the data directory and returns its replies.
fn session(dir: &Path, input: &[Value]) -> Vec<Value> {
    let text: String = input.iter().map(|m| format!("{m}\n")).collect();
    let mut out = Vec::new();
    Server::new(dir.to_path_buf()).serve(text.as_bytes(), &mut out).unwrap();
    String::from_utf8(out).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect()
}

fn call(dir: &Path, tool: &str, args: Value) -> Value {
    let replies = session(dir, &[json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": tool, "arguments": args } })]);
    assert_eq!(replies.len(), 1);
    replies[0]["result"].clone()
}

/// The JSON a successful tool call returned.
fn ok(dir: &Path, tool: &str, args: Value) -> Value {
    let result = call(dir, tool, args);
    assert_eq!(result["isError"], false, "{result}");
    serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap()
}

fn tool_error(dir: &Path, tool: &str, args: Value) -> String {
    let result = call(dir, tool, args);
    assert_eq!(result["isError"], true, "{result}");
    result["content"][0]["text"].as_str().unwrap().to_owned()
}

#[test]
fn handshake_lists_read_only_tools() {
    let f = fixture();
    let replies = session(
        f.dir.path(),
        &[
            json!({ "jsonrpc": "2.0", "id": 0, "method": "initialize", "params": {
                "protocolVersion": "2025-03-26", "capabilities": {}, "clientInfo": { "name": "test", "version": "1" } } }),
            json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
            json!({ "jsonrpc": "2.0", "id": "a", "method": "ping" }),
            json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }),
        ],
    );
    assert_eq!(replies.len(), 3, "the notification gets no reply: {replies:?}");
    let init = &replies[0];
    assert_eq!(init["id"], 0);
    assert_eq!(init["result"]["protocolVersion"], "2025-03-26");
    assert_eq!(init["result"]["serverInfo"]["name"], "tmee");
    assert!(init["result"]["capabilities"]["tools"].is_object());
    assert_eq!(replies[1], json!({ "jsonrpc": "2.0", "id": "a", "result": {} }));
    let tools = replies[2]["result"]["tools"].as_array().unwrap();
    let names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["list_folders", "list_meetings", "get_transcript", "get_summary", "search"]);
    for t in tools {
        assert_eq!(t["inputSchema"]["type"], "object");
        assert_eq!(t["annotations"]["readOnlyHint"], true);
    }
}

#[test]
fn unknown_protocol_version_gets_the_latest() {
    let f = fixture();
    let r = session(f.dir.path(), &[json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "protocolVersion": "1999-01-01" } })]);
    assert_eq!(r[0]["result"]["protocolVersion"], "2025-06-18");
}

#[test]
fn protocol_errors() {
    let f = fixture();
    let mut out = Vec::new();
    Server::new(f.dir.path().to_path_buf()).serve("{not json\n".as_bytes(), &mut out).unwrap();
    let parse: Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(parse["error"]["code"], -32700);
    assert_eq!(parse["id"], Value::Null);

    let r = session(
        f.dir.path(),
        &[
            json!({ "jsonrpc": "2.0", "id": 1, "method": "resources/list" }),
            json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": { "name": "delete_meeting", "arguments": {} } }),
        ],
    );
    assert_eq!(r[0]["error"]["code"], -32601);
    assert_eq!(r[1]["error"]["code"], -32602);
}

#[test]
fn list_folders_counts_meetings() {
    let f = fixture();
    let v = ok(f.dir.path(), "list_folders", json!({}));
    assert_eq!(
        v["folders"].as_array().unwrap().iter().map(|f| (f["name"].as_str().unwrap(), f["is_inbox"].as_bool().unwrap(), f["meetings"].as_u64().unwrap())).collect::<Vec<_>>(),
        [("Inbox", true, 1), ("Work", false, 1)]
    );
}

#[test]
fn list_meetings_newest_first_and_by_folder() {
    let f = fixture();
    let all = ok(f.dir.path(), "list_meetings", json!({}));
    assert_eq!(all["total"], 2);
    let first = &all["meetings"][0];
    assert_eq!(first["id"], f.standup.0.as_str());
    assert_eq!(first["title"], "Daily stand-up");
    assert_eq!(first["folder"], "Work");
    assert_eq!(first["started_at"], "2025-12-19T10:00:00Z");
    assert_eq!(first["duration"], "0:15:00");
    assert_eq!(all["meetings"][1]["id"], f.review.0.as_str());

    let work = ok(f.dir.path(), "list_meetings", json!({ "folder": "work" }));
    assert_eq!(work["total"], 1);
    assert_eq!(work["meetings"][0]["id"], f.standup.0.as_str());
    let folder_id = work["meetings"][0]["folder_id"].as_str().unwrap().to_owned();
    assert_eq!(ok(f.dir.path(), "list_meetings", json!({ "folder": folder_id }))["total"], 1);

    assert_eq!(ok(f.dir.path(), "list_meetings", json!({ "limit": 1 }))["meetings"].as_array().unwrap().len(), 1);
    assert!(tool_error(f.dir.path(), "list_meetings", json!({ "folder": "Nope" })).contains("Nope"));
}

#[test]
fn get_transcript_with_speakers_and_translation() {
    let f = fixture();
    let v = ok(f.dir.path(), "get_transcript", json!({ "meeting_id": f.standup.0 }));
    assert_eq!(v["title"], "Daily stand-up");
    let segs = v["segments"].as_array().unwrap();
    assert_eq!(segs.len(), 2);
    assert_eq!(segs[0]["speaker"], "Me");
    assert_eq!(segs[0]["time"], "0:00:01");
    assert_eq!(segs[0]["text"], "我们周一发布新版本。");
    assert_eq!(segs[0]["translation"], "We ship the new release on Monday.");
    assert_eq!(segs[1]["speaker"], "Alice");
    assert_eq!(segs[1]["time"], "0:01:05");

    let only = ok(f.dir.path(), "get_transcript", json!({ "meeting_id": f.standup.0, "include": "translation" }));
    assert!(only["segments"][0].get("text").is_none());
    assert_eq!(only["segments"][0]["translation"], "We ship the new release on Monday.");

    assert!(tool_error(f.dir.path(), "get_transcript", json!({ "meeting_id": "missing" })).contains("not found"));
    assert!(tool_error(f.dir.path(), "get_transcript", json!({})).contains("meeting_id"));
}

#[test]
fn get_summary_with_citations() {
    let f = fixture();
    let v = ok(f.dir.path(), "get_summary", json!({ "meeting_id": f.standup.0 }));
    let s = &v["summaries"][0];
    assert_eq!(s["template"], "Default");
    assert_eq!(s["body"], "- Release ships Monday [1](tmee://cite/1)");
    assert_eq!(s["citations"][0]["n"], 1);
    assert_eq!(s["citations"][0]["time"], "0:00:01");
    assert_eq!(ok(f.dir.path(), "get_summary", json!({ "meeting_id": f.review.0 }))["summaries"], json!([]));
}

#[test]
fn search_finds_text_and_translations() {
    let f = fixture();
    let v = ok(f.dir.path(), "search", json!({ "query": "release" }));
    let hits = v["hits"].as_array().unwrap();
    assert_eq!(hits.len(), 2, "{v}");
    assert_eq!(hits[0]["meeting_id"], f.standup.0.as_str(), "newest meeting first");
    assert_eq!(hits[0]["excerpt"], "We ship the new release on Monday.");
    assert_eq!(hits[1]["meeting_id"], f.review.0.as_str());

    let zh = ok(f.dir.path(), "search", json!({ "query": "预算" }));
    assert_eq!(zh["hits"][0]["time"], "0:01:05");
    assert_eq!(ok(f.dir.path(), "search", json!({ "query": "release", "limit": 1 }))["hits"].as_array().unwrap().len(), 1);
    assert_eq!(ok(f.dir.path(), "search", json!({ "query": "nothing like this" }))["hits"], json!([]));
}

#[test]
fn never_writes_to_the_library() {
    let f = fixture();
    let db = f.dir.path().join("tmee.sqlite");
    let before = std::fs::metadata(&db).unwrap().modified().unwrap();
    for tool in ["list_folders", "list_meetings"] {
        ok(f.dir.path(), tool, json!({}));
    }
    ok(f.dir.path(), "get_transcript", json!({ "meeting_id": f.standup.0 }));
    assert_eq!(std::fs::metadata(&db).unwrap().modified().unwrap(), before);
}

#[test]
fn missing_library_is_a_tool_error_and_creates_nothing() {
    let d = tempfile::tempdir().unwrap();
    let dir = d.path().join("nowhere");
    let msg = tool_error(&dir, "list_folders", json!({}));
    assert!(msg.contains("cannot open the Tmee library"), "{msg}");
    assert!(!dir.exists());
}

#[test]
fn data_dir_flag_beats_env_beats_default() {
    use std::path::PathBuf;
    let (flag, env) = (PathBuf::from("/flag"), PathBuf::from("/env"));
    assert_eq!(tmee_mcp::data_dir(Some(flag.clone()), Some(env.clone())).unwrap(), flag);
    assert_eq!(tmee_mcp::data_dir(None, Some(env.clone())).unwrap(), env);
    let default = tmee_mcp::data_dir(None, Some(PathBuf::new())).unwrap();
    assert!(default.ends_with("Library/Application Support/Tmee"), "{}", default.display());
}
