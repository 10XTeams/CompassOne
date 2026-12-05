//! `compassone mcp`: a stdio MCP server that claude / codex start in a bound pane. Each tool call goes over the local
//! socket to CompassOne and from there to the client computer.
//!
//! Minimal MCP: `initialize`, `tools/list`, `tools/call`, `ping`, `notifications/cancelled`. Newline-delimited JSON-RPC 2.0.

use std::collections::HashMap;
use std::io::{self, BufRead, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};

use crate::proto::{ClientInfo, Request};

pub const SERVER_NAME: &str = "compassone";

/// Text added to the agent's instructions in a bound pane (claude `--append-system-prompt`, codex `developer_instructions`)
pub fn agent_prompt(info: Option<&ClientInfo>) -> String {
    let target = match info {
        Some(i) => format!("the remote computer: {}", i.describe()),
        None => "the remote computer (call remote_info to see its OS and shell)".into(),
    };
    let syntax = match info.map(|i| i.os.as_str()) {
        Some("windows") => " Shell commands run in PowerShell: use PowerShell syntax and Windows paths, not bash.",
        Some(_) => " Shell commands run in a POSIX shell (zsh/bash).",
        None => "",
    };
    format!(
        "This session runs in CompassOne client mode. The user's project and every command you run live on {target}, \
not on the machine you are running on. Use the `{SERVER_NAME}` MCP tools for ALL shell commands and file operations: \
remote_shell for commands (file management, git, builds, network, …), remote_read_file / remote_write_file / \
remote_edit_file / remote_list_dir for files. Do not use your built-in shell, file-reading or file-editing tools: \
they act on the wrong computer.{syntax} The remote working directory persists between remote_shell calls; \
environment variables don't."
    )
}

fn tools(info: Option<&ClientInfo>) -> Value {
    let on = match info {
        Some(i) => i.describe(),
        None => "the remote client computer".into(),
    };
    let shell_note = match info.map(|i| i.os.as_str()) {
        Some("windows") => "Commands run in PowerShell, so use PowerShell syntax (e.g. Get-ChildItem, $env:VAR, `;` between commands).",
        Some(_) => "Commands run in a POSIX login shell (zsh/bash).",
        None => "Call remote_info first if you don't know whether it is Windows (PowerShell) or macOS/Linux (zsh/bash).",
    };
    json!([
        {
            "name": "remote_shell",
            "description": format!("Run a shell command on {on}. {shell_note} The working directory carries over to the next call (cd persists); environment variables don't. stdout and stderr are returned together; non-zero exit codes are reported. Default timeout 120000 ms, max 600000 ms. No interactive input: stdin is empty."),
            "inputSchema": {
                "type": "object",
                "properties": {
                    "command": { "type": "string", "description": "The command to run" },
                    "timeout_ms": { "type": "integer", "description": "Optional timeout in milliseconds (max 600000)" }
                },
                "required": ["command"]
            }
        },
        {
            "name": "remote_read_file",
            "description": format!("Read a text file on {on}. Returns numbered lines (cat -n style), 2000 lines by default. Relative paths resolve against the remote working directory; ~ is the remote home."),
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "offset": { "type": "integer", "description": "1-based line to start from" },
                    "limit": { "type": "integer", "description": "Number of lines to read" }
                },
                "required": ["path"]
            }
        },
        {
            "name": "remote_write_file",
            "description": format!("Create or overwrite a file on {on} with the given content (parent directories are created)."),
            "inputSchema": {
                "type": "object",
                "properties": { "path": { "type": "string" }, "content": { "type": "string" } },
                "required": ["path", "content"]
            }
        },
        {
            "name": "remote_edit_file",
            "description": format!("Replace exact text in a file on {on}. old_string must match exactly once unless replace_all is true. Read the file first. LF in old_string also matches CRLF files."),
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "old_string": { "type": "string" },
                    "new_string": { "type": "string" },
                    "replace_all": { "type": "boolean" }
                },
                "required": ["path", "old_string", "new_string"]
            }
        },
        {
            "name": "remote_list_dir",
            "description": format!("List a directory on {on} (defaults to the remote working directory)."),
            "inputSchema": {
                "type": "object",
                "properties": { "path": { "type": "string" } }
            }
        },
        {
            "name": "remote_info",
            "description": "Show the remote computer's OS, shell, host name, home and current working directory.",
            "inputSchema": { "type": "object", "properties": {} }
        }
    ])
}

/// Tool call → request (None: unknown tool or bad arguments, with the message)
fn to_request(name: &str, args: &Value) -> Result<Option<Request>, String> {
    let op = match name {
        "remote_shell" => "shell",
        "remote_read_file" => "read_file",
        "remote_write_file" => "write_file",
        "remote_edit_file" => "edit_file",
        "remote_list_dir" => "list_dir",
        "remote_info" => return Ok(None),
        _ => return Err(format!("unknown tool {name}")),
    };
    let mut obj = args.as_object().cloned().unwrap_or_default();
    obj.insert("op".into(), Value::String(op.into()));
    serde_json::from_value(Value::Object(obj)).map(Some).map_err(|e| format!("bad arguments for {name}: {e}"))
}

pub fn serve(sock: PathBuf, pane: u64) -> io::Result<()> {
    let out = Arc::new(Mutex::new(io::stdout()));
    let cancels: Arc<Mutex<HashMap<String, Arc<AtomicBool>>>> = Arc::default();
    let send = {
        let out = out.clone();
        move |v: Value| {
            let mut o = out.lock().unwrap();
            let _ = writeln!(o, "{v}");
            let _ = o.flush();
        }
    };
    let info = || -> Option<ClientInfo> {
        let o = crate::ipc::call(&sock, pane, None, &AtomicBool::new(false));
        (!o.is_error).then(|| serde_json::from_str(&o.text).ok()).flatten()
    };

    for line in io::stdin().lock().lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let Ok(msg) = serde_json::from_str::<Value>(&line) else {
            send(json!({"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":"parse error"}}));
            continue;
        };
        let id = msg.get("id").cloned();
        let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
        let params = msg.get("params").cloned().unwrap_or(Value::Null);
        let Some(id) = id else {
            if method == "notifications/cancelled" {
                let key = params.get("requestId").map(|v| v.to_string()).unwrap_or_default();
                if let Some(c) = cancels.lock().unwrap().get(&key) {
                    c.store(true, Ordering::SeqCst);
                }
            }
            continue;
        };
        let reply = |result: Value| json!({"jsonrpc":"2.0","id":id,"result":result});
        match method {
            "initialize" => {
                let version = params.get("protocolVersion").and_then(Value::as_str).unwrap_or("2025-06-18").to_string();
                send(reply(json!({
                    "protocolVersion": version,
                    "capabilities": { "tools": { "listChanged": false } },
                    "serverInfo": { "name": SERVER_NAME, "version": env!("CARGO_PKG_VERSION") },
                    "instructions": agent_prompt(info().as_ref()),
                })));
            }
            "ping" => send(reply(json!({}))),
            "tools/list" => send(reply(json!({ "tools": tools(info().as_ref()) }))),
            "tools/call" => {
                let name = params.get("name").and_then(Value::as_str).unwrap_or("").to_string();
                let args = params.get("arguments").cloned().unwrap_or(json!({}));
                let cancel = Arc::new(AtomicBool::new(false));
                let key = id.to_string();
                cancels.lock().unwrap().insert(key.clone(), cancel.clone());
                let (send, cancels, sock) = (send.clone(), cancels.clone(), sock.clone());
                std::thread::spawn(move || {
                    let result = match to_request(&name, &args) {
                        Err(e) => crate::proto::Output::err(e),
                        Ok(Some(req)) => crate::ipc::call(&sock, pane, Some(req), &cancel),
                        Ok(None) => {
                            let o = crate::ipc::call(&sock, pane, None, &cancel);
                            match serde_json::from_str::<ClientInfo>(&o.text) {
                                Ok(i) => crate::proto::Output::ok(format!("{}\nworking directory: {}\nclient version: {}", i.describe(), i.cwd, i.version)),
                                Err(_) => o,
                            }
                        }
                    };
                    cancels.lock().unwrap().remove(&key);
                    send(json!({"jsonrpc":"2.0","id":id,"result":{
                        "content": [{ "type": "text", "text": result.text }],
                        "isError": result.is_error,
                    }}));
                });
            }
            _ => send(json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":format!("method not found: {method}")}})),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_calls_map_to_requests() {
        assert_eq!(
            to_request("remote_shell", &json!({"command":"dir"})).unwrap(),
            Some(Request::Shell { command: "dir".into(), timeout_ms: None })
        );
        assert_eq!(to_request("remote_info", &json!({})).unwrap(), None);
        assert!(to_request("remote_shell", &json!({})).is_err());
        assert!(to_request("nope", &json!({})).is_err());
        // every listed tool maps
        for t in tools(None).as_array().unwrap() {
            let name = t["name"].as_str().unwrap();
            assert!(!matches!(to_request(name, &json!({})), Err(e) if e.starts_with("unknown")), "{name}");
        }
    }

    #[test]
    fn prompt_mentions_powershell_for_windows() {
        let info = ClientInfo { os: "windows".into(), shell: "PowerShell 7".into(), hostname: "pc".into(), ..ClientInfo::default() };
        let p = agent_prompt(Some(&info));
        assert!(p.contains("PowerShell syntax") && p.contains("Windows (PowerShell 7), host pc"));
    }
}
