//! Client side: MCP servers that run on this computer (Blender, a browser, anything that speaks MCP over stdio) and
//! whose tools the agent on the server computer may call through the link, next to the built-in remote tools.
//!
//! SECURITY: servers are defined only here, in [`CONFIG_FILE`] next to the client's own settings, and run with this
//! user's rights. The server computer never sends server definitions, commands or environment: it can only call tools
//! of the servers this computer chose to run, by name, checked against that server's own tool list, and every call goes
//! through the client's "ask before running" approval like the built-in remote tools. Keep it that way: nothing that
//! arrives over the link may decide what gets started here.
//!
//! The config uses the usual format (Claude Desktop, Cursor, …):
//! `{"mcpServers": {"<name>": {"command": "...", "args": [...], "env": {...}, "cwd": "...", "disabled": false}}}`.
//! Entries with `url` (HTTP / SSE servers) are listed as unsupported instead of failing the file.
//!
//! Each server: spawned with the user's login-shell PATH (GUI apps on macOS start with a minimal one, so `npx`, `uvx`,
//! `python` wouldn't be found), newline-delimited JSON-RPC 2.0 on stdin / stdout, `initialize` →
//! `notifications/initialized` → `tools/list` (all pages); `notifications/tools/list_changed` lists again; calls can be
//! cancelled (`notifications/cancelled`). The stderr tail explains a failure. A server that dies is restarted after a
//! growing pause, a few times at most, then waits for a manual restart. Stopping kills the whole process tree.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::proto::{RelayServer, RelayTool};

/// File name of the config, in the client's config folder
pub const CONFIG_FILE: &str = "mcp.json";
/// MCP protocol version asked for; the server may answer with any of [`PROTOCOL_VERSIONS`]
pub const PROTOCOL_VERSION: &str = "2025-06-18";
pub const PROTOCOL_VERSIONS: [&str; 3] = ["2025-06-18", "2025-03-26", "2024-11-05"];
/// `npx` / `uvx` may download the server on first start
const INIT_TIMEOUT: Duration = Duration::from_secs(90);
const LIST_TIMEOUT: Duration = Duration::from_secs(30);
/// Longest a relayed tool call may run (renders, page loads…); the agent can cancel sooner
pub const CALL_TIMEOUT: Duration = Duration::from_secs(30 * 60);
/// Pauses before automatic restarts after a crash; after the last one the server waits for a manual restart
const BACKOFF: [Duration; 3] = [Duration::from_secs(2), Duration::from_secs(10), Duration::from_secs(30)];
/// A server that ran this long before dying gets its restarts back
const STABLE_AFTER: Duration = Duration::from_secs(60);
const STDERR_KEEP: usize = 4096;
const MAX_PAGES: usize = 100;

/// One entry of the config
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerSpec {
    pub name: String,
    pub disabled: bool,
    pub kind: SpecKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpecKind {
    Stdio { command: String, args: Vec<String>, env: BTreeMap<String, String>, cwd: Option<String> },
    /// Listed but not started (HTTP / SSE server, malformed entry): why
    Unsupported(String),
}

impl ServerSpec {
    /// `npx -y blender-mcp`
    pub fn command_line(&self) -> String {
        match &self.kind {
            SpecKind::Stdio { command, args, .. } => std::iter::once(command.as_str()).chain(args.iter().map(String::as_str)).collect::<Vec<_>>().join(" "),
            SpecKind::Unsupported(_) => String::new(),
        }
    }
}

fn as_text(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

/// Parse the config text. Err only when the file as a whole can't be read; bad entries become [`SpecKind::Unsupported`]
pub fn parse_config(text: &str) -> Result<Vec<ServerSpec>, String> {
    if text.trim().is_empty() {
        return Ok(Vec::new());
    }
    let root: Value = serde_json::from_str(text).map_err(|e| format!("{CONFIG_FILE}: {e}"))?;
    let Some(root) = root.as_object() else { return Err(format!("{CONFIG_FILE}: expected a JSON object")) };
    let Some(servers) = root.get("mcpServers") else { return Ok(Vec::new()) };
    let Some(servers) = servers.as_object() else { return Err(format!("{CONFIG_FILE}: \"mcpServers\" must be an object")) };
    let mut out = Vec::new();
    for (name, entry) in servers {
        let disabled = entry.get("disabled").and_then(Value::as_bool).unwrap_or(false);
        let kind = (|| {
            let Some(e) = entry.as_object() else { return SpecKind::Unsupported("not a JSON object".into()) };
            let ty = e.get("type").and_then(Value::as_str).unwrap_or("stdio");
            if e.contains_key("url") || matches!(ty, "http" | "sse" | "streamable-http" | "streamableHttp") {
                return SpecKind::Unsupported("HTTP / SSE servers aren't supported, only local (stdio) ones with \"command\"".into());
            }
            if ty != "stdio" {
                return SpecKind::Unsupported(format!("unknown type \"{ty}\""));
            }
            let Some(command) = e.get("command").and_then(Value::as_str).filter(|c| !c.trim().is_empty()) else {
                return SpecKind::Unsupported("missing \"command\"".into());
            };
            let args = match e.get("args") {
                None | Some(Value::Null) => Vec::new(),
                Some(Value::Array(a)) => match a.iter().map(as_text).collect::<Option<Vec<_>>>() {
                    Some(a) => a,
                    None => return SpecKind::Unsupported("\"args\" must be a list of strings".into()),
                },
                Some(_) => return SpecKind::Unsupported("\"args\" must be a list of strings".into()),
            };
            let env = match e.get("env") {
                None | Some(Value::Null) => BTreeMap::new(),
                Some(Value::Object(m)) => match m.iter().map(|(k, v)| as_text(v).map(|v| (k.clone(), v))).collect::<Option<BTreeMap<_, _>>>() {
                    Some(env) => env,
                    None => return SpecKind::Unsupported("\"env\" values must be strings".into()),
                },
                Some(_) => return SpecKind::Unsupported("\"env\" must be an object".into()),
            };
            let cwd = e.get("cwd").and_then(Value::as_str).map(str::to_string);
            SpecKind::Stdio { command: command.trim().to_string(), args, env, cwd }
        })();
        out.push(ServerSpec { name: name.clone(), disabled, kind });
    }
    Ok(out)
}

/// What a server is doing, for the client's list
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    Disabled,
    Unsupported(String),
    Starting,
    Running,
    /// `retry_in`: when it restarts by itself; None = waits for a manual restart
    Failed { reason: String, retry_at: Option<Instant> },
}

#[derive(Debug, Clone)]
pub struct ServerView {
    pub name: String,
    pub status: Status,
    pub tools: Vec<RelayTool>,
    pub command: String,
    /// Last lines the server wrote to stderr
    pub stderr: String,
}

/// An MCP result that reports `text` as a failed call
pub fn error_result(text: &str) -> Value {
    json!({ "content": [{ "type": "text", "text": text }], "isError": true })
}

type Notify = Arc<dyn Fn() + Send + Sync>;

struct HostInner {
    path: PathBuf,
    servers: Mutex<BTreeMap<String, Arc<Server>>>,
    /// Bumped whenever the catalog (running servers and their tools) may have changed
    gen: AtomicU64,
    notify: Mutex<Option<Notify>>,
    config_error: Mutex<Option<String>>,
    backoff: Vec<Duration>,
}

impl HostInner {
    fn changed(&self, catalog: bool) {
        if catalog {
            self.gen.fetch_add(1, Ordering::SeqCst);
        }
        if let Some(n) = self.notify.lock().unwrap().clone() {
            n();
        }
    }
}

/// The MCP servers of this computer. Dropping it stops them all
pub struct McpHost {
    inner: Arc<HostInner>,
}

impl McpHost {
    /// Nothing starts until [`McpHost::reload`]
    pub fn new(config: PathBuf) -> McpHost {
        McpHost::with_backoff(config, BACKOFF.to_vec())
    }

    /// Custom pauses between automatic restarts (tests)
    pub fn with_backoff(config: PathBuf, backoff: Vec<Duration>) -> McpHost {
        McpHost {
            inner: Arc::new(HostInner {
                path: config,
                servers: Mutex::new(BTreeMap::new()),
                gen: AtomicU64::new(1),
                notify: Mutex::new(None),
                config_error: Mutex::new(None),
                backoff,
            }),
        }
    }

    pub fn config_path(&self) -> &Path {
        &self.inner.path
    }

    /// Called from background threads whenever a status changes (repaint)
    pub fn set_notify(&self, f: impl Fn() + Send + Sync + 'static) {
        *self.inner.notify.lock().unwrap() = Some(Arc::new(f));
    }

    /// Changes whenever the catalog may have changed
    pub fn generation(&self) -> u64 {
        self.inner.gen.load(Ordering::SeqCst)
    }

    /// Why the config file couldn't be used (the servers keep running as they were)
    pub fn config_error(&self) -> Option<String> {
        self.inner.config_error.lock().unwrap().clone()
    }

    /// Create the config with an empty server list when it doesn't exist yet (before opening it in an editor)
    pub fn ensure_config(&self) -> std::io::Result<()> {
        if self.inner.path.exists() {
            return Ok(());
        }
        if let Some(dir) = self.inner.path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(&self.inner.path, "{\n  \"mcpServers\": {\n  }\n}\n")
    }

    /// Read the config again: start new / changed / failed servers, stop removed or disabled ones, leave running ones
    /// whose entry didn't change alone
    pub fn reload(&self) {
        let specs = match std::fs::read_to_string(&self.inner.path) {
            Ok(text) => parse_config(&text),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(e) => Err(format!("{}: {e}", self.inner.path.display())),
        };
        let specs = match specs {
            Ok(s) => s,
            Err(e) => {
                *self.inner.config_error.lock().unwrap() = Some(e);
                self.inner.changed(false);
                return;
            }
        };
        *self.inner.config_error.lock().unwrap() = None;
        let mut stop = Vec::new();
        {
            let mut servers = self.inner.servers.lock().unwrap();
            let names: Vec<String> = specs.iter().map(|s| s.name.clone()).collect();
            let gone: Vec<String> = servers.keys().filter(|n| !names.contains(n)).cloned().collect();
            for n in gone {
                stop.extend(servers.remove(&n));
            }
            for spec in specs {
                if let Some(old) = servers.get(&spec.name) {
                    let healthy = matches!(old.status(), Status::Running | Status::Starting);
                    if old.spec == spec && (healthy || matches!(old.status(), Status::Disabled | Status::Unsupported(_))) {
                        continue;
                    }
                    stop.extend(servers.remove(&spec.name));
                }
                servers.insert(spec.name.clone(), Server::start(&self.inner, spec));
            }
        }
        for s in stop {
            s.stop();
        }
        self.inner.changed(true);
    }

    /// Stop and start one server again (also after it gave up restarting)
    pub fn restart(&self, name: &str) {
        let old = self.inner.servers.lock().unwrap().remove(name);
        let Some(old) = old else { return };
        old.stop();
        let fresh = Server::start(&self.inner, old.spec.clone());
        self.inner.servers.lock().unwrap().insert(name.to_string(), fresh);
        self.inner.changed(true);
    }

    /// Turn a server on or off: written into the config file (`"disabled": true`), then applied
    pub fn set_enabled(&self, name: &str, enabled: bool) -> Result<(), String> {
        let text = std::fs::read_to_string(&self.inner.path).map_err(|e| e.to_string())?;
        let mut root: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
        let entry = root.get_mut("mcpServers").and_then(|s| s.get_mut(name)).and_then(Value::as_object_mut).ok_or_else(|| format!("no server named {name}"))?;
        if enabled {
            entry.remove("disabled");
        } else {
            entry.insert("disabled".into(), Value::Bool(true));
        }
        let mut out = serde_json::to_string_pretty(&root).map_err(|e| e.to_string())?;
        out.push('\n');
        std::fs::write(&self.inner.path, out).map_err(|e| e.to_string())?;
        self.reload();
        Ok(())
    }

    /// Every configured server, sorted by name
    pub fn servers(&self) -> Vec<ServerView> {
        let servers: Vec<Arc<Server>> = self.inner.servers.lock().unwrap().values().cloned().collect();
        servers
            .iter()
            .map(|s| {
                let st = s.state.lock().unwrap();
                ServerView {
                    name: s.spec.name.clone(),
                    status: st.status.clone(),
                    tools: st.tools.clone(),
                    command: s.spec.command_line(),
                    stderr: s.stderr.lock().unwrap().text(),
                }
            })
            .collect()
    }

    /// What the agent may call: running servers and their tools, sorted by server name
    pub fn catalog(&self) -> Vec<RelayServer> {
        let servers: Vec<Arc<Server>> = self.inner.servers.lock().unwrap().values().cloned().collect();
        servers
            .iter()
            .filter_map(|s| {
                let st = s.state.lock().unwrap();
                (st.status == Status::Running).then(|| RelayServer { name: s.spec.name.clone(), tools: st.tools.clone() })
            })
            .collect()
    }

    /// The tool as the server describes it (None: no such running server / tool)
    pub fn tool(&self, server: &str, tool: &str) -> Option<RelayTool> {
        let s = self.inner.servers.lock().unwrap().get(server).cloned()?;
        let st = s.state.lock().unwrap();
        (st.status == Status::Running).then(|| st.tools.iter().find(|t| t.name == tool).cloned()).flatten()
    }

    /// Call `tool` of `server` with `args`. Ok: the MCP `CallToolResult` as the server sent it (it may itself say
    /// `isError`); Err: why the call couldn't be made or finish (not running, unknown tool, cancelled, timed out…)
    pub fn call(&self, server: &str, tool: &str, args: Value, cancel: &AtomicBool) -> Result<Value, String> {
        let Some(s) = self.inner.servers.lock().unwrap().get(server).cloned() else {
            return Err(format!("There is no MCP server named \"{server}\" on the remote computer."));
        };
        let status = s.status();
        let proc = s.proc.lock().unwrap().clone();
        let Some(proc) = proc.filter(|_| status == Status::Running) else {
            let why = match status {
                Status::Disabled => "it is disabled".to_string(),
                Status::Starting => "it is still starting".to_string(),
                Status::Failed { reason, .. } => format!("it failed: {reason}"),
                Status::Unsupported(r) => r,
                Status::Running => "it just stopped".to_string(),
            };
            return Err(format!("The MCP server \"{server}\" on the remote computer is not running ({why})."));
        };
        if !s.state.lock().unwrap().tools.iter().any(|t| t.name == tool) {
            return Err(format!("The MCP server \"{server}\" on the remote computer has no tool \"{tool}\"."));
        }
        let args = if args.is_null() { json!({}) } else { args };
        let result = proc.request("tools/call", json!({ "name": tool, "arguments": args }), CALL_TIMEOUT, Some(cancel))?;
        if result.get("content").is_some_and(Value::is_array) || result.get("structuredContent").is_some() {
            Ok(result)
        } else {
            Err(format!("The MCP server \"{server}\" sent a malformed result (no content)."))
        }
    }

    /// Stop every server (also done on drop)
    pub fn stop_all(&self) {
        let all: Vec<Arc<Server>> = std::mem::take(&mut *self.inner.servers.lock().unwrap()).into_values().collect();
        for s in all {
            s.stop();
        }
        self.inner.changed(true);
    }
}

impl Drop for McpHost {
    fn drop(&mut self) {
        self.stop_all();
    }
}

#[derive(Default)]
struct Tail {
    buf: VecDeque<u8>,
}

impl Tail {
    fn push(&mut self, data: &[u8]) {
        self.buf.extend(data);
        while self.buf.len() > STDERR_KEEP {
            self.buf.pop_front();
        }
    }

    fn text(&self) -> String {
        let bytes: Vec<u8> = self.buf.iter().copied().collect();
        String::from_utf8_lossy(&bytes).trim().to_string()
    }

    /// Last few non-empty lines, for a one-line failure reason
    fn last_lines(&self, n: usize) -> String {
        let text = self.text();
        let lines: Vec<&str> = text.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
        lines[lines.len().saturating_sub(n)..].join(" · ")
    }
}

struct ServerState {
    status: Status,
    tools: Vec<RelayTool>,
}

struct Server {
    spec: ServerSpec,
    state: Mutex<ServerState>,
    stop: AtomicBool,
    wake: Mutex<Option<Sender<()>>>,
    proc: Mutex<Option<Arc<Proc>>>,
    stderr: Arc<Mutex<Tail>>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl Server {
    fn start(host: &Arc<HostInner>, spec: ServerSpec) -> Arc<Server> {
        let status = match (&spec.kind, spec.disabled) {
            (SpecKind::Unsupported(why), _) => Status::Unsupported(why.clone()),
            (_, true) => Status::Disabled,
            _ => Status::Starting,
        };
        let run = status == Status::Starting;
        let (tx, rx) = mpsc::channel();
        let server = Arc::new(Server {
            spec,
            state: Mutex::new(ServerState { status, tools: Vec::new() }),
            stop: AtomicBool::new(false),
            wake: Mutex::new(Some(tx)),
            proc: Mutex::new(None),
            stderr: Arc::new(Mutex::new(Tail::default())),
            thread: Mutex::new(None),
        });
        if run {
            let (host, s) = (Arc::downgrade(host), server.clone());
            let t = std::thread::Builder::new().name(format!("mcp-{}", server.spec.name)).spawn(move || supervise(&host, &s, &rx));
            *server.thread.lock().unwrap() = t.ok();
        }
        server
    }

    fn status(&self) -> Status {
        self.state.lock().unwrap().status.clone()
    }

    fn wake(&self) {
        if let Some(tx) = self.wake.lock().unwrap().as_ref() {
            let _ = tx.send(());
        }
    }

    /// Kill the process tree and wait for the supervisor to finish
    fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(p) = self.proc.lock().unwrap().take() {
            p.kill();
        }
        self.wake();
        if let Some(t) = self.thread.lock().unwrap().take() {
            let _ = t.join();
        }
    }
}

/// Run the server, restart it after a crash (with growing pauses, a few times at most)
fn supervise(host: &std::sync::Weak<HostInner>, srv: &Arc<Server>, wake: &Receiver<()>) {
    let SpecKind::Stdio { .. } = &srv.spec.kind else { return };
    let set = |status: Status, tools: Option<Vec<RelayTool>>| {
        {
            let mut st = srv.state.lock().unwrap();
            st.status = status;
            if let Some(t) = tools {
                st.tools = t;
            }
        }
        if let Some(h) = host.upgrade() {
            h.changed(true);
        }
    };
    let backoff = host.upgrade().map(|h| h.backoff.clone()).unwrap_or_default();
    let mut tries = 0usize;
    loop {
        if srv.stop.load(Ordering::SeqCst) {
            return;
        }
        set(Status::Starting, Some(Vec::new()));
        let started = Instant::now();
        let (reason, retry) = match launch(&srv.spec, &srv.stderr) {
            Err(e) => (e, false),
            Ok(proc) => {
                *srv.proc.lock().unwrap() = Some(proc.clone());
                if srv.stop.load(Ordering::SeqCst) {
                    proc.kill();
                    return;
                }
                let reason = match handshake(&proc).and_then(|()| list_tools(&proc)) {
                    Err(e) => e,
                    Ok(tools) => {
                        set(Status::Running, Some(tools));
                        // Running: wait for a list change, the process to end, or a stop
                        loop {
                            let _ = wake.recv_timeout(Duration::from_millis(500));
                            if srv.stop.load(Ordering::SeqCst) {
                                proc.kill();
                                return;
                            }
                            if !proc.alive.load(Ordering::SeqCst) {
                                break;
                            }
                            if proc.relist.swap(false, Ordering::SeqCst) {
                                if let Ok(tools) = list_tools(&proc) {
                                    set(Status::Running, Some(tools));
                                }
                            }
                        }
                        String::new()
                    }
                };
                proc.kill();
                *srv.proc.lock().unwrap() = None;
                if srv.stop.load(Ordering::SeqCst) {
                    return;
                }
                let exit = proc.exit_text();
                let until = Instant::now() + Duration::from_millis(500);
                while !proc.stderr_done.load(Ordering::SeqCst) && Instant::now() < until {
                    std::thread::sleep(Duration::from_millis(10));
                }
                let tail = srv.stderr.lock().unwrap().last_lines(3);
                let reason = [reason, exit, tail].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(": ");
                (reason, true)
            }
        };
        if started.elapsed() > STABLE_AFTER {
            tries = 0;
        }
        tries += 1;
        let pause = backoff.get(tries - 1).copied().filter(|_| retry);
        let Some(pause) = pause else {
            set(Status::Failed { reason, retry_at: None }, Some(Vec::new()));
            return;
        };
        let until = Instant::now() + pause;
        set(Status::Failed { reason, retry_at: Some(until) }, Some(Vec::new()));
        while Instant::now() < until {
            let _ = wake.recv_timeout(until.saturating_duration_since(Instant::now()));
            if srv.stop.load(Ordering::SeqCst) {
                return;
            }
        }
    }
}

/// A running server process and its JSON-RPC connection
struct Proc {
    child: Mutex<Child>,
    stdin: Mutex<Option<ChildStdin>>,
    pending: Mutex<HashMap<i64, Sender<Result<Value, String>>>>,
    next: AtomicI64,
    alive: AtomicBool,
    relist: AtomicBool,
    killed: AtomicBool,
    exit: Mutex<Option<String>>,
    /// stderr fully read (the failure reason is complete)
    stderr_done: Arc<AtomicBool>,
}

impl Proc {
    fn write(&self, msg: &Value) -> Result<(), String> {
        let mut line = serde_json::to_string(msg).map_err(|e| e.to_string())?;
        line.push('\n');
        let mut stdin = self.stdin.lock().unwrap();
        let Some(w) = stdin.as_mut() else { return Err("the server's input is closed".into()) };
        w.write_all(line.as_bytes()).and_then(|()| w.flush()).map_err(|e| format!("can't write to the server: {e}"))
    }

    fn notify(&self, method: &str, params: Option<Value>) {
        let mut msg = json!({ "jsonrpc": "2.0", "method": method });
        if let Some(p) = params {
            msg["params"] = p;
        }
        let _ = self.write(&msg);
    }

    /// Send a request and wait for its answer; `cancel` set → `notifications/cancelled` and give up
    fn request(&self, method: &str, params: Value, timeout: Duration, cancel: Option<&AtomicBool>) -> Result<Value, String> {
        let id = self.next.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = mpsc::channel();
        self.pending.lock().unwrap().insert(id, tx);
        if let Err(e) = self.write(&json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params })) {
            self.pending.lock().unwrap().remove(&id);
            return Err(e);
        }
        let deadline = Instant::now() + timeout;
        loop {
            match rx.recv_timeout(Duration::from_millis(50)) {
                Ok(r) => return r,
                Err(mpsc::RecvTimeoutError::Disconnected) => return Err("the MCP server exited".into()),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
            let cancelled = cancel.is_some_and(|c| c.load(Ordering::SeqCst));
            if cancelled || Instant::now() > deadline {
                self.pending.lock().unwrap().remove(&id);
                let reason = if cancelled { "cancelled" } else { "timed out" };
                self.notify("notifications/cancelled", Some(json!({ "requestId": id, "reason": reason })));
                return Err(if cancelled { "cancelled".into() } else { format!("{method}: no answer within {}s", timeout.as_secs()) });
            }
        }
    }

    fn kill(&self) {
        if self.killed.swap(true, Ordering::SeqCst) {
            return;
        }
        // Closing stdin first lets a well-behaved server exit; the tree is killed right after anyway
        self.stdin.lock().unwrap().take();
        let mut child = self.child.lock().unwrap();
        crate::exec::kill_tree(&mut child);
        let _ = child.wait();
    }

    /// "exit code 1" once the process ended by itself
    fn exit_text(&self) -> String {
        if let Some(e) = self.exit.lock().unwrap().clone() {
            return e;
        }
        let status = self.child.lock().unwrap().try_wait().ok().flatten();
        let text = match status {
            Some(s) => match s.code() {
                Some(c) => format!("exited with code {c}"),
                None => "killed by a signal".to_string(),
            },
            None => String::new(),
        };
        *self.exit.lock().unwrap() = Some(text.clone());
        text
    }
}

/// The user's login-shell PATH (macOS GUI apps start with `/usr/bin:/bin:/usr/sbin:/sbin`), merged with this process's
/// PATH and the usual tool folders. Looked up once
pub fn login_path() -> String {
    static PATH: OnceLock<String> = OnceLock::new();
    PATH.get_or_init(|| {
        let mut dirs: Vec<PathBuf> = Vec::new();
        #[cfg(unix)]
        if let Some(p) = shell_path() {
            dirs.extend(std::env::split_paths(&p));
        }
        if let Some(p) = std::env::var_os("PATH") {
            dirs.extend(std::env::split_paths(&p));
        }
        #[cfg(unix)]
        {
            let home = crate::exec::home_dir();
            for d in [home.join(".local/bin"), home.join(".cargo/bin"), PathBuf::from("/opt/homebrew/bin"), PathBuf::from("/usr/local/bin")] {
                if d.is_dir() {
                    dirs.push(d);
                }
            }
        }
        let mut seen = Vec::new();
        dirs.retain(|d| !d.as_os_str().is_empty() && !seen.contains(d) && {
            seen.push(d.clone());
            true
        });
        std::env::join_paths(dirs).map(|p| p.to_string_lossy().into_owned()).unwrap_or_default()
    })
    .clone()
}

/// PATH as the user's login shell sets it (same shell the remote commands run in); None after 5 s or on failure
#[cfg(unix)]
fn shell_path() -> Option<String> {
    let crate::exec::Shell::Posix(sh) = crate::exec::Shell::detect() else { return None };
    let mut child = Command::new(sh)
        .args(["-l", "-c", "printf '%s' \"$PATH\""])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .ok()?;
    let mut out = child.stdout.take()?;
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut s = String::new();
        let _ = out.read_to_string(&mut s);
        let _ = tx.send(s);
    });
    let got = rx.recv_timeout(Duration::from_secs(5)).ok();
    if got.is_none() {
        crate::exec::kill_tree(&mut child);
    }
    let _ = child.wait();
    // Profiles may print things: PATH is the last line
    got.and_then(|s| s.lines().last().map(str::to_string)).filter(|p| p.contains('/'))
}

#[cfg(unix)]
use std::os::unix::process::CommandExt as _;

/// Find `command` like a shell would: as is when it has a folder in it, else in `path` (Windows: with PATHEXT, so
/// `npx` finds `npx.cmd`; std runs `.cmd` / `.bat` through cmd.exe with safe quoting)
pub fn resolve_command(command: &str, path: &str) -> Result<PathBuf, String> {
    let expanded = match command.strip_prefix("~/").or_else(|| command.strip_prefix("~\\")) {
        Some(rest) => crate::exec::home_dir().join(rest),
        None => PathBuf::from(command),
    };
    if expanded.components().count() > 1 || expanded.is_absolute() {
        return Ok(expanded);
    }
    let exts: Vec<String> = if cfg!(windows) {
        let pathext = std::env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".into());
        let mut e: Vec<String> = pathext.split(';').filter(|s| !s.is_empty()).map(str::to_string).collect();
        if Path::new(command).extension().is_some() {
            e.insert(0, String::new());
        }
        e
    } else {
        vec![String::new()]
    };
    for dir in std::env::split_paths(path) {
        for ext in &exts {
            let candidate = dir.join(format!("{command}{ext}"));
            if is_executable(&candidate) {
                return Ok(candidate);
            }
        }
    }
    Err(format!("\"{command}\" was not found (searched the login shell's PATH)"))
}

fn is_executable(p: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(p) else { return false };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.is_file() && meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        meta.is_file()
    }
}

fn launch(spec: &ServerSpec, stderr_tail: &Arc<Mutex<Tail>>) -> Result<Arc<Proc>, String> {
    let SpecKind::Stdio { command, args, env, cwd } = &spec.kind else { return Err("not a stdio server".into()) };
    let path = env.get("PATH").cloned().unwrap_or_else(login_path);
    let program = resolve_command(command, &path)?;
    let mut cmd = Command::new(&program);
    cmd.args(args)
        .env("PATH", &path)
        .envs(env)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let home = crate::exec::home_dir();
    let dir = cwd.as_deref().map(|c| match c.strip_prefix("~/").or_else(|| c.strip_prefix("~\\")) {
        Some(rest) => home.join(rest),
        None => home.join(c),
    });
    cmd.current_dir(dir.filter(|d| d.is_dir()).unwrap_or(home));
    // Own process group (Unix) / no console window (Windows): the tree can be killed as a whole and nothing flashes up
    #[cfg(unix)]
    cmd.process_group(0);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = cmd.spawn().map_err(|e| format!("can't start {}: {e}", program.display()))?;
    let stdin = child.stdin.take();
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let proc = Arc::new(Proc {
        child: Mutex::new(child),
        stdin: Mutex::new(stdin),
        pending: Mutex::new(HashMap::new()),
        next: AtomicI64::new(1),
        alive: AtomicBool::new(true),
        relist: AtomicBool::new(false),
        killed: AtomicBool::new(false),
        exit: Mutex::new(None),
        stderr_done: Arc::new(AtomicBool::new(stderr.is_none())),
    });
    if let Some(mut err) = stderr {
        let (tail, done) = (stderr_tail.clone(), proc.stderr_done.clone());
        std::thread::spawn(move || {
            let mut buf = [0u8; 4096];
            while let Ok(n) = err.read(&mut buf) {
                if n == 0 {
                    break;
                }
                tail.lock().unwrap().push(&buf[..n]);
            }
            done.store(true, Ordering::SeqCst);
        });
    }
    if let Some(out) = stdout {
        let p = proc.clone();
        std::thread::spawn(move || read_loop(&p, out));
    }
    Ok(proc)
}

/// Answers, notifications and requests from the server
fn read_loop(proc: &Arc<Proc>, out: impl Read) {
    let mut reader = BufReader::new(out);
    let mut line = Vec::new();
    loop {
        line.clear();
        match reader.read_until(b'\n', &mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        // Not JSON (a banner some servers print on stdout): skip it
        let Ok(msg) = serde_json::from_slice::<Value>(&line) else {
            log::debug!("mcp: skipped a line that isn't JSON");
            continue;
        };
        let method = msg.get("method").and_then(Value::as_str);
        match (method, msg.get("id")) {
            (None, Some(id)) => {
                let Some(id) = id.as_i64() else { continue };
                let Some(tx) = proc.pending.lock().unwrap().remove(&id) else { continue };
                let r = match (msg.get("result"), msg.get("error")) {
                    (Some(r), _) => Ok(r.clone()),
                    (None, Some(e)) => Err(format!(
                        "{} (error {})",
                        e.get("message").and_then(Value::as_str).unwrap_or("error"),
                        e.get("code").and_then(Value::as_i64).unwrap_or(0)
                    )),
                    (None, None) => Err("empty answer".into()),
                };
                let _ = tx.send(r);
            }
            (Some(m), Some(id)) => {
                // Requests from the server: we offer no roots, sampling or elicitation
                let reply = match m {
                    "ping" => json!({ "jsonrpc": "2.0", "id": id, "result": {} }),
                    "roots/list" => json!({ "jsonrpc": "2.0", "id": id, "result": { "roots": [] } }),
                    _ => json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32601, "message": format!("{m} is not supported by CompassOne Client") } }),
                };
                let _ = proc.write(&reply);
            }
            (Some("notifications/tools/list_changed"), None) => proc.relist.store(true, Ordering::SeqCst),
            _ => {}
        }
    }
    proc.alive.store(false, Ordering::SeqCst);
    // Waiting callers get "exited" (their senders are dropped)
    proc.pending.lock().unwrap().clear();
}

fn handshake(proc: &Proc) -> Result<(), String> {
    let init = json!({
        "protocolVersion": PROTOCOL_VERSION,
        "capabilities": {},
        "clientInfo": { "name": "compassone-client", "version": env!("CARGO_PKG_VERSION") },
    });
    let r = proc.request("initialize", init, INIT_TIMEOUT, None).map_err(|e| format!("initialize failed: {e}"))?;
    let version = r.get("protocolVersion").and_then(Value::as_str).unwrap_or("");
    if !PROTOCOL_VERSIONS.contains(&version) {
        return Err(format!("unsupported MCP protocol version \"{version}\""));
    }
    proc.notify("notifications/initialized", None);
    Ok(())
}

/// All pages of `tools/list`
fn list_tools(proc: &Proc) -> Result<Vec<RelayTool>, String> {
    let mut tools = Vec::new();
    let mut cursor: Option<Value> = None;
    for _ in 0..MAX_PAGES {
        let params = match &cursor {
            Some(c) => json!({ "cursor": c }),
            None => json!({}),
        };
        let r = proc.request("tools/list", params, LIST_TIMEOUT, None).map_err(|e| format!("tools/list failed: {e}"))?;
        for t in r.get("tools").and_then(Value::as_array).into_iter().flatten() {
            let Some(name) = t.get("name").and_then(Value::as_str).filter(|n| !n.is_empty()) else { continue };
            if tools.iter().any(|x: &RelayTool| x.name == name) {
                continue;
            }
            tools.push(RelayTool {
                name: name.to_string(),
                title: t.get("title").and_then(Value::as_str).map(str::to_string),
                description: t.get("description").and_then(Value::as_str).unwrap_or("").to_string(),
                input_schema: t.get("inputSchema").filter(|s| s.is_object()).cloned().unwrap_or_else(|| json!({ "type": "object" })),
                output_schema: t.get("outputSchema").filter(|s| s.is_object()).cloned(),
                annotations: t.get("annotations").filter(|a| a.is_object()).cloned(),
            });
        }
        cursor = r.get("nextCursor").filter(|c| !c.is_null()).cloned();
        if cursor.is_none() {
            break;
        }
    }
    Ok(tools)
}

/// Short text for logs and the activity list: text parts, `[image image/png 1.2 MB]` for images, `[resource …]`
pub fn result_summary(result: &Value, max_chars: usize) -> String {
    let mut parts = Vec::new();
    for c in result.get("content").and_then(Value::as_array).into_iter().flatten() {
        match c.get("type").and_then(Value::as_str) {
            Some("text") => parts.push(c.get("text").and_then(Value::as_str).unwrap_or("").to_string()),
            Some(kind @ ("image" | "audio")) => {
                let mime = c.get("mimeType").and_then(Value::as_str).unwrap_or("");
                let bytes = c.get("data").and_then(Value::as_str).map(|d| d.len() / 4 * 3).unwrap_or(0);
                parts.push(format!("[{kind} {mime} {}]", human_bytes(bytes)));
            }
            Some("resource") | Some("resource_link") => {
                let uri = c.get("resource").and_then(|r| r.get("uri")).or_else(|| c.get("uri")).and_then(Value::as_str).unwrap_or("");
                parts.push(format!("[resource {uri}]"));
            }
            Some(other) => parts.push(format!("[{other}]")),
            None => {}
        }
    }
    if parts.is_empty() {
        if let Some(s) = result.get("structuredContent") {
            parts.push(s.to_string());
        }
    }
    let text = parts.join("\n");
    if text.chars().count() > max_chars {
        let mut t: String = text.chars().take(max_chars).collect();
        t.push('…');
        t
    } else {
        text
    }
}

fn human_bytes(n: usize) -> String {
    match n {
        0..1000 => format!("{n} B"),
        1000..1_000_000 => format!("{:.0} KB", n as f64 / 1e3),
        _ => format!("{:.1} MB", n as f64 / 1e6),
    }
}

/// A small MCP server for tests, run as a child process: the test binary starts itself again with
/// [`fake::ENV`] set and a test filter that only matches its `fake_mcp_server_entry` test, which calls [`fake::run`].
/// libtest prints a header line on stdout first, which the host skips like any non-JSON line.
#[cfg(any(test, feature = "test-support"))]
pub mod fake {
    use super::*;

    pub const ENV: &str = "VG_FAKE_MCP";
    /// Set: write this to stderr and exit with code 1 right away (a server that can't start)
    pub const EXIT_AT_START: &str = "VG_FAKE_MCP_EXIT";

    /// Config entry that starts the fake server from the test binary `exe`
    pub fn spec(exe: &Path, env: &[(&str, &str)]) -> Value {
        let mut e = serde_json::Map::new();
        e.insert(ENV.into(), "1".into());
        for (k, v) in env {
            e.insert((*k).into(), (*v).into());
        }
        json!({
            "command": exe.to_string_lossy(),
            "args": ["fake_mcp_server_entry", "--nocapture", "--test-threads=1", "-q"],
            "env": e,
        })
    }

    /// Deterministic bytes for the image tool
    pub fn image_bytes(n: usize) -> Vec<u8> {
        (0..n).map(|i| (i * 31 % 251) as u8).collect()
    }

    fn tools(extra: bool) -> Vec<Value> {
        let mut t = vec![
            json!({"name":"echo","description":"Echo the text back","inputSchema":{"type":"object","properties":{"text":{"type":"string"}}},"annotations":{"readOnlyHint":true}}),
            json!({"name":"image","description":"Return text and an image of `bytes` bytes","inputSchema":{"type":"object","properties":{"bytes":{"type":"integer"}}}}),
            json!({"name":"slow","description":"Wait until cancelled (or 30 s)","inputSchema":{"type":"object"}}),
            json!({"name":"crash","description":"Exit at once","inputSchema":{"type":"object"}}),
            json!({"name":"add_tool","description":"Add the tool `extra` and announce the change","inputSchema":{"type":"object"}}),
            json!({"name":"spawn_child","description":"Start a background `sleep 60` and return its pid","inputSchema":{"type":"object"}}),
            json!({"name":"fail","description":"A call that reports an error","inputSchema":{"type":"object"}}),
            json!({"name":"weird name.with/chars and a very long tail that goes on and on","description":"Name needs cleaning","inputSchema":{"type":"object"}}),
        ];
        if extra {
            t.push(json!({"name":"extra","description":"Appeared later","inputSchema":{"type":"object"}}));
        }
        t
    }

    /// Serve on stdin / stdout until stdin closes, then exit the process
    pub fn run() -> ! {
        if let Ok(msg) = std::env::var(EXIT_AT_START) {
            eprintln!("{msg}");
            std::process::exit(1);
        }
        let out = Arc::new(Mutex::new(std::io::stdout()));
        let send = {
            let out = out.clone();
            move |v: Value| {
                let mut o = out.lock().unwrap();
                let _ = writeln!(o, "{v}");
                let _ = o.flush();
            }
        };
        let extra = Arc::new(AtomicBool::new(false));
        let cancelled: Arc<Mutex<Vec<Value>>> = Arc::default();
        let stdin = std::io::stdin();
        for line in stdin.lock().lines() {
            let Ok(line) = line else { break };
            let Ok(msg) = serde_json::from_str::<Value>(&line) else { continue };
            let id = msg.get("id").cloned();
            let method = msg.get("method").and_then(Value::as_str).unwrap_or("").to_string();
            let params = msg.get("params").cloned().unwrap_or(Value::Null);
            let Some(id) = id else {
                if method == "notifications/cancelled" {
                    cancelled.lock().unwrap().push(params["requestId"].clone());
                }
                continue;
            };
            let reply = |result: Value| json!({"jsonrpc":"2.0","id":id,"result":result});
            match method.as_str() {
                "initialize" => send(reply(json!({
                    "protocolVersion": params["protocolVersion"],
                    "capabilities": {"tools": {"listChanged": true}},
                    "serverInfo": {"name": "fake", "version": "1"},
                }))),
                "ping" => send(reply(json!({}))),
                "tools/list" => {
                    // Two tools per page
                    let all = tools(extra.load(Ordering::SeqCst));
                    let start: usize = params.get("cursor").and_then(Value::as_str).and_then(|c| c.parse().ok()).unwrap_or(0);
                    let end = (start + 2).min(all.len());
                    let mut r = json!({"tools": all[start..end]});
                    if end < all.len() {
                        r["nextCursor"] = json!(end.to_string());
                    }
                    send(reply(r));
                }
                "tools/call" => {
                    let (send, extra, cancelled) = (send.clone(), extra.clone(), cancelled.clone());
                    std::thread::spawn(move || {
                        let args = &params["arguments"];
                        let reply = |result: Value| json!({"jsonrpc":"2.0","id":id,"result":result});
                        match params["name"].as_str().unwrap_or("") {
                            "echo" => send(reply(json!({"content":[{"type":"text","text":args["text"]}]}))),
                            "image" => {
                                let n = args["bytes"].as_u64().unwrap_or(10) as usize;
                                let data = crate::files::b64::encode(&image_bytes(n));
                                send(reply(json!({"content":[{"type":"text","text":"here"},{"type":"image","data":data,"mimeType":"image/png"}],"structuredContent":{"bytes":n}})));
                            }
                            "slow" => {
                                let until = Instant::now() + Duration::from_secs(30);
                                while Instant::now() < until {
                                    if cancelled.lock().unwrap().contains(&id) {
                                        // Cancelled requests get no answer
                                        return;
                                    }
                                    std::thread::sleep(Duration::from_millis(20));
                                }
                                send(reply(json!({"content":[{"type":"text","text":"slow done"}]})));
                            }
                            "crash" => std::process::exit(3),
                            "add_tool" => {
                                extra.store(true, Ordering::SeqCst);
                                send(reply(json!({"content":[{"type":"text","text":"added"}]})));
                                send(json!({"jsonrpc":"2.0","method":"notifications/tools/list_changed"}));
                            }
                            "spawn_child" => {
                                let pid = Command::new("sleep").arg("60").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().map(|c| c.id()).unwrap_or(0);
                                send(reply(json!({"content":[{"type":"text","text":pid.to_string()}]})));
                            }
                            "fail" => send(reply(json!({"content":[{"type":"text","text":"it broke"}],"isError":true}))),
                            other => send(json!({"jsonrpc":"2.0","id":id,"error":{"code":-32602,"message":format!("unknown tool {other}")}})),
                        }
                    });
                }
                _ => send(json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":"method not found"}})),
            }
        }
        std::process::exit(0)
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    /// The child-process side of every test that uses the fake server (see [`fake`]); does nothing in a normal run
    #[test]
    fn fake_mcp_server_entry() {
        if std::env::var_os(fake::ENV).is_some() {
            fake::run();
        }
    }

    fn wait(what: &str, secs: u64, mut f: impl FnMut() -> bool) {
        let until = Instant::now() + Duration::from_secs(secs);
        while !f() {
            assert!(Instant::now() < until, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn write_config(path: &Path, servers: Value) {
        std::fs::write(path, serde_json::to_string_pretty(&json!({ "mcpServers": servers })).unwrap()).unwrap();
    }

    fn status(host: &McpHost, name: &str) -> Option<Status> {
        host.servers().into_iter().find(|s| s.name == name).map(|s| s.status)
    }

    fn alive(pid: i32) -> bool {
        // SAFETY: signal 0 only checks that the process exists
        unsafe { libc::kill(pid, 0) == 0 }
    }

    #[test]
    fn config_parsing() {
        let specs = parse_config(
            r#"{"mcpServers": {
                "a": {"command": "npx", "args": ["-y", "x", 3], "env": {"K": "v"}},
                "b": {"url": "http://localhost:1/mcp"},
                "c": {"command": "x", "disabled": true},
                "d": {"args": []},
                "e": 5
            }, "other": 1}"#,
        )
        .unwrap();
        assert_eq!(specs.len(), 5);
        assert_eq!(specs[0].command_line(), "npx -y x 3");
        assert!(matches!(&specs[1].kind, SpecKind::Unsupported(r) if r.contains("HTTP")));
        assert!(specs[2].disabled);
        assert!(matches!(&specs[3].kind, SpecKind::Unsupported(r) if r.contains("command")));
        assert!(matches!(&specs[4].kind, SpecKind::Unsupported(_)));
        assert!(parse_config("{nope").is_err());
        assert!(parse_config("").unwrap().is_empty());
        assert!(parse_config("{}").unwrap().is_empty());
    }

    #[test]
    fn resolves_commands_on_the_path() {
        let dir = tempfile::tempdir().unwrap();
        let tool = dir.path().join("mytool");
        std::fs::write(&tool, "#!/bin/sh\n").unwrap();
        let path = std::env::join_paths([dir.path()]).unwrap().to_string_lossy().into_owned();
        assert!(resolve_command("mytool", &path).is_err(), "not executable yet");
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(resolve_command("mytool", &path).unwrap(), tool);
        assert_eq!(resolve_command("/bin/sh", "").unwrap(), PathBuf::from("/bin/sh"));
        assert!(resolve_command("surely-not-a-command-xyz", &path).unwrap_err().contains("not found"));
        // The login PATH has at least the system folders
        assert!(login_path().split(':').any(|d| d == "/bin" || d == "/usr/bin"), "{}", login_path());
    }

    #[test]
    fn summaries_mark_images() {
        let r = json!({"content":[{"type":"text","text":"hi"},{"type":"image","data":"AAAA","mimeType":"image/png"}]});
        assert_eq!(result_summary(&r, 100), "hi\n[image image/png 3 B]");
    }

    /// Start, list (paginated), call (text, image, error), list_changed, cancel, crash with backoff, disable, reload,
    /// a server that can't start, an unknown command, and no processes left behind
    #[test]
    fn host_lifecycle() {
        let exe = std::env::current_exe().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join(CONFIG_FILE);
        write_config(
            &cfg,
            json!({
                "fake": fake::spec(&exe, &[]),
                "broken": fake::spec(&exe, &[(fake::EXIT_AT_START, "boom: missing API key")]),
                "nocmd": {"command": "surely-not-a-command-xyz"},
                "web": {"url": "http://localhost:9/mcp"},
            }),
        );
        let host = McpHost::with_backoff(cfg.clone(), vec![Duration::from_millis(100), Duration::from_millis(200)]);
        let gen0 = host.generation();
        host.reload();
        wait("fake running", 30, || status(&host, "fake") == Some(Status::Running));
        assert!(host.generation() > gen0);
        // All pages listed, in order
        let names: Vec<String> = host.catalog()[0].tools.iter().map(|t| t.name.clone()).collect();
        assert_eq!(names.len(), 8, "{names:?}");
        assert_eq!(&names[..3], ["echo", "image", "slow"]);
        assert!(host.tool("fake", "echo").unwrap().read_only());
        assert!(matches!(status(&host, "web"), Some(Status::Unsupported(_))));
        // A command that isn't there fails at once, without retrying
        wait("nocmd failed", 10, || matches!(status(&host, "nocmd"), Some(Status::Failed { retry_at: None, .. })));
        let Some(Status::Failed { reason, .. }) = status(&host, "nocmd") else { unreachable!() };
        assert!(reason.contains("not found"), "{reason}");
        // A server that exits at start: retried a couple of times, then gives up with its stderr as the reason
        wait("broken gave up", 30, || matches!(status(&host, "broken"), Some(Status::Failed { retry_at: None, .. })));
        let Some(Status::Failed { reason, .. }) = status(&host, "broken") else { unreachable!() };
        assert!(reason.contains("boom: missing API key") && reason.contains("code 1"), "{reason}");
        assert_eq!(host.catalog().len(), 1);

        // Calls
        let no = AtomicBool::new(false);
        let r = host.call("fake", "echo", json!({"text": "héllo"}), &no).unwrap();
        assert_eq!(r["content"][0]["text"], "héllo");
        let r = host.call("fake", "image", json!({"bytes": 1000}), &no).unwrap();
        assert_eq!(crate::files::b64::decode(r["content"][1]["data"].as_str().unwrap()).unwrap(), fake::image_bytes(1000));
        assert_eq!(r["structuredContent"]["bytes"], 1000);
        assert_eq!(host.call("fake", "fail", json!({}), &no).unwrap()["isError"], true);
        assert!(host.call("fake", "nope", json!({}), &no).unwrap_err().contains("no tool"));
        assert!(host.call("nobody", "echo", json!({}), &no).unwrap_err().contains("no MCP server"));
        assert!(host.call("broken", "echo", json!({}), &no).unwrap_err().contains("not running"));

        // list_changed: the new tool shows up
        let g = host.generation();
        host.call("fake", "add_tool", json!({}), &no).unwrap();
        wait("extra tool", 10, || host.tool("fake", "extra").is_some());
        assert!(host.generation() > g);

        // Cancel a slow call
        let cancel = Arc::new(AtomicBool::new(false));
        let c2 = cancel.clone();
        let t = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            c2.store(true, Ordering::SeqCst);
        });
        let started = Instant::now();
        assert_eq!(host.call("fake", "slow", json!({}), &cancel).unwrap_err(), "cancelled");
        assert!(started.elapsed() < Duration::from_secs(5));
        t.join().unwrap();
        // Still usable afterwards
        assert!(host.call("fake", "echo", json!({"text": "x"}), &no).is_ok());

        // A background child of the server dies with it; a crash restarts the server after the pause
        let pid: i32 = host.call("fake", "spawn_child", json!({}), &no).unwrap()["content"][0]["text"].as_str().unwrap().parse().unwrap();
        assert!(pid > 0 && alive(pid));
        let _ = host.call("fake", "crash", json!({}), &no);
        wait("restarting", 10, || matches!(status(&host, "fake"), Some(Status::Failed { retry_at: Some(_), .. }) | Some(Status::Starting)));
        wait("running again", 30, || status(&host, "fake") == Some(Status::Running));
        assert!(host.tool("fake", "extra").is_none(), "a fresh process starts over");

        // Disable through the config file: stopped, kills its tree
        let pid: i32 = host.call("fake", "spawn_child", json!({}), &no).unwrap()["content"][0]["text"].as_str().unwrap().parse().unwrap();
        host.set_enabled("fake", false).unwrap();
        assert_eq!(status(&host, "fake"), Some(Status::Disabled));
        assert!(std::fs::read_to_string(&cfg).unwrap().contains("\"disabled\": true"));
        assert!(host.catalog().is_empty());
        wait("child killed", 5, || !alive(pid));
        assert!(host.call("fake", "echo", json!({}), &no).unwrap_err().contains("disabled"));
        host.set_enabled("fake", true).unwrap();
        wait("enabled again", 30, || status(&host, "fake") == Some(Status::Running));

        // Reload with a broken file keeps things as they are; a fixed file applies (servers removed / added)
        std::fs::write(&cfg, "{ broken").unwrap();
        host.reload();
        assert!(host.config_error().is_some());
        assert_eq!(status(&host, "fake"), Some(Status::Running));
        write_config(&cfg, json!({ "other": fake::spec(&exe, &[]) }));
        host.reload();
        assert!(host.config_error().is_none());
        assert_eq!(status(&host, "fake"), None);
        wait("other running", 30, || status(&host, "other") == Some(Status::Running));
        // Manual restart
        host.restart("other");
        wait("restarted", 30, || status(&host, "other") == Some(Status::Running));
        let pid: i32 = host.call("other", "spawn_child", json!({}), &no).unwrap()["content"][0]["text"].as_str().unwrap().parse().unwrap();
        drop(host);
        wait("everything stopped", 5, || !alive(pid));
    }
}
