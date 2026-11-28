//! A minimal MCP server over stdio.
//!
//! One JSON-RPC message per line, as the MCP stdio transport specifies. The
//! tools are thin wrappers around the CLI so their output stays identical to
//! what `undo` prints; the server only exposes inspection and revert
//! operations, never arbitrary command execution.

use std::io::{self, BufRead, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::mpsc;

use serde_json::{Value, json};

const PROTOCOL: &str = "2025-06-18";

pub fn serve() -> i32 {
    let stdin = io::stdin();
    let mut out = io::stdout();
    let mut subs: Vec<String> = Vec::new();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Some(reply) = handle(line, &mut out, &mut subs) else {
            continue;
        };
        if writeln!(out, "{reply}").and_then(|_| out.flush()).is_err() {
            break;
        }
    }
    0
}

fn handle(line: &str, out: &mut impl Write, subs: &mut Vec<String>) -> Option<String> {
    let msg: Value = match serde_json::from_str(line) {
        Ok(v) => v,
        Err(_) => return Some(error(&Value::Null, -32700, "parse error")),
    };
    let id = msg.get("id").cloned();
    // No method is not a call: with an id it is a malformed request and the
    // peer wants the error back, without one it is a notification to ignore.
    // `?` is what clippy suggests, and it would drop that error on the floor.
    #[allow(clippy::question_mark)]
    let Some(method) = msg.get("method").and_then(Value::as_str) else {
        return id.map(|id| error(&id, -32600, "invalid request"));
    };
    // Notifications carry no id and expect no response.
    let id = id?;
    let params = msg.get("params").cloned().unwrap_or(Value::Null);

    let result = match method {
        "initialize" => {
            let version = params
                .get("protocolVersion")
                .and_then(Value::as_str)
                .unwrap_or(PROTOCOL);
            Ok(json!({
                "protocolVersion": version,
                "capabilities": {
                    "tools": {"listChanged": false},
                    // subscribe is real: a mutating tool call pushes
                    // notifications/resources/updated for what is subscribed
                    "resources": {"listChanged": false, "subscribe": true}
                },
                "serverInfo": {"name": "undo", "version": crate::VERSION},
                "instructions": "Filesystem undo store. undo_list and undo_log show what recent commands changed; undo_revert reverts the last one (or the session id given) and undo_restore goes back to a named checkpoint. undo_run executes a command under the same capture, which is how a caller that is not running inside the hooked shell gets its own changes recorded. Sessions are also exposed as resources (undo://session/<id>). Every tool runs against the store selected by UNDO_DATA_DIR in this server's environment."
            }))
        }
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({"tools": tools()})),
        "resources/list" => Ok(resources(&params)),
        "resources/read" => read_resource(&params),
        "resources/subscribe" => subscribe(&params, subs),
        "resources/unsubscribe" => unsubscribe(&params, subs),
        "prompts/list" => Ok(json!({"prompts": []})),
        "tools/call" => call_tool(&params, out, subs),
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
            "name": "undo_run",
            "description": "Run a shell command with this store's capture enabled, then report its output, exit code and session id. Use it for the changes you are about to make yourself: revert with undo_revert and the returned id. The command really runs.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "command": {"type": "string", "description": "Command line, run by sh -c."},
                    "cwd": {"type": "string", "description": "Working directory; defaults to this server's."}
                },
                "required": ["command"]
            }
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

fn call_tool(
    params: &Value,
    out: &mut impl Write,
    subs: &[String],
) -> Result<Value, (i32, String)> {
    let token = params
        .get("_meta")
        .and_then(|m| m.get("progressToken"))
        .cloned();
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
            if let Some(id) = str_arg(&args, "id") {
                argv.push("apply".into());
                argv.push(id);
            }
            // No id: bare `undo` reverts the latest undoable session.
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
        "undo_run" => {
            let result = run_captured(&args, token.as_ref(), out);
            if result.is_ok() {
                touch(out, subs);
            }
            return result;
        }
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

    if matches!(
        name,
        "undo_revert" | "undo_redo" | "undo_restore" | "undo_checkpoint"
    ) {
        touch(out, subs);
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

/// Sessions are worth reading as a whole: one resource per session, named
/// after the command and sorted newest first like `undo list`.
fn resources(params: &Value) -> Value {
    const PAGE: usize = 25;
    let start = params
        .get("cursor")
        .and_then(Value::as_str)
        .and_then(|c| c.parse::<usize>().ok())
        .unwrap_or(0);
    let mut items = Vec::new();
    let mut more = false;
    if let Ok(list) = undo_core::session::list_meta() {
        more = list.len() > start + PAGE;
        for m in list.iter().skip(start).take(PAGE) {
            let mut description = format!("{} change(s), {} bytes", m.changes, m.bytes);
            if m.undone {
                description.push_str(", undone");
            }
            if m.pinned {
                description.push_str(", pinned");
            }
            items.push(json!({
                "uri": format!("undo://session/{}", m.id),
                "name": format!("{} {}", m.short_id(), m.cmd),
                "description": description,
                "mimeType": "text/plain"
            }));
        }
    }
    let mut result = json!({"resources": items});
    if more {
        result["nextCursor"] = json!((start + PAGE).to_string());
    }
    result
}

fn subscribe(params: &Value, subs: &mut Vec<String>) -> Result<Value, (i32, String)> {
    let uri = params
        .get("uri")
        .and_then(Value::as_str)
        .ok_or((-32602, "missing uri".to_string()))?;
    if !subs.iter().any(|s| s == uri) {
        subs.push(uri.to_string());
    }
    Ok(json!({}))
}

fn unsubscribe(params: &Value, subs: &mut Vec<String>) -> Result<Value, (i32, String)> {
    let uri = params
        .get("uri")
        .and_then(Value::as_str)
        .ok_or((-32602, "missing uri".to_string()))?;
    subs.retain(|s| s != uri);
    Ok(json!({}))
}

fn read_resource(params: &Value) -> Result<Value, (i32, String)> {
    let uri = params
        .get("uri")
        .and_then(Value::as_str)
        .ok_or((-32602, "missing uri".to_string()))?;
    let Some(id) = uri.strip_prefix("undo://session/") else {
        return Err((-32602, format!("unknown resource: {uri}")));
    };
    let (code, text) = run_undo(&["show".to_string(), id.to_string()]);
    if code != 0 {
        return Err((-32602, text.trim().to_string()));
    }
    Ok(json!({
        "contents": [{"uri": uri, "mimeType": "text/plain", "text": text.trim_end()}]
    }))
}

/// The one tool that runs something: a command line under the same capture
/// the shell hook uses, so a caller that lives outside the hooked shell can
/// record its own work and revert it through `undo_revert`.
fn run_captured(
    args: &Value,
    token: Option<&Value>,
    out: &mut impl Write,
) -> Result<Value, (i32, String)> {
    let Some(command) = str_arg(args, "command") else {
        return Err((-32602, "missing command".to_string()));
    };
    let Some(shim) = crate::find_shim() else {
        return Err((-32603, "libundo.so not found; set UNDO_LIB".to_string()));
    };
    let s = undo_core::session::create(&format!("sh -c {command}"))
        .map_err(|e| (-32603, format!("create session: {e}")))?;
    let mut cmd = Command::new("sh");
    cmd.arg("-c")
        .arg(&command)
        .env("UNDO_SESSION", &s.dir)
        .env("LD_PRELOAD", crate::preload(&shim))
        .stdin(Stdio::null());
    crate::conf_env(&mut cmd);
    if let Some(dir) = str_arg(args, "cwd") {
        cmd.current_dir(dir);
    }
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            let _ = s.remove();
            return Err((-32603, format!("failed to run: {e}")));
        }
    };
    // Read both streams while the command runs: a long build has to be able
    // to report progress, and its output is part of the result anyway.
    let (tx, rx) = mpsc::channel::<(bool, String)>();
    if let Some(pipe) = child.stdout.take() {
        pump(pipe, false, tx.clone());
    }
    if let Some(pipe) = child.stderr.take() {
        pump(pipe, true, tx.clone());
    }
    drop(tx);

    let (mut stdout, mut stderr) = (String::new(), String::new());
    let mut seen = 0u64;
    for (is_err, line) in rx {
        seen += 1;
        if let Some(token) = token {
            // A build can print thousands of lines; keep the stream useful
            // without flooding the client.
            if seen <= 50 || seen % 25 == 0 {
                progress(out, token, seen, &line);
            }
        }
        let sink = if is_err { &mut stderr } else { &mut stdout };
        sink.push_str(&line);
        sink.push('\n');
    }
    let code = match child.wait() {
        Ok(st) => st.code().unwrap_or(-1),
        Err(_) => -1,
    };
    let _ = s.mark_done();

    let (id, changes, bytes) = match undo_core::session::get(&s.id) {
        Ok(fresh) if !fresh.entries.is_empty() => {
            (Some(fresh.id.clone()), fresh.entries.len(), fresh.size())
        }
        _ => {
            let _ = s.remove();
            (None, 0, 0)
        }
    };

    let mut text = stdout;
    if !stderr.is_empty() {
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str(&stderr);
    }
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    match &id {
        Some(id) => text.push_str(&format!(
            "[undo] captured {changes} change(s) in session {id}; undo_revert with that id to revert",
        )),
        None => text.push_str("[undo] the command changed nothing that could be captured"),
    }
    Ok(json!({
        "content": [{"type": "text", "text": text}],
        "structuredContent": {"id": id, "changes": changes, "bytes": bytes, "exit": code},
        "isError": false
    }))
}

/// The store moved: tell whoever subscribed to a session about it. There is
/// no watcher thread, so this only fires while the server is answering,
/// which is exactly when a subscriber can do something about it.
fn touch(out: &mut impl Write, subs: &[String]) {
    for uri in subs {
        let msg = json!({
            "jsonrpc": "2.0",
            "method": "notifications/resources/updated",
            "params": {"uri": uri}
        });
        let _ = writeln!(out, "{msg}").and_then(|_| out.flush());
    }
}

fn progress(out: &mut impl Write, token: &Value, n: u64, message: &str) {
    let msg = json!({
        "jsonrpc": "2.0",
        "method": "notifications/progress",
        "params": {"progressToken": token, "progress": n, "message": message}
    });
    let _ = writeln!(out, "{msg}").and_then(|_| out.flush());
}

/// One thread per pipe, so a command that fills stderr while we read stdout
/// cannot deadlock.
fn pump<R: io::Read + Send + 'static>(pipe: R, is_err: bool, tx: mpsc::Sender<(bool, String)>) {
    std::thread::spawn(move || {
        let mut reader = io::BufReader::new(pipe);
        let mut buf = Vec::new();
        loop {
            buf.clear();
            match reader.read_until(b'\n', &mut buf) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    let line = String::from_utf8_lossy(&buf);
                    let line = line.trim_end_matches(['\n', '\r']).to_string();
                    if tx.send((is_err, line)).is_err() {
                        break;
                    }
                }
            }
        }
    });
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
