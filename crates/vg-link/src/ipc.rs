//! Local socket between CompassOne and the `compassone mcp` bridge processes that the agents (claude / codex / copilot) start.
//!
//! One connection per call: the bridge writes one JSON line ([`Call`]), the app answers with one JSON line (an
//! [`Output`] for info and requests, [`PaneTools`] for the relayed tools, `{"gen":N}` for a change, the MCP result of a
//! relayed tool call). The bridge closing its end means the agent cancelled the call; the app then cancels the request
//! on the client.
//! The socket lives in the per-user run directory with 0600 permissions: only the same user can reach it.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use serde_json::Value;

use crate::proto::{Output, Request};
use crate::server::{HubHandle, PaneTools};

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "call", rename_all = "snake_case")]
enum Call {
    /// The executor's info (JSON of [`crate::proto::ClientInfo`] in the reply text)
    Info { pane: u64 },
    Exec { pane: u64, req: Request },
    /// The relayed tools of the pane's executor
    Tools { pane: u64 },
    /// Wait (at most [`WAIT_MAX`]) until the relayed tools of any pane may have changed since generation `since`
    Wait { since: u64 },
    Tool { pane: u64, server: String, tool: String, args: Value },
}

/// Longest a [`Call::Wait`] is held open
pub const WAIT_MAX: Duration = Duration::from_secs(25);

pub struct IpcServer {
    path: PathBuf,
    /// (device, inode) of the socket file this server created: Drop only removes that file, not one another
    /// instance bound to the same path afterwards
    file_id: Option<(u64, u64)>,
    closed: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

fn file_id(path: &Path) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    std::fs::symlink_metadata(path).ok().map(|m| (m.dev(), m.ino()))
}

/// How often the accept loop checks whether it should stop
const POLL: Duration = Duration::from_millis(100);

impl IpcServer {
    pub fn start(path: &Path, hub: HubHandle) -> io::Result<IpcServer> {
        let _ = std::fs::remove_file(path);
        let listener = UnixListener::bind(path)?;
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        }
        // Non-blocking accept polled against `closed`: stopping never depends on a wake-up connection reaching
        // this listener (another one may own the path by then)
        listener.set_nonblocking(true)?;
        let closed = Arc::new(AtomicBool::new(false));
        let thread = {
            let closed = closed.clone();
            std::thread::Builder::new().name("vg-link-ipc".into()).spawn(move || {
                while !closed.load(Ordering::SeqCst) {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            let hub = hub.clone();
                            std::thread::spawn(move || {
                                if let Err(e) = stream.set_nonblocking(false).and_then(|_| handle(stream, &hub)) {
                                    log::debug!("link ipc: {e}");
                                }
                            });
                        }
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => std::thread::sleep(POLL),
                        Err(e) => {
                            log::debug!("link ipc accept: {e}");
                            std::thread::sleep(POLL);
                        }
                    }
                }
            })?
        };
        Ok(IpcServer { path: path.to_path_buf(), file_id: file_id(path), closed, thread: Some(thread) })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for IpcServer {
    fn drop(&mut self) {
        self.closed.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        if self.file_id.is_some() && file_id(&self.path) == self.file_id {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// Run `f` while watching for the bridge hanging up (agent cancelled): that sets the cancel flag `f` gets
fn watching<T>(stream: &UnixStream, f: impl FnOnce(&AtomicBool) -> T) -> io::Result<T> {
    let cancel = Arc::new(AtomicBool::new(false));
    let done = Arc::new(AtomicBool::new(false));
    let watcher = {
        let (cancel, done) = (cancel.clone(), done.clone());
        let mut probe = stream.try_clone()?;
        probe.set_read_timeout(Some(Duration::from_millis(200)))?;
        std::thread::spawn(move || {
            let mut b = [0u8; 1];
            while !done.load(Ordering::SeqCst) {
                match probe.read(&mut b) {
                    Ok(0) => {
                        cancel.store(true, Ordering::SeqCst);
                        break;
                    }
                    Ok(_) => {}
                    Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => {}
                    Err(_) => {
                        cancel.store(true, Ordering::SeqCst);
                        break;
                    }
                }
            }
        })
    };
    let out = f(&cancel);
    done.store(true, Ordering::SeqCst);
    let _ = watcher.join();
    Ok(out)
}

fn handle(stream: UnixStream, hub: &HubHandle) -> io::Result<()> {
    let mut line = String::new();
    BufReader::new(stream.try_clone()?).read_line(&mut line)?;
    let call: Call = serde_json::from_str(&line).map_err(io::Error::other)?;
    let json = match call {
        Call::Info { pane } => serde_json::to_string(&match hub.info(pane) {
            Some(info) => Output::ok(serde_json::to_string(&info).unwrap_or_default()),
            None => Output::err("this pane has no executor device, or it has never connected"),
        }),
        Call::Exec { pane, req } => serde_json::to_string(&watching(&stream, |cancel| hub.call(pane, req, cancel))?),
        Call::Tools { pane } => serde_json::to_string(&hub.relayed(pane)),
        Call::Wait { since } => serde_json::to_string(&serde_json::json!({ "gen": hub.wait_tools(since, WAIT_MAX) })),
        Call::Tool { pane, server, tool, args } => serde_json::to_string(&watching(&stream, |cancel| hub.tool_call(pane, &server, &tool, args, cancel))?),
    };
    let mut json = json.map_err(io::Error::other)?;
    json.push('\n');
    let mut w = stream;
    w.write_all(json.as_bytes())
}

/// One call: send it, read the one-line answer. `cancel` set → hang up (cancels it in the app) and return None
fn roundtrip(sock: &Path, call: &Call, cancel: &AtomicBool) -> io::Result<Option<Vec<u8>>> {
    let mut stream = UnixStream::connect(sock)?;
    let mut line = serde_json::to_string(call).map_err(io::Error::other)?;
    line.push('\n');
    stream.write_all(line.as_bytes())?;
    stream.set_read_timeout(Some(Duration::from_millis(200)))?;
    let mut buf = Vec::new();
    let mut chunk = vec![0u8; 256 * 1024];
    loop {
        if cancel.load(Ordering::SeqCst) {
            let _ = stream.shutdown(std::net::Shutdown::Both);
            return Ok(None);
        }
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                buf.extend_from_slice(&chunk[..n]);
                if buf.ends_with(b"\n") {
                    break;
                }
            }
            Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => {}
            Err(e) => return Err(e),
        }
    }
    Ok(Some(buf))
}

fn unreachable_app(e: io::Error) -> String {
    format!("can't reach CompassOne ({e}); is the app still running?")
}

/// Bridge side: run one request (None: the executor's info). `cancel` set → hang up, which cancels it in the app
pub fn call(sock: &Path, pane: u64, req: Option<Request>, cancel: &AtomicBool) -> Output {
    let call = match req {
        None => Call::Info { pane },
        Some(req) => Call::Exec { pane, req },
    };
    match roundtrip(sock, &call, cancel) {
        Ok(None) => Output::err("cancelled"),
        Ok(Some(buf)) => serde_json::from_slice(&buf).unwrap_or_else(|e| Output::err(unreachable_app(io::Error::other(e)))),
        Err(e) => Output::err(unreachable_app(e)),
    }
}

/// Bridge side: the relayed tools of `pane` (None: the app can't be reached)
pub fn tools(sock: &Path, pane: u64) -> Option<PaneTools> {
    let buf = roundtrip(sock, &Call::Tools { pane }, &AtomicBool::new(false)).ok()??;
    serde_json::from_slice(&buf).ok()
}

/// Bridge side: wait until the relayed tools may have changed since `since`; the new generation (None: app unreachable)
pub fn wait_tools(sock: &Path, since: u64) -> Option<u64> {
    let buf = roundtrip(sock, &Call::Wait { since }, &AtomicBool::new(false)).ok()??;
    serde_json::from_slice::<Value>(&buf).ok()?.get("gen")?.as_u64()
}

/// Bridge side: call a relayed tool; its MCP result, or an error result
pub fn tool_call(sock: &Path, pane: u64, server: &str, tool: &str, args: Value, cancel: &AtomicBool) -> Value {
    let call = Call::Tool { pane, server: server.to_string(), tool: tool.to_string(), args };
    match roundtrip(sock, &call, cancel) {
        Ok(None) => crate::mcp_host::error_result("cancelled"),
        Ok(Some(buf)) => serde_json::from_slice(&buf).unwrap_or_else(|e| crate::mcp_host::error_result(&unreachable_app(io::Error::other(e)))),
        Err(e) => crate::mcp_host::error_result(&unreachable_app(e)),
    }
}
