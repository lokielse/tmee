//! Read-only MCP server over stdio (spec §6.9), started with `Tmee mcp`.
//!
//! It speaks JSON-RPC 2.0, one message per line, and exposes the library to agents: folders,
//! meetings, transcripts, summaries and full-text search. The library is opened read-only, so the
//! server never changes anything, even while the app is recording.

mod tools;

use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use tmee_store::Library;

/// Overrides the data directory (the one holding `tmee.sqlite` and `Library/`).
pub const DATA_DIR_ENV: &str = "TMEE_DATA_DIR";

/// Newest first; an unknown version requested by the client gets the first.
const PROTOCOL_VERSIONS: &[&str] = &["2025-06-18", "2025-03-26", "2024-11-05"];

const INSTRUCTIONS: &str = "Read-only access to the user's Tmee meeting library: recorded meetings with \
transcripts (speakers, timestamps, translations) and AI summaries. Use list_folders and list_meetings to \
browse, search to find what was said, then get_transcript or get_summary with a meeting id.";

const USAGE: &str = "Usage: Tmee mcp [--data-dir <dir>]

Runs a read-only MCP server on stdin/stdout over the Tmee library.

Options:
  --data-dir <dir>  Library data directory (holds tmee.sqlite and Library/).
                    Default: $TMEE_DATA_DIR, else ~/Library/Application Support/Tmee
  -h, --help        Show this help";

/// Entry point of `Tmee mcp <args>`; returns the process exit code.
pub fn cli(args: &[String]) -> i32 {
    let mut flag = None;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "-h" | "--help" => {
                println!("{USAGE}");
                return 0;
            }
            "--data-dir" => match it.next() {
                Some(d) => flag = Some(PathBuf::from(d)),
                None => return usage_error("--data-dir needs a directory"),
            },
            other => match other.strip_prefix("--data-dir=") {
                Some(d) => flag = Some(PathBuf::from(d)),
                None => return usage_error(&format!("unknown argument `{other}`")),
            },
        }
    }
    let dir = match data_dir(flag, std::env::var_os(DATA_DIR_ENV).map(PathBuf::from)) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("tmee mcp: {e}");
            return 1;
        }
    };
    let server = Server::new(dir);
    match server.serve(std::io::stdin().lock(), std::io::stdout().lock()) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("tmee mcp: {e}");
            1
        }
    }
}

fn usage_error(msg: &str) -> i32 {
    eprintln!("tmee mcp: {msg}\n\n{USAGE}");
    2
}

/// The flag wins over the environment variable, which wins over the app's own location.
pub fn data_dir(flag: Option<PathBuf>, env: Option<PathBuf>) -> Result<PathBuf, String> {
    if let Some(d) = flag.or(env.filter(|d| !d.as_os_str().is_empty())) {
        return Ok(d);
    }
    let db = tmee_store::default_db_path().map_err(|e| e.to_string())?;
    db.parent().map(Path::to_path_buf).ok_or_else(|| "no data directory".into())
}

/// One MCP session. The library is opened on first use, and again on later calls while it cannot
/// be opened (e.g. Tmee was never started), so a client sees a tool error rather than a dead server.
pub struct Server {
    dir: PathBuf,
    lib: Option<Library>,
}

impl Server {
    pub fn new(data_dir: PathBuf) -> Server {
        Server { dir: data_dir, lib: None }
    }

    fn library(&mut self) -> Result<&Library, String> {
        if self.lib.is_none() {
            let lib = Library::open_read_only(&self.dir.join("tmee.sqlite"), &self.dir.join("Library"))
                .map_err(|e| format!("cannot open the Tmee library in {}: {e}", self.dir.display()))?;
            self.lib = Some(lib);
        }
        Ok(self.lib.as_ref().expect("opened above"))
    }

    /// Reads newline-delimited JSON-RPC from `input` until it ends, answering on `output`.
    pub fn serve(mut self, input: impl BufRead, mut output: impl Write) -> std::io::Result<()> {
        for line in input.lines() {
            let line = line?;
            if line.trim().is_empty() {
                continue;
            }
            if let Some(reply) = self.handle_line(&line) {
                serde_json::to_writer(&mut output, &reply)?;
                output.write_all(b"\n")?;
                output.flush()?;
            }
        }
        Ok(())
    }

    /// Answers one line of input; `None` when nothing is to be sent (notifications).
    pub fn handle_line(&mut self, line: &str) -> Option<Value> {
        match serde_json::from_str::<Value>(line) {
            Err(e) => Some(error(Value::Null, -32700, &format!("parse error: {e}"))),
            Ok(Value::Array(batch)) => {
                if batch.is_empty() {
                    return Some(error(Value::Null, -32600, "empty batch"));
                }
                let replies: Vec<Value> = batch.into_iter().filter_map(|m| self.handle(m)).collect();
                (!replies.is_empty()).then_some(Value::Array(replies))
            }
            Ok(msg) => self.handle(msg),
        }
    }

    /// Answers one JSON-RPC message; `None` for notifications and responses.
    pub fn handle(&mut self, msg: Value) -> Option<Value> {
        let Some(obj) = msg.as_object() else {
            return Some(error(Value::Null, -32600, "invalid request"));
        };
        let id = obj.get("id").cloned();
        let Some(method) = obj.get("method").and_then(Value::as_str) else {
            // A response to a request we never sent, or garbage.
            return id.filter(|_| !obj.contains_key("result") && !obj.contains_key("error"))
                .map(|id| error(id, -32600, "invalid request"));
        };
        let params = obj.get("params").cloned().unwrap_or(Value::Null);
        let id = id?; // notifications (`notifications/initialized`, cancellations) need no answer
        Some(match self.dispatch(method, &params) {
            Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
            Err((code, msg)) => error(id, code, &msg),
        })
    }

    fn dispatch(&mut self, method: &str, params: &Value) -> Result<Value, (i64, String)> {
        match method {
            "initialize" => {
                let asked = params.get("protocolVersion").and_then(Value::as_str);
                let version = asked.filter(|v| PROTOCOL_VERSIONS.contains(v)).unwrap_or(PROTOCOL_VERSIONS[0]);
                Ok(json!({
                    "protocolVersion": version,
                    "capabilities": { "tools": { "listChanged": false } },
                    "serverInfo": { "name": "tmee", "title": "Tmee", "version": env!("CARGO_PKG_VERSION") },
                    "instructions": INSTRUCTIONS,
                }))
            }
            "ping" => Ok(json!({})),
            "tools/list" => Ok(json!({ "tools": tools::definitions() })),
            "tools/call" => {
                let name = params
                    .get("name")
                    .and_then(Value::as_str)
                    .ok_or((-32602, "missing tool name".to_owned()))?;
                if !tools::exists(name) {
                    return Err((-32602, format!("unknown tool: {name}")));
                }
                let args = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
                let outcome = self.library().and_then(|lib| tools::call(lib, name, &args));
                Ok(match outcome {
                    Ok(v) => json!({
                        "content": [{ "type": "text", "text": serde_json::to_string_pretty(&v).unwrap_or_default() }],
                        "isError": false,
                    }),
                    Err(msg) => json!({ "content": [{ "type": "text", "text": msg }], "isError": true }),
                })
            }
            _ => Err((-32601, format!("method not found: {method}"))),
        }
    }
}

fn error(id: Value, code: i64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}
