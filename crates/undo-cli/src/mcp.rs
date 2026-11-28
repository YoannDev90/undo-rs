//! A minimal MCP server over stdio.
//!
//! One JSON-RPC message per line, as the MCP stdio transport specifies. The
//! tools are thin wrappers around the CLI so their output stays identical to
//! what `undo` prints; the server only exposes inspection and revert
//! operations, never arbitrary command execution.

use std::io::{self, BufRead, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};

use serde_json::{Value, json};

const PROTOCOL: &str = "2025-06-18";

pub fn serve() -> i32 {
    let stdin = io::stdin();
    let mut out = io::stdout();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Some(reply) = handle(line) else { continue };
        if writeln!(out, "{reply}").and_then(|_| out.flush()).is_err() {
            break;
        }
    }
    0
}

fn handle(line: &str) -> Option<String> {
    let msg: Value = match serde_json::from_str(line) {
        Ok(v) => v,
        Err(_) => return Some(error(&Value::Null, -32700, "parse error")),
    };
    let id = msg.get("id").cloned();
    let Some(method) = msg.get("method").and_then(Value::as_str) else {
        return id.map(|id| error(&id, -32600, "invalid request"));
    };
    // Notifications carry no id and expect no response.
    let Some(id) = id else { return None };
    let params = msg.get("params").cloned().unwrap_or(Value::Null);

    let result = match method {
        "initialize" => {
            let version = params
                .get("protocolVersion")
                .and_then(Value::as_str)
                .unwrap_or(PROTOCOL);
            Ok(json!({
                "protocolVersion": version,
                "capabilities": {"tools": {"listChanged": false}},
                "serverInfo": {"name": "undo", "version": crate::VERSION},
                "instructions": "Filesystem undo store. undo_list and undo_log show what recent commands changed; undo_revert reverts the last one (or the session id given) and undo_restore goes back to a named checkpoint. Every tool runs against the store selected by UNDO_DATA_DIR in this server's environment."
            }))
        }
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({"tools": tools()})),
        "resources/list" => Ok(json!({"resources": []})),
        "prompts/list" => Ok(json!({"prompts": []})),
        "tools/call" => call_tool(&params),
        other => Err((-32601, format!("method not found: {other}"))),
    };
    Some(match result {
        Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}).to_string(),
        Err((code, message)) => error(&id, code, &message),
    })
}

fn error(id: &Value, code: i32, message: &str) -> String {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}}).to_string()
}

fn tools() -> Value {
    json!([
        {
            "name": "undo_list",
            "description": "List recent undo sessions, newest first. Each line shows the short id, time, number of changes and the command that was run.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "limit": {"type": "integer", "minimum": 1, "description": "How many sessions to show (default 20)."}
                }
            }
        },
        {
            "name": "undo_log",
            "description": "List recent commands oldest first, with the size of their backups and their pinned/undone state.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "since": {"type": "string", "description": "Only sessions newer than this duration, e.g. 30m, 2h, 7d or 1h30m."},
                    "limit": {"type": "integer", "minimum": 1, "description": "How many sessions to show."}
                }
            }
        },
        {
            "name": "undo_show",
            "description": "Show what a session changed, one line per change.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": {"type": "string", "description": "Session id; defaults to the most recent session."}
                }
            }
        },
        {
            "name": "undo_diff",
            "description": "Show what a session changed, including unified content diffs.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": {"type": "string", "description": "Session id; defaults to the most recent session."}
                }
            }
        },
        {
            "name": "undo_revert",
            "description": "Revert the filesystem changes of a session. With no id, reverts the most recent command that has not been undone yet. This is a real, destructive change to the filesystem.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": {"type": "string", "description": "Session id; defaults to the latest undoable session."},
                    "dry_run": {"type": "boolean", "description": "Only report what would be reverted."},
                    "force": {"type": "boolean", "description": "Revert even if the files changed after the session."}
                }
            }
        },
        {
            "name": "undo_redo",
            "description": "Re-apply a session that was undone. With no id, re-applies the most recently undone session.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": {"type": "string", "description": "Session id; defaults to the most recently undone session."},
                    "dry_run": {"type": "boolean", "description": "Only report what would be re-applied."},
                    "force": {"type": "boolean", "description": "Re-apply even if the files changed since the undo."}
                }
            }
        },
        {
            "name": "undo_checkpoint",
            "description": "Name the state before a session, so undo_restore can come back to it later. The session is protected from garbage collection while the checkpoint exists.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "name": {"type": "string", "description": "Checkpoint name."},
                    "id": {"type": "string", "description": "Session id; defaults to the most recent session."}
                },
                "required": ["name"]
            }
        },
        {
            "name": "undo_checkpoints",
            "description": "List named checkpoints with the session each one names.",
            "inputSchema": {"type": "object", "properties": {}}
        },
        {
            "name": "undo_restore",
            "description": "Go back to a named checkpoint: undo the checkpointed command and every newer command still applied, newest first. This is a real, destructive change to the filesystem.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "name": {"type": "string", "description": "Checkpoint name."},
                    "dry_run": {"type": "boolean", "description": "Only report what would be reverted."}
                },
                "required": ["name"]
            }
        }
    ])
}

fn call_tool(params: &Value) -> Result<Value, (i32, String)> {
    let name = params
        .get("name")
        .and_then(Value::as_str)
        .ok_or((-32602, "missing tool name".to_string()))?;
    let args = params
        .get("arguments")
        .cloned()
        .unwrap_or_else(|| json!({}));

    let mut argv: Vec<String> = Vec::new();
    match name {
        "undo_list" => {
            argv.push("list".into());
            push_int(&mut argv, &args, "--limit");
        }
        "undo_log" => {
            argv.push("log".into());
            push_str(&mut argv, &args, "since", "--since");
            push_int(&mut argv, &args, "--limit");
        }
        "undo_show" => {
            argv.push("show".into());
            push_str(&mut argv, &args, "id", "");
        }
        "undo_diff" => {
            argv.push("diff".into());
            push_str(&mut argv, &args, "id", "");
        }
        "undo_revert" => {
            match str_arg(&args, "id") {
                Some(id) => {
                    argv.push("apply".into());
                    argv.push(id);
                }
                // No id: bare `undo` reverts the latest undoable session.
                None => {}
            }
            push_flag(&mut argv, &args, "dry_run", "-n");
            push_flag(&mut argv, &args, "force", "--force");
            argv.push("-y".into());
        }
        "undo_redo" => {
            argv.push("redo".into());
            if let Some(id) = str_arg(&args, "id") {
                argv.push(id);
            }
            push_flag(&mut argv, &args, "dry_run", "-n");
            push_flag(&mut argv, &args, "force", "--force");
            argv.push("-y".into());
        }
        "undo_checkpoint" => {
            argv.push("checkpoint".into());
            if let Some(name) = str_arg(&args, "name") {
                argv.push(name);
            }
            if let Some(id) = str_arg(&args, "id") {
                argv.push(id);
            }
        }
        "undo_checkpoints" => argv.push("checkpoints".into()),
        "undo_restore" => {
            argv.push("restore".into());
            if let Some(name) = str_arg(&args, "name") {
                argv.push(name);
            }
            push_flag(&mut argv, &args, "dry_run", "-n");
            argv.push("-y".into());
        }
        other => return Err((-32602, format!("unknown tool: {other}"))),
    }

    let (code, text) = run_undo(&argv);
    let text = if text.trim().is_empty() {
        format!("exit {code}")
    } else {
        text.trim_end().to_string()
    };
    Ok(json!({
        "content": [{"type": "text", "text": text}],
        "isError": code != 0
    }))
}

fn str_arg(args: &Value, key: &str) -> Option<String> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::to_string)
        .filter(|s| !s.is_empty())
}

fn push_str(argv: &mut Vec<String>, args: &Value, key: &str, flag: &str) {
    if let Some(v) = str_arg(args, key) {
        if flag.is_empty() {
            argv.push(v);
        } else {
            argv.push(flag.to_string());
            argv.push(v);
        }
    }
}

fn push_int(argv: &mut Vec<String>, args: &Value, flag: &str) {
    if let Some(n) = args.get("limit").and_then(Value::as_u64) {
        argv.push(flag.to_string());
        argv.push(n.to_string());
    }
}

fn push_flag(argv: &mut Vec<String>, args: &Value, key: &str, flag: &str) {
    if args.get(key).and_then(Value::as_bool).unwrap_or(false) {
        argv.push(flag.to_string());
    }
}

fn run_undo(argv: &[String]) -> (i32, String) {
    let exe = std::env::var_os("UNDO_BIN")
        .map(PathBuf::from)
        .or_else(|| std::env::current_exe().ok())
        .unwrap_or_else(|| PathBuf::from("undo"));
    match Command::new(exe).args(argv).stdin(Stdio::null()).output() {
        Ok(out) => {
            let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
            let err = String::from_utf8_lossy(&out.stderr);
            if !err.trim().is_empty() {
                if !text.is_empty() && !text.ends_with('\n') {
                    text.push('\n');
                }
                text.push_str(&err);
            }
            (out.status.code().unwrap_or(-1), text)
        }
        Err(e) => (-1, format!("failed to run undo: {e}")),
    }
}
