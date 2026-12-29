//! `tmee-app mcp` runs the MCP server on stdio instead of the app.

use std::io::Write;
use std::process::{Command, Stdio};

#[test]
fn mcp_subcommand_answers_initialize() {
    let d = tempfile::tempdir().unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_tmee-app"))
        .args(["mcp", "--data-dir"])
        .arg(d.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{\"protocolVersion\":\"2025-06-18\"}}\n")
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let reply: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(reply["id"], 1);
    assert_eq!(reply["result"]["serverInfo"]["name"], "tmee");
    assert_eq!(std::fs::read_dir(d.path()).unwrap().count(), 0, "nothing was created in the data directory");
}

#[test]
fn mcp_subcommand_rejects_unknown_arguments() {
    let out = Command::new(env!("CARGO_BIN_EXE_tmee-app")).args(["mcp", "--bogus"]).output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(out.stdout.is_empty());
}
