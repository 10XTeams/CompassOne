//! Local socket between CompassOne and the `compassone mcp` bridge processes that claude / codex start.
//!
//! One connection per call: the bridge writes one JSON line, the app answers with one JSON line ([`Output`]).
//! The bridge closing its end means the agent cancelled the call; the app then cancels the request on the client.
//! The socket lives in the per-user run directory with 0600 permissions: only the same user can reach it.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::proto::{Output, Request};
use crate::server::HubHandle;

#[derive(Debug, Serialize, Deserialize)]
struct Call {
    pane: u64,
    /// None = asking for the client's info (JSON of [`crate::proto::ClientInfo`] in the reply text)
    #[serde(default)]
    req: Option<Request>,
}

pub struct IpcServer {
    path: PathBuf,
    closed: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl IpcServer {
    pub fn start(path: &Path, hub: HubHandle) -> io::Result<IpcServer> {
        let _ = std::fs::remove_file(path);
        let listener = UnixListener::bind(path)?;
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        }
        let closed = Arc::new(AtomicBool::new(false));
        let thread = {
            let closed = closed.clone();
            std::thread::Builder::new().name("vg-link-ipc".into()).spawn(move || {
                for stream in listener.incoming() {
                    if closed.load(Ordering::SeqCst) {
                        break;
                    }
                    let Ok(stream) = stream else { continue };
                    let hub = hub.clone();
                    std::thread::spawn(move || {
                        if let Err(e) = handle(stream, &hub) {
                            log::debug!("link ipc: {e}");
                        }
                    });
                }
            })?
        };
        Ok(IpcServer { path: path.to_path_buf(), closed, thread: Some(thread) })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for IpcServer {
    fn drop(&mut self) {
        self.closed.store(true, Ordering::SeqCst);
        let _ = UnixStream::connect(&self.path);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        let _ = std::fs::remove_file(&self.path);
    }
}

fn handle(stream: UnixStream, hub: &HubHandle) -> io::Result<()> {
    let mut line = String::new();
    BufReader::new(stream.try_clone()?).read_line(&mut line)?;
    let call: Call = serde_json::from_str(&line).map_err(io::Error::other)?;
    let out = match call.req {
        None => match hub.info(call.pane) {
            Some(info) => Output::ok(serde_json::to_string(&info).unwrap_or_default()),
            None => Output::err("no client has connected to this pane yet"),
        },
        Some(req) => {
            // Watch for the bridge hanging up (agent cancelled) while the request runs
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
            let out = hub.call(call.pane, req, &cancel);
            done.store(true, Ordering::SeqCst);
            let _ = watcher.join();
            out
        }
    };
    let mut w = stream;
    let mut json = serde_json::to_string(&out).map_err(io::Error::other)?;
    json.push('\n');
    w.write_all(json.as_bytes())
}

/// Bridge side: run one request. `cancel` set → hang up, which cancels it in the app
pub fn call(sock: &Path, pane: u64, req: Option<Request>, cancel: &AtomicBool) -> Output {
    let run = || -> io::Result<Output> {
        let mut stream = UnixStream::connect(sock)?;
        let mut line = serde_json::to_string(&Call { pane, req }).map_err(io::Error::other)?;
        line.push('\n');
        stream.write_all(line.as_bytes())?;
        stream.set_read_timeout(Some(Duration::from_millis(200)))?;
        let mut buf = Vec::new();
        let mut chunk = [0u8; 64 * 1024];
        loop {
            if cancel.load(Ordering::SeqCst) {
                let _ = stream.shutdown(std::net::Shutdown::Both);
                return Ok(Output::err("cancelled"));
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
        serde_json::from_slice(&buf).map_err(io::Error::other)
    };
    run().unwrap_or_else(|e| Output::err(format!("can't reach CompassOne ({e}); is the app still running?")))
}
