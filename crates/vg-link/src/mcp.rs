//! `compassone mcp`: a stdio MCP server the agents (claude / codex / copilot) start in a pane that has an executor device. Each tool call goes over the local
//! socket to CompassOne and from there to the client computer.
//!
//! Minimal MCP: `initialize`, `tools/list`, `tools/call`, `ping`, `notifications/cancelled`, and
//! `notifications/tools/list_changed` to the agent. Newline-delimited JSON-RPC 2.0.
//!
//! Tools: the built-in `remote_*` tools, plus the *relayed* tools of the MCP servers the executor device runs itself,
//! named `<server>__<tool>` ([`exposed_names`]). Their results pass through unchanged (images and all). A thread waits
//! for the app to report catalog changes (executor picked / connected / gone, a server started or stopped) and tells
//! the agent when its list would change.

use std::collections::HashMap;
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Value};

use crate::proto::{ClientInfo, RelayServer, Request};
use crate::server::PaneTools;

pub const SERVER_NAME: &str = "compassone";

/// Agents prefix tool names with `mcp__<server>__` and allow 64 characters in all (Claude: `^[a-zA-Z0-9_-]{1,64}$`)
pub const MAX_TOOL_NAME: usize = 64 - "mcp__".len() - SERVER_NAME.len() - "__".len();

fn sanitize(s: &str) -> String {
    s.chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' }).collect()
}

/// FNV-1a, 16 bits as 4 hex digits: a stable short tag for a shortened name
fn tag(s: &str) -> String {
    let mut h: u32 = 0x811c_9dc5;
    for b in s.bytes() {
        h = (h ^ b as u32).wrapping_mul(0x0100_0193);
    }
    format!("{:04x}", (h ^ (h >> 16)) & 0xffff)
}

/// Fit `s` into `n` characters: cut, ending with `_` + a tag of the whole name, so different long names stay apart
fn fit(s: &str, n: usize) -> String {
    if s.len() <= n {
        return s.to_string();
    }
    format!("{}_{}", &s[..n.saturating_sub(5)], tag(s))
}

/// A relayed tool as the agent sees it
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Exposed {
    pub name: String,
    pub server: String,
    pub tool: String,
}

/// Agent-facing names of the relayed tools: `<server>__<tool>`, only `[A-Za-z0-9_-]`, at most [`MAX_TOOL_NAME`]
/// characters (long parts cut and tagged), clashes numbered `_2`, `_3`… in catalog order. Never equal to a built-in
/// name (those have no `__`)
pub fn exposed_names(servers: &[RelayServer]) -> Vec<Exposed> {
    let mut out: Vec<Exposed> = Vec::new();
    for s in servers {
        let server = match sanitize(&s.name) {
            x if x.is_empty() => "server".to_string(),
            x => fit(&x, 16),
        };
        for t in &s.tools {
            let tool = match sanitize(&t.name) {
                x if x.is_empty() => "tool".to_string(),
                x => x,
            };
            let base = fit(&format!("{server}__{tool}"), MAX_TOOL_NAME);
            let mut name = base.clone();
            let mut n = 2;
            while out.iter().any(|e| e.name == name) {
                let suffix = format!("_{n}");
                name = format!("{}{suffix}", &base[..base.len().min(MAX_TOOL_NAME - suffix.len())]);
                n += 1;
            }
            out.push(Exposed { name, server: s.name.clone(), tool: t.name.clone() });
        }
    }
    out
}

/// Text added to the agent's instructions in a pane with an executor device (claude `--append-system-prompt`, codex
/// `developer_instructions`, and the `initialize` instructions every agent gets; Copilot relies on those alone).
/// `relayed`: names of the MCP servers running on the remote computer, when known
pub fn agent_prompt(info: Option<&ClientInfo>, relayed: &[String]) -> String {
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
        "This session runs on a CompassOne executor device (Remote). The user's project and every command you run live on {target}, \
not on the machine you are running on. Use the `{SERVER_NAME}` MCP tools for ALL shell commands and file operations: \
remote_shell for commands (file management, git, builds, network, …), remote_read_file / remote_write_file / \
remote_edit_file / remote_list_dir for files. Do not use your built-in shell, file-reading or file-editing tools: \
they act on the wrong computer.{syntax} The remote working directory persists between remote_shell calls; \
environment variables don't.{}",
        relayed_note(relayed)
    )
}

fn relayed_note(relayed: &[String]) -> String {
    if relayed.is_empty() {
        " Tools of this server named <server>__<tool>, if any, come from MCP servers running on the remote computer itself \
and act there (its apps, browser and files)."
            .into()
    } else {
        format!(
            " The remote computer also runs its own MCP servers ({}); their tools are available under this server as \
<server>__<tool> and act on the remote computer (its apps, browser and files).",
            relayed.join(", ")
        )
    }
}

/// The relayed tools for `tools/list` (descriptions say where they run), and exposed name → (server, tool)
fn relayed_tools(pt: &PaneTools) -> (Vec<Value>, HashMap<String, (String, String)>) {
    let on = match &pt.info {
        Some(i) => i.describe(),
        None => "the remote computer".into(),
    };
    let mut list = Vec::new();
    let mut map = HashMap::new();
    let names = exposed_names(&pt.servers);
    let all = pt.servers.iter().flat_map(|s| s.tools.iter().map(move |t| (s, t)));
    for ((s, t), e) in all.zip(names) {
        let mut v = json!({
            "name": e.name,
            "description": format!("[Runs on {on}, via its MCP server \"{}\"] {}", s.name, t.description),
            "inputSchema": t.input_schema,
        });
        if let Some(title) = &t.title {
            v["title"] = json!(title);
        }
        if let Some(o) = &t.output_schema {
            v["outputSchema"] = o.clone();
        }
        if let Some(a) = &t.annotations {
            v["annotations"] = a.clone();
        }
        list.push(v);
        map.insert(e.name, (e.server, e.tool));
    }
    (list, map)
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
    serve_io(sock, pane, io::stdin().lock(), io::stdout())
}

/// What the bridge last told the agent about the relayed tools
#[derive(Default)]
struct Relay {
    /// Exposed name → (server, tool)
    map: HashMap<String, (String, String)>,
    /// The relayed part of the last `tools/list` answer (None: the agent hasn't asked yet)
    listed: Option<Vec<Value>>,
}

/// [`serve`] on any input / output (tests)
pub fn serve_io(sock: PathBuf, pane: u64, input: impl BufRead, output: impl Write + Send + 'static) -> io::Result<()> {
    let out: Arc<Mutex<Box<dyn Write + Send>>> = Arc::new(Mutex::new(Box::new(output)));
    let cancels: Arc<Mutex<HashMap<String, Arc<AtomicBool>>>> = Arc::default();
    let relay: Arc<Mutex<Relay>> = Arc::default();
    let stopped = Arc::new(AtomicBool::new(false));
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
    let mut watching = false;

    for line in input.lines() {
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
                let pt = crate::ipc::tools(&sock, pane);
                let names: Vec<String> = pt.as_ref().map(|p| p.servers.iter().map(|s| s.name.clone()).collect()).unwrap_or_default();
                send(reply(json!({
                    "protocolVersion": version,
                    "capabilities": { "tools": { "listChanged": true } },
                    "serverInfo": { "name": SERVER_NAME, "version": env!("CARGO_PKG_VERSION") },
                    "instructions": agent_prompt(info().as_ref(), &names),
                })));
                if !watching {
                    watching = true;
                    let since = pt.map(|p| p.gen).unwrap_or(0);
                    let (sock, relay, stopped, send) = (sock.clone(), relay.clone(), stopped.clone(), send.clone());
                    std::thread::Builder::new().name("mcp-watch".into()).spawn(move || watch(&sock, pane, since, &relay, &stopped, send))?;
                }
            }
            "ping" => send(reply(json!({}))),
            "tools/list" => {
                let mut list = tools(info().as_ref()).as_array().cloned().unwrap_or_default();
                let (relayed, map) = crate::ipc::tools(&sock, pane).map(|pt| relayed_tools(&pt)).unwrap_or_default();
                list.extend(relayed.iter().cloned());
                {
                    let mut r = relay.lock().unwrap();
                    r.map = map;
                    r.listed = Some(relayed);
                }
                send(reply(json!({ "tools": list })));
            }
            "tools/call" => {
                let name = params.get("name").and_then(Value::as_str).unwrap_or("").to_string();
                let args = params.get("arguments").cloned().unwrap_or(json!({}));
                let cancel = Arc::new(AtomicBool::new(false));
                let key = id.to_string();
                cancels.lock().unwrap().insert(key.clone(), cancel.clone());
                let (send, cancels, sock, relay) = (send.clone(), cancels.clone(), sock.clone(), relay.clone());
                std::thread::spawn(move || {
                    let result = call_tool(&sock, pane, &name, args, &cancel, &relay);
                    cancels.lock().unwrap().remove(&key);
                    send(json!({"jsonrpc":"2.0","id":id,"result":result}));
                });
            }
            _ => send(json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":format!("method not found: {method}")}})),
        }
    }
    stopped.store(true, Ordering::SeqCst);
    Ok(())
}

/// A tool call: built-in tools become requests, relayed ones go to the executor's MCP server; the MCP result
fn call_tool(sock: &Path, pane: u64, name: &str, args: Value, cancel: &AtomicBool, relay: &Mutex<Relay>) -> Value {
    let text = |o: crate::proto::Output| json!({ "content": [{ "type": "text", "text": o.text }], "isError": o.is_error });
    if !name.contains("__") {
        return text(match to_request(name, &args) {
            Err(e) => crate::proto::Output::err(e),
            Ok(Some(req)) => crate::ipc::call(sock, pane, Some(req), cancel),
            Ok(None) => {
                let o = crate::ipc::call(sock, pane, None, cancel);
                match serde_json::from_str::<ClientInfo>(&o.text) {
                    Ok(i) => crate::proto::Output::ok(format!("{}\nworking directory: {}\nclient version: {}", i.describe(), i.cwd, i.version)),
                    Err(_) => o,
                }
            }
        });
    }
    let mut target = relay.lock().unwrap().map.get(name).cloned();
    if target.is_none() {
        // Listed before the agent's last refresh: look again
        if let Some(pt) = crate::ipc::tools(sock, pane) {
            target = relayed_tools(&pt).1.get(name).cloned();
        }
    }
    let Some((server, tool)) = target else {
        return crate::mcp_host::error_result(&format!(
            "unknown tool {name}: the remote computer's MCP servers don't offer it (any more). The executor device may be offline, or the server stopped."
        ));
    };
    let result = crate::ipc::tool_call(sock, pane, &server, &tool, args, cancel);
    if result.get("content").is_some_and(Value::is_array) {
        result
    } else {
        crate::mcp_host::error_result("the remote MCP server sent a malformed result")
    }
}

/// Wait for catalog changes in the app; when the relayed tools the agent would get differ from what it listed last,
/// tell it (`notifications/tools/list_changed`)
fn watch(sock: &Path, pane: u64, mut since: u64, relay: &Mutex<Relay>, stopped: &AtomicBool, send: impl Fn(Value)) {
    while !stopped.load(Ordering::SeqCst) {
        let Some(gen) = crate::ipc::wait_tools(sock, since) else {
            // App not reachable (restarting / gone): try again later
            std::thread::sleep(Duration::from_secs(2));
            continue;
        };
        if gen == since || stopped.load(Ordering::SeqCst) {
            continue;
        }
        since = gen;
        let Some(pt) = crate::ipc::tools(sock, pane) else { continue };
        let (now, _) = relayed_tools(&pt);
        let mut r = relay.lock().unwrap();
        if r.listed.as_ref().is_some_and(|l| *l != now) {
            // Once per change: the agent lists again and gets the new set
            r.listed = Some(now);
            send(json!({"jsonrpc":"2.0","method":"notifications/tools/list_changed"}));
        }
    }
}

/// The agent's side of the bridge, for tests here and in the app: JSON-RPC lines in, lines out
#[cfg(any(test, feature = "test-support"))]
pub mod testing {
    use std::path::PathBuf;

    /// What an agent sees from the bridge: JSON-RPC lines in, lines out (kept in order, matched by predicate)
    pub struct Agent {
        input: std::io::PipeWriter,
        rx: std::sync::mpsc::Receiver<Vec<u8>>,
        buf: Vec<u8>,
        backlog: Vec<serde_json::Value>,
        next_id: u64,
    }

    pub struct Lines(std::sync::mpsc::Sender<Vec<u8>>);

    impl std::io::Write for Lines {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            let _ = self.0.send(b.to_vec());
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl Agent {
        pub fn start(sock: PathBuf, pane: u64) -> (Agent, std::thread::JoinHandle<()>) {
            let (reader, writer) = std::io::pipe().unwrap();
            let (tx, rx) = std::sync::mpsc::channel();
            let t = std::thread::spawn(move || {
                super::serve_io(sock, pane, std::io::BufReader::new(reader), Lines(tx)).unwrap();
            });
            (Agent { input: writer, rx, buf: Vec::new(), backlog: Vec::new(), next_id: 1 }, t)
        }

        pub fn send(&mut self, v: serde_json::Value) {
            use std::io::Write;
            writeln!(self.input, "{v}").unwrap();
        }

        /// Send a request, return its id
        pub fn request(&mut self, method: &str, params: serde_json::Value) -> u64 {
            let id = self.next_id;
            self.next_id += 1;
            self.send(serde_json::json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}));
            id
        }

        pub fn next(&mut self, what: &str, secs: u64, pred: impl Fn(&serde_json::Value) -> bool) -> serde_json::Value {
            let until = std::time::Instant::now() + std::time::Duration::from_secs(secs);
            loop {
                if let Some(i) = self.backlog.iter().position(&pred) {
                    return self.backlog.remove(i);
                }
                while let Some(nl) = self.buf.iter().position(|b| *b == b'\n') {
                    let line: Vec<u8> = self.buf.drain(..=nl).collect();
                    self.backlog.push(serde_json::from_slice(&line).unwrap());
                }
                if self.backlog.iter().any(&pred) {
                    continue;
                }
                let left = until.checked_duration_since(std::time::Instant::now()).unwrap_or_else(|| panic!("timed out waiting for {what}; got {:?}", self.backlog));
                if let Ok(b) = self.rx.recv_timeout(left.min(std::time::Duration::from_millis(100))) {
                    self.buf.extend_from_slice(&b);
                }
            }
        }

        pub fn reply(&mut self, id: u64, secs: u64) -> serde_json::Value {
            self.next(&format!("reply {id}"), secs, |v| v["id"] == id)
        }

        pub fn call(&mut self, name: &str, args: serde_json::Value) -> serde_json::Value {
            let id = self.request("tools/call", serde_json::json!({"name": name, "arguments": args}));
            self.reply(id, 20)["result"].clone()
        }

        pub fn tool_names(&mut self) -> Vec<String> {
            let id = self.request("tools/list", serde_json::json!({}));
            let r = self.reply(id, 10);
            r["result"]["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap().to_string()).collect()
        }

        pub fn list_changed(&mut self, secs: u64) {
            self.next("list_changed", secs, |v| v["method"] == "notifications/tools/list_changed");
        }
    }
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
        let p = agent_prompt(Some(&info), &[]);
        assert!(p.contains("PowerShell syntax") && p.contains("Windows (PowerShell 7), host pc"));
        assert!(agent_prompt(None, &["blender".into(), "browser".into()]).contains("(blender, browser)"));
    }

    fn server(name: &str, tools: &[&str]) -> RelayServer {
        RelayServer {
            name: name.into(),
            tools: tools.iter().map(|t| crate::proto::RelayTool { name: t.to_string(), title: None, description: String::new(), input_schema: json!({}), output_schema: None, annotations: None }).collect(),
        }
    }

    #[test]
    fn relayed_names_are_clean_short_and_unique() {
        let long = "a_really_long_tool_name_that_keeps_going_and_going_forever";
        let servers = vec![
            server("blender", &["get_scene_info", "run code!", "工具"]),
            server("my.server", &["x"]),
            server("my_server", &["x"]),
            server("an-extremely-long-server-name", &[long, &format!("{long}2")]),
            server("", &[""]),
        ];
        let names: Vec<String> = exposed_names(&servers).into_iter().map(|e| e.name).collect();
        assert_eq!(&names[..5], ["blender__get_scene_info", "blender__run_code_", "blender____", "my_server__x", "my_server__x_2"]);
        let re = |n: &str| !n.is_empty() && n.len() <= MAX_TOOL_NAME && n.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
        assert!(names.iter().all(|n| re(n) && n.contains("__")), "{names:?}");
        assert_eq!(format!("mcp__{SERVER_NAME}__{}", names[5]).len(), 64);
        assert_ne!(names[5], names[6], "long names stay apart");
        assert_eq!(names[7], "server__tool");
        let mut unique = names.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(unique.len(), names.len());
        // Same catalog, same names
        assert_eq!(exposed_names(&servers), exposed_names(&servers));
    }
}
