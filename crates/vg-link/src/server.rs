//! Server side: client handshakes, pane lists and screens for every connected client, and forwarding agent requests
//! to the executor device a pane picked.
//!
//! The hub has no listener: the shared Remote listener (`vg-remote`) hands it TLS connections that negotiated
//! [`crate::ALPN`] ([`HubHandle::serve`]). Clients pair with the App through the app-wide code in [`Devices`] and come
//! back with their token after a dropped link or an App restart. A client may be the executor for several panes; one
//! connection per device (a newer one replaces the older). Requests made while the executor is briefly away wait for it;
//! results finished during the outage are delivered after the reconnect.
//!
//! Each client also announces the tools of the MCP servers it runs itself (its *catalog*). The bridges of panes whose
//! executor it is list them next to the built-in remote tools and call them through [`HubHandle::tool_call`]; a change of
//! any catalog or executor bumps a generation the bridges wait on ([`HubHandle::wait_tools`]), so they can tell the agent.
//! The hub never sends a client anything to start: it can only call the tools that client announced.

use std::collections::HashMap;
use std::io;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::devices::{Devices, Kind, PairError};
use crate::files::{self, b64, Access, ErrorCode, FsError};
use crate::pair::{self, Role};
use crate::proto::{
    Auth, ClientInfo, FilesResult, Output, PaneInfo, RelayServer, Request, Screen, ToClient, ToServer, MAX_TOOL_RESULT, TRANSFER_WINDOW, VERSION,
};
use serde_json::Value;
use crate::wire::{Link, LinkSender};

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(15);
/// How long a request waits for a disconnected executor to come back
const RECONNECT_WAIT: Duration = Duration::from_secs(20);
const MIRROR_EVERY: Duration = Duration::from_millis(60);
const RECENT_KEEP: usize = 20;
/// Downloads and uploads running at once on one client connection
const MAX_TRANSFERS: usize = 4;
/// A download whose client stops acknowledging for this long is given up
const STALL: Duration = Duration::from_secs(60);
/// Longest wait for a relayed MCP tool call (renders, page loads…); the agent can cancel sooner
const TOOL_WAIT: Duration = Duration::from_secs(30 * 60 + 30);
/// A relayed tool call whose executor stays disconnected this long fails
const TOOL_OFFLINE: Duration = Duration::from_secs(60);
/// A disconnected client's tools stay listed this long (it may come right back), then disappear
#[cfg(not(test))]
const CATALOG_GRACE: Duration = Duration::from_secs(30);
#[cfg(test)]
const CATALOG_GRACE: Duration = Duration::from_secs(1);

/// What both Remote front ends (the hub here, the web page in `vg-remote`) need from the app. Called concurrently from
/// connection threads, without waiting for the UI thread
pub trait Panes: Send + Sync + 'static {
    /// Type into the pane (`paste`: as a paste, bracketed if the program asked for it); false when the pane no longer exists
    fn write(&self, pane: u64, text: &str, paste: bool) -> bool;
    /// Current screen; None when the pane no longer exists
    fn screen(&self, pane: u64) -> Option<Screen>;
    /// All panes in display order (`executor` is filled in per client by the hub)
    fn list(&self) -> Vec<PaneInfo>;
    /// Switch to the pane on the server; false when it no longer exists
    fn focus(&self, pane: u64) -> bool;
    /// The pane's shell working directory: devices may browse, download and upload inside it (and nowhere else).
    /// None when unknown or the pane no longer exists
    fn cwd(&self, _pane: u64) -> Option<PathBuf> {
        None
    }
}

struct Conn {
    id: u64,
    sender: LinkSender<ToClient>,
    peer: SocketAddr,
    /// Pane the client asked to mirror
    watch: Option<u64>,
    sent_panes: Option<Vec<PaneInfo>>,
    sent_screen: Option<(u64, Screen)>,
}

struct Pending {
    device: String,
    pane: u64,
    tx: Sender<Reply>,
    /// Tool result JSON received so far
    buf: String,
}

enum Reply {
    Out(Output),
    Tool(Value),
}

/// Tools a client announced
struct Catalog {
    servers: Vec<RelayServer>,
    /// Since when its client is disconnected
    offline_since: Option<Instant>,
}

/// The relayed tools a pane's agent may call: those of its executor device (what the bridge lists)
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct PaneTools {
    /// [`HubHandle::wait_tools`] generation this answer belongs to
    pub gen: u64,
    /// The executor device, when the pane has one
    pub info: Option<ClientInfo>,
    /// The executor is connected right now
    pub online: bool,
    pub servers: Vec<RelayServer>,
}

#[derive(Default)]
struct State {
    /// Device id → its live connection
    conns: HashMap<String, Conn>,
    /// Pane → executor device id (memory only)
    executors: HashMap<u64, String>,
    pending: HashMap<u64, Pending>,
    /// Pane → latest requests, newest last
    recent: HashMap<u64, Vec<String>>,
    /// Device id → the tools it announced
    catalogs: HashMap<String, Catalog>,
}

struct Inner {
    panes: Arc<dyn Panes>,
    devices: Arc<Devices>,
    fingerprint: String,
    server_name: String,
    state: Mutex<State>,
    next_id: AtomicU64,
    closed: AtomicBool,
    changed: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    /// Generation of the relayed tools of all panes, and its waiters
    tools_gen: Mutex<u64>,
    tools_cv: Condvar,
}

impl Inner {
    fn changed(&self) {
        if let Some(f) = self.changed.lock().unwrap().clone() {
            f();
        }
    }

    /// Some catalog or executor changed: wake the bridges
    fn tools_changed(&self) {
        *self.tools_gen.lock().unwrap() += 1;
        self.tools_cv.notify_all();
    }
}

/// Cloneable access for the listener (new connections) and request forwarders (the local socket for MCP bridges)
#[derive(Clone)]
pub struct HubHandle(Arc<Inner>);

impl HubHandle {
    /// Run one client connection until it ends (call on the connection's own thread)
    pub fn serve(&self, link: Link<ToClient, ToServer>) -> io::Result<()> {
        serve(link, &self.0)
    }

    pub fn call(&self, pane: u64, req: Request, cancel: &AtomicBool) -> Output {
        call(&self.0, pane, req, cancel)
    }

    /// Info of `pane`'s executor device (remembered from its last connection)
    pub fn info(&self, pane: u64) -> Option<ClientInfo> {
        info(&self.0, pane)
    }

    /// The relayed tools `pane`'s agent may call
    pub fn relayed(&self, pane: u64) -> PaneTools {
        relayed(&self.0, pane)
    }

    /// Block until the relayed-tools generation differs from `since` (or `timeout`, or the hub stops); returns it
    pub fn wait_tools(&self, since: u64, timeout: Duration) -> u64 {
        let inner = &self.0;
        let gen = inner.tools_gen.lock().unwrap();
        let (gen, _) = inner.tools_cv.wait_timeout_while(gen, timeout, |g| *g == since && !inner.closed.load(Ordering::SeqCst)).unwrap();
        *gen
    }

    /// Call a relayed tool on `pane`'s executor device; the MCP `CallToolResult` as the client's server sent it, or an
    /// error result saying why not
    pub fn tool_call(&self, pane: u64, server: &str, tool: &str, args: Value, cancel: &AtomicBool) -> Value {
        tool_call(&self.0, pane, server, tool, args, cancel)
    }
}

pub struct Hub {
    inner: Arc<Inner>,
    mirror: Option<JoinHandle<()>>,
}

impl Hub {
    /// `fingerprint`: [`pair::fingerprint`] of the listener's certificate
    pub fn new(devices: Arc<Devices>, fingerprint: String, panes: Arc<dyn Panes>) -> io::Result<Hub> {
        let inner = Arc::new(Inner {
            panes,
            devices,
            fingerprint,
            server_name: crate::exec::hostname(),
            state: Mutex::new(State::default()),
            next_id: AtomicU64::new(1),
            closed: AtomicBool::new(false),
            changed: Mutex::new(None),
            tools_gen: Mutex::new(1),
            tools_cv: Condvar::new(),
        });
        let mirror = {
            let inner = inner.clone();
            std::thread::Builder::new().name("vg-link-mirror".into()).spawn(move || mirror_loop(inner))?
        };
        Ok(Hub { inner, mirror: Some(mirror) })
    }

    pub fn handle(&self) -> HubHandle {
        HubHandle(self.inner.clone())
    }

    /// Called when something visible changes (client connected / left, request done): repaint the UI
    pub fn set_on_change(&self, f: impl Fn() + Send + Sync + 'static) {
        *self.inner.changed.lock().unwrap() = Some(Arc::new(f));
    }

    /// Pick the device that runs `pane`'s agent commands (None = run them here as usual). Only client devices qualify
    pub fn set_executor(&self, pane: u64, device: Option<&str>) -> bool {
        let ok = match device {
            Some(id) if self.inner.devices.get(id).is_some_and(|d| d.kind == Kind::Client) => {
                self.inner.state.lock().unwrap().executors.insert(pane, id.to_string());
                true
            }
            Some(_) => false,
            None => {
                let mut st = self.inner.state.lock().unwrap();
                st.executors.remove(&pane);
                fail_pending(&mut st, |p| p.pane == pane, "the executor device was removed from this pane");
                true
            }
        };
        self.inner.tools_changed();
        self.inner.changed();
        ok
    }

    pub fn executor(&self, pane: u64) -> Option<String> {
        self.inner.state.lock().unwrap().executors.get(&pane).cloned()
    }

    /// Pane → executor device, for every pane that has one
    pub fn executors(&self) -> HashMap<u64, String> {
        self.inner.state.lock().unwrap().executors.clone()
    }

    /// The pane is gone: drop its executor and recent requests
    pub fn forget_pane(&self, pane: u64) {
        let mut st = self.inner.state.lock().unwrap();
        st.executors.remove(&pane);
        st.recent.remove(&pane);
        fail_pending(&mut st, |p| p.pane == pane, "the pane was closed");
        drop(st);
        self.inner.tools_changed();
    }

    /// The relayed tools of `pane`'s executor device (servers and tool counts for the UI)
    pub fn relayed(&self, pane: u64) -> PaneTools {
        relayed(&self.inner, pane)
    }

    /// Call a relayed tool (see [`HubHandle::tool_call`])
    pub fn tool_call(&self, pane: u64, server: &str, tool: &str, args: Value, cancel: &AtomicBool) -> Value {
        tool_call(&self.inner, pane, server, tool, args, cancel)
    }

    /// Where `device` is connected from, if it is connected right now
    pub fn peer(&self, device: &str) -> Option<SocketAddr> {
        self.inner.state.lock().unwrap().conns.get(device).filter(|c| c.sender.is_alive()).map(|c| c.peer)
    }

    /// Any client connected right now
    pub fn any_connected(&self) -> bool {
        self.inner.state.lock().unwrap().conns.values().any(|c| c.sender.is_alive())
    }

    /// Requests for `pane` in flight
    pub fn busy(&self, pane: u64) -> usize {
        self.inner.state.lock().unwrap().pending.values().filter(|p| p.pane == pane).count()
    }

    /// Latest requests of `pane`, newest last
    pub fn recent(&self, pane: u64) -> Vec<String> {
        self.inner.state.lock().unwrap().recent.get(&pane).cloned().unwrap_or_default()
    }

    pub fn info(&self, pane: u64) -> Option<ClientInfo> {
        info(&self.inner, pane)
    }

    /// Run `req` on `pane`'s executor device; blocks until the result, a timeout, or `cancel`
    pub fn call(&self, pane: u64, req: Request, cancel: &AtomicBool) -> Output {
        call(&self.inner, pane, req, cancel)
    }
}

impl Drop for Hub {
    fn drop(&mut self) {
        self.inner.closed.store(true, Ordering::SeqCst);
        // Input already being written finishes; everything after sees `closed`
        self.inner.devices.wait_idle();
        let mut st = self.inner.state.lock().unwrap();
        // Not revoked: clients keep their tokens and come back when the feature is on again
        fail_pending(&mut st, |_| true, "CompassOne stopped the remote link");
        for (_, c) in st.conns.drain() {
            c.sender.close();
        }
        drop(st);
        // Bridges waiting for tool changes return now
        self.inner.tools_changed();
        if let Some(t) = self.mirror.take() {
            let _ = t.join();
        }
    }
}

fn info(inner: &Inner, pane: u64) -> Option<ClientInfo> {
    let device = inner.state.lock().unwrap().executors.get(&pane).cloned()?;
    inner.devices.get(&device).and_then(|d| d.info)
}

fn fail_pending(st: &mut State, which: impl Fn(&Pending) -> bool, reason: &str) {
    let ids: Vec<u64> = st.pending.iter().filter(|(_, p)| which(p)).map(|(id, _)| *id).collect();
    for id in ids {
        if let Some(p) = st.pending.remove(&id) {
            let _ = p.tx.send(Reply::Out(Output::err(reason)));
        }
    }
}

const NO_EXECUTOR: &str = "This CompassOne pane has no executor device any more. Ask the user to pick one (status bar → Remote → Executor).";
const NOT_CONNECTED: &str = "The executor device is not connected. Ask the user to start CompassOne Client on that computer and connect it.";

/// Send what `make(id)` builds to `pane`'s executor device (waiting for it to reconnect) and wait for the answer.
/// `offline`: give up when the device stays disconnected this long while the request runs
fn forward(inner: &Inner, pane: u64, summary: String, make: impl Fn(u64) -> ToClient, limit: Duration, offline: Option<Duration>, cancel: &AtomicBool) -> Result<Reply, String> {
    if inner.closed.load(Ordering::SeqCst) {
        return Err("CompassOne stopped the remote link".into());
    }
    let id = inner.next_id.fetch_add(1, Ordering::Relaxed);
    let (tx, rx) = mpsc::channel();
    // Wait for the executor to be connected (it may be reconnecting)
    let started = Instant::now();
    let msg = make(id);
    let device = loop {
        {
            let mut st = inner.state.lock().unwrap();
            let Some(device) = st.executors.get(&pane).cloned() else {
                return Err(NO_EXECUTOR.into());
            };
            if let Some(c) = st.conns.get(&device).filter(|c| c.sender.is_alive()) {
                if c.sender.send(&msg) {
                    st.pending.insert(id, Pending { device: device.clone(), pane, tx, buf: String::new() });
                    let recent = st.recent.entry(pane).or_default();
                    recent.push(summary);
                    if recent.len() > RECENT_KEEP {
                        recent.remove(0);
                    }
                    break device;
                }
            }
        }
        if started.elapsed() > RECONNECT_WAIT || cancel.load(Ordering::SeqCst) || inner.closed.load(Ordering::SeqCst) {
            return Err(NOT_CONNECTED.into());
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    inner.changed();

    let deadline = Instant::now() + limit;
    let mut gone_since: Option<Instant> = None;
    let out = loop {
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(out) => break Ok(out),
            Err(mpsc::RecvTimeoutError::Disconnected) => break Err(None),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
        if cancel.load(Ordering::SeqCst) || Instant::now() > deadline {
            break Err(None);
        }
        if let Some(offline) = offline {
            let connected = inner.state.lock().unwrap().conns.get(&device).is_some_and(|c| c.sender.is_alive());
            gone_since = if connected { None } else { Some(gone_since.unwrap_or_else(Instant::now)) };
            if gone_since.is_some_and(|t| t.elapsed() > offline) {
                break Err(Some(NOT_CONNECTED));
            }
        }
    };
    let out = out.map_err(|why| {
        let mut st = inner.state.lock().unwrap();
        st.pending.remove(&id);
        if let Some(c) = st.conns.get(&device) {
            c.sender.send(&ToClient::Cancel { id });
        }
        if cancel.load(Ordering::SeqCst) {
            "cancelled".to_string()
        } else {
            why.unwrap_or("no result from the executor device in time (it may have disconnected); the request was cancelled").to_string()
        }
    });
    inner.changed();
    out
}

fn call(inner: &Inner, pane: u64, req: Request, cancel: &AtomicBool) -> Output {
    let limit = req.wait_limit();
    match forward(inner, pane, req.summary(), |id| ToClient::Exec { id, req: req.clone() }, limit, None, cancel) {
        Ok(Reply::Out(out)) => out,
        Ok(Reply::Tool(_)) => Output::err("unexpected answer from the executor device"),
        Err(e) => Output::err(e),
    }
}

fn relayed(inner: &Inner, pane: u64) -> PaneTools {
    let gen = *inner.tools_gen.lock().unwrap();
    let st = inner.state.lock().unwrap();
    let Some(device) = st.executors.get(&pane) else { return PaneTools { gen, ..PaneTools::default() } };
    let online = st.conns.get(device).is_some_and(|c| c.sender.is_alive());
    let servers = st.catalogs.get(device).map(|c| c.servers.clone()).unwrap_or_default();
    let info = inner.devices.get(device).and_then(|d| d.info);
    PaneTools { gen, info, online, servers }
}

fn tool_call(inner: &Inner, pane: u64, server: &str, tool: &str, args: Value, cancel: &AtomicBool) -> Value {
    let err = |t: &str| crate::mcp_host::error_result(t);
    {
        let st = inner.state.lock().unwrap();
        let Some(device) = st.executors.get(&pane) else { return err(NO_EXECUTOR) };
        let known = st.catalogs.get(device).is_some_and(|c| c.servers.iter().any(|s| s.name == server && s.tools.iter().any(|t| t.name == tool)));
        if !known {
            return err(&format!("The remote computer doesn't offer the tool \"{tool}\" of an MCP server \"{server}\" (any more). List the tools again."));
        }
    }
    let summary = format!("{server}/{tool}");
    let make = |id| ToClient::ToolCall { id, server: server.to_string(), tool: tool.to_string(), args: args.clone() };
    match forward(inner, pane, summary, make, TOOL_WAIT, Some(TOOL_OFFLINE), cancel) {
        Ok(Reply::Tool(v)) => v,
        Ok(Reply::Out(out)) => err(&out.text),
        Err(e) => err(&e),
    }
}

fn reject(link: &Link<ToClient, ToServer>, reason: &str, retry: bool) -> io::Result<()> {
    link.send(&ToClient::Reject { reason: reason.to_string(), retry });
    // Give the pump a moment to flush before the link is dropped
    std::thread::sleep(Duration::from_millis(200));
    Err(io::Error::new(io::ErrorKind::PermissionDenied, reason.to_string()))
}

fn locked_reason(left: Duration) -> String {
    let s = left.as_secs() + 1;
    format!("授权码错误次数太多,请 {s} 秒后再试 / Too many wrong codes; try again in {s}s")
}

fn serve(link: Link<ToClient, ToServer>, inner: &Arc<Inner>) -> io::Result<()> {
    let Some(ToServer::Hello { version, auth, info }) = link.recv_timeout(HANDSHAKE_TIMEOUT) else {
        return Err(io::Error::other("no hello"));
    };
    if version != VERSION {
        return reject(&link, "客户端和 CompassOne 版本不兼容,请升级到同一版本 / Client and CompassOne versions don't match; update both", false);
    }
    if inner.closed.load(Ordering::SeqCst) {
        return reject(&link, "CompassOne 的远程功能已关闭 / Remote is turned off in CompassOne", true);
    }
    let device = match auth {
        Auth::Pair { nonce: nonce_c } => {
            // A locked hub doesn't hand out challenges
            if let Some(left) = inner.devices.locked() {
                return reject(&link, &locked_reason(left), true);
            }
            let nonce_s = pair::new_nonce();
            link.send(&ToClient::Challenge { nonce: nonce_s.clone() });
            let Some(ToServer::Proof { mac }) = link.recv_timeout(HANDSHAKE_TIMEOUT) else {
                return Err(io::Error::other("no proof"));
            };
            let code = match inner.devices.redeem(|code| pair::verify(code, Role::Client, &inner.fingerprint, &nonce_c, &nonce_s, &mac)) {
                Ok(code) => code,
                Err(PairError::Locked(left)) => return reject(&link, &locked_reason(left), true),
                Err(PairError::Wrong { .. }) => return reject(&link, "授权码不对或已过期 / Wrong or expired code", true),
            };
            let (device, token) = inner.devices.add(Kind::Client, &info.hostname, Some(info.clone()));
            let proof = pair::proof(&code, Role::Server, &inner.fingerprint, &nonce_c, &nonce_s);
            link.send(&ToClient::Welcome { proof: Some(proof), token, server: inner.server_name.clone() });
            device
        }
        Auth::Resume { token } => {
            let Some(device) = inner.devices.authenticate(&token, Kind::Client) else {
                return reject(&link, "这个配对已在 CompassOne 上撤销,请重新输入授权码 / This pairing was revoked in CompassOne; enter a new code", false);
            };
            inner.devices.set_info(&device.id, info.clone());
            link.send(&ToClient::Welcome { proof: None, token, server: inner.server_name.clone() });
            device
        }
    };
    let me = device.id;

    // Attach: replaces an older connection of the same device
    let conn_id = inner.next_id.fetch_add(1, Ordering::Relaxed);
    {
        let mut st = inner.state.lock().unwrap();
        let conn = Conn { id: conn_id, sender: link.sender(), peer: link.peer(), watch: None, sent_panes: None, sent_screen: None };
        if let Some(old) = st.conns.insert(me.clone(), conn) {
            old.sender.close();
        }
    }
    inner.changed();

    let sender = link.sender();
    // Uploads into the server computer write on this thread (one chunk per message); downloads each get a thread
    let mut uploads: HashMap<u64, files::Upload> = HashMap::new();
    let downloads: Downloads = Arc::new(Mutex::new(HashMap::new()));
    let access = Access { devices: &inner.devices, device: &me, closed: &inner.closed, cancel: None };

    loop {
        let msg = link.recv_timeout(Duration::from_millis(500));
        if inner.closed.load(Ordering::SeqCst) {
            break;
        }
        match msg {
            Some(ToServer::Result { id, out }) => {
                let mut st = inner.state.lock().unwrap();
                if st.pending.get(&id).is_some_and(|p| p.device == me) {
                    if let Some(p) = st.pending.remove(&id) {
                        let _ = p.tx.send(Reply::Out(out));
                    }
                }
            }
            Some(ToServer::ToolResult { id, offset, data, last }) => tool_result(inner, &me, &link, id, offset, &data, last),
            Some(ToServer::Tools { servers }) => {
                let mut st = inner.state.lock().unwrap();
                let same = st.catalogs.get(&me).is_some_and(|c| c.servers == servers);
                st.catalogs.insert(me.clone(), Catalog { servers, offline_since: None });
                drop(st);
                if !same {
                    inner.tools_changed();
                    inner.changed();
                }
            }
            Some(ToServer::Input { pane, text, paste }) => {
                // Checked under the guard: once a revocation / shutdown returns, nothing more is typed
                let _g = inner.devices.guard();
                if inner.closed.load(Ordering::SeqCst) || inner.devices.get(&me).is_none() {
                    break;
                }
                inner.panes.write(pane, &text, paste);
            }
            Some(ToServer::Focus { pane }) => {
                let _g = inner.devices.guard();
                if inner.closed.load(Ordering::SeqCst) || inner.devices.get(&me).is_none() {
                    break;
                }
                inner.panes.focus(pane);
            }
            Some(ToServer::Watch { pane }) => {
                if let Some(c) = inner.state.lock().unwrap().conns.get_mut(&me).filter(|c| c.id == conn_id) {
                    c.watch = Some(pane);
                }
            }
            Some(ToServer::FilesList { id, pane, path, hidden }) => {
                let result = files::list(&access, || inner.panes.cwd(pane), &path, hidden);
                let revoked = matches!(&result, Err(e) if e.code == ErrorCode::Revoked);
                link.send(&ToClient::Files { id, result: result.map_or_else(FilesResult::Err, FilesResult::Ok) });
                if revoked {
                    break;
                }
            }
            Some(ToServer::Download { id, pane, path }) => start_download(inner, &me, &sender, &downloads, id, pane, &path),
            Some(ToServer::DownloadAck { id, upto }) => {
                if let Some(d) = downloads.lock().unwrap().get(&id) {
                    d.acked.fetch_max(upto, Ordering::SeqCst);
                }
            }
            Some(ToServer::Upload { id, pane, dir, name, size }) => {
                let busy = uploads.len() + downloads.lock().unwrap().len() >= MAX_TRANSFERS;
                let started = match busy {
                    true => Err(FsError::new(ErrorCode::Busy, "")),
                    false => files::begin_upload(&access, || inner.panes.cwd(pane), &dir, &name, size),
                };
                match started {
                    Ok(up) => {
                        uploads.insert(id, up);
                        link.send(&ToClient::UploadReady { id });
                    }
                    Err(error) => {
                        link.send(&ToClient::TransferError { id, error });
                    }
                }
            }
            Some(ToServer::UploadChunk { id, data }) => {
                let Some(up) = uploads.get_mut(&id) else { continue };
                let written = match b64::decode(&data) {
                    Some(bytes) => up.write_chunk(&access, &bytes).map(|()| up.written()),
                    None => Err(FsError::new(ErrorCode::Io, "bad chunk")),
                };
                match written {
                    Ok(upto) => {
                        link.send(&ToClient::UploadAck { id, upto });
                    }
                    Err(error) => {
                        // Dropping it removes the partial file
                        uploads.remove(&id);
                        link.send(&ToClient::TransferError { id, error });
                    }
                }
            }
            Some(ToServer::UploadEnd { id }) => {
                if let Some(up) = uploads.remove(&id) {
                    match up.finish(&access) {
                        Ok(name) => link.send(&ToClient::UploadDone { id, name }),
                        Err(error) => link.send(&ToClient::TransferError { id, error }),
                    };
                }
            }
            Some(ToServer::TransferCancel { id }) => {
                uploads.remove(&id);
                if let Some(d) = downloads.lock().unwrap().remove(&id) {
                    d.cancel.store(true, Ordering::SeqCst);
                }
            }
            Some(ToServer::Cwd { cwd }) => {
                if let Some(mut info) = inner.devices.get(&me).and_then(|d| d.info) {
                    info.cwd = cwd;
                    inner.devices.set_info(&me, info);
                }
                inner.changed();
            }
            Some(_) => {}
            None if !link.is_alive() => break,
            None => {
                // Revoked, or taken over by a newer connection: stop
                let mine = inner.state.lock().unwrap().conns.get(&me).map(|c| c.id) == Some(conn_id);
                if !mine {
                    break;
                }
            }
        }
    }
    // Unfinished uploads leave nothing behind; downloads stop at their next chunk
    drop(uploads);
    for d in downloads.lock().unwrap().values() {
        d.cancel.store(true, Ordering::SeqCst);
    }
    {
        let mut st = inner.state.lock().unwrap();
        if st.conns.get(&me).is_some_and(|c| c.id == conn_id) {
            st.conns.remove(&me);
            if let Some(c) = st.catalogs.get_mut(&me) {
                c.offline_since = Some(Instant::now());
            }
        }
    }
    inner.tools_changed();
    inner.devices.touch(&me);
    inner.changed();
    Ok(())
}

/// A piece of a tool result: append it (offset 0 starts over), acknowledge it, hand the whole result over when done
fn tool_result(inner: &Inner, me: &str, link: &Link<ToClient, ToServer>, id: u64, offset: u64, data: &str, last: bool) {
    let mut st = inner.state.lock().unwrap();
    let Some(p) = st.pending.get_mut(&id).filter(|p| p.device == me) else { return };
    if offset == 0 {
        p.buf.clear();
    }
    if offset != p.buf.len() as u64 {
        return;
    }
    if p.buf.len() + data.len() > MAX_TOOL_RESULT + 1024 {
        if let Some(p) = st.pending.remove(&id) {
            let _ = p.tx.send(Reply::Out(Output::err("the tool result is too large")));
        }
        link.send(&ToClient::Cancel { id });
        return;
    }
    p.buf.push_str(data);
    let upto = p.buf.len() as u64;
    if last {
        if let Some(p) = st.pending.remove(&id) {
            let reply = match serde_json::from_str::<Value>(&p.buf) {
                Ok(v) => Reply::Tool(v),
                Err(e) => Reply::Out(Output::err(format!("the executor device sent a broken tool result: {e}"))),
            };
            let _ = p.tx.send(reply);
        }
    } else {
        link.send(&ToClient::ToolResultAck { id, upto });
    }
}

#[derive(Default)]
struct DownState {
    /// Bytes the client wrote so far
    acked: AtomicU64,
    cancel: AtomicBool,
}

type Downloads = Arc<Mutex<HashMap<u64, Arc<DownState>>>>;

/// Open the file now (so errors come back at once), then stream it from its own thread
fn start_download(inner: &Arc<Inner>, me: &str, sender: &LinkSender<ToClient>, downloads: &Downloads, id: u64, pane: u64, path: &str) {
    let access = Access { devices: &inner.devices, device: me, closed: &inner.closed, cancel: None };
    let opened = match downloads.lock().unwrap().len() >= MAX_TRANSFERS {
        true => Err(FsError::new(ErrorCode::Busy, "")),
        false => files::open_download(&access, || inner.panes.cwd(pane), path),
    };
    let dl = match opened {
        Ok(dl) => dl,
        Err(error) => {
            sender.send(&ToClient::TransferError { id, error });
            return;
        }
    };
    let st = Arc::new(DownState::default());
    downloads.lock().unwrap().insert(id, st.clone());
    let spawned = {
        let (inner, me, sender, downloads) = (inner.clone(), me.to_string(), sender.clone(), downloads.clone());
        std::thread::Builder::new().name("vg-link-download".into()).spawn(move || {
            run_download(&inner, &me, &sender, id, dl, &st);
            downloads.lock().unwrap().remove(&id);
        })
    };
    if spawned.is_err() {
        downloads.lock().unwrap().remove(&id);
        sender.send(&ToClient::TransferError { id, error: FsError::new(ErrorCode::Busy, "no thread") });
    }
}

/// Send chunks while the client keeps up (at most [`TRANSFER_WINDOW`] unacknowledged). Every chunk is read under the
/// device guard, so nothing is read after a revoke; a cancel or a dead link stops it at once
fn run_download(inner: &Inner, me: &str, sender: &LinkSender<ToClient>, id: u64, mut dl: files::Download, st: &DownState) {
    let access = Access { devices: &inner.devices, device: me, closed: &inner.closed, cancel: Some(&st.cancel) };
    sender.send(&ToClient::DownloadStart { id, name: dl.name.clone(), size: dl.size });
    let mut buf = vec![0u8; files::CHUNK];
    let mut sent = 0u64;
    loop {
        let waiting = Instant::now();
        while sent.saturating_sub(st.acked.load(Ordering::SeqCst)) >= TRANSFER_WINDOW {
            if !sender.is_alive() || st.cancel.load(Ordering::SeqCst) {
                return;
            }
            if waiting.elapsed() > STALL {
                sender.send(&ToClient::TransferError { id, error: FsError::new(ErrorCode::Io, "the other side stopped receiving") });
                return;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        match dl.read_chunk(&access, &mut buf) {
            Ok(0) => break,
            Ok(n) => {
                if !sender.send(&ToClient::DownloadChunk { id, data: b64::encode(&buf[..n]) }) {
                    return;
                }
                sent += n as u64;
            }
            Err(error) => {
                if error.code != ErrorCode::Cancelled {
                    sender.send(&ToClient::TransferError { id, error });
                }
                return;
            }
        }
    }
    sender.send(&ToClient::DownloadEnd { id });
}

/// Which pane a client mirrors: the one it asked for, else one it executes for, else the active pane
fn watched(list: &[PaneInfo], asked: Option<u64>) -> Option<u64> {
    asked
        .filter(|p| list.iter().any(|x| x.id == *p))
        .or_else(|| list.iter().find(|p| p.executor).map(|p| p.id))
        .or_else(|| list.iter().find(|p| p.active).map(|p| p.id))
        .or_else(|| list.first().map(|p| p.id))
}

fn mirror_loop(inner: Arc<Inner>) {
    while !inner.closed.load(Ordering::SeqCst) {
        std::thread::sleep(MIRROR_EVERY);
        let known: Vec<String> = inner.devices.list().into_iter().map(|d| d.id).collect();
        let list = inner.panes.list();
        let mut targets = Vec::new();
        let mut revoked = false;
        {
            let mut st = inner.state.lock().unwrap();
            // Revoked devices: tell a connected one to forget its token, drop their executor roles and requests
            let gone: Vec<String> = st.conns.keys().filter(|id| !known.contains(id)).cloned().collect();
            for id in gone {
                if let Some(c) = st.conns.remove(&id) {
                    c.sender.send(&ToClient::Unbound { reason: "这台设备已在 CompassOne 上撤销 / This device was revoked in CompassOne".into() });
                    c.sender.close();
                }
                revoked = true;
            }
            let before = st.executors.len();
            st.executors.retain(|_, d| known.contains(d));
            revoked |= before != st.executors.len();
            fail_pending(&mut st, |p| !known.contains(&p.device), "the executor device was revoked");
            // Tools of revoked devices, or of clients gone for a while, disappear
            let before = st.catalogs.len();
            st.catalogs.retain(|d, c| known.contains(d) && c.offline_since.is_none_or(|t| t.elapsed() < CATALOG_GRACE));
            if st.catalogs.len() != before {
                inner.tools_changed();
            }

            let executors = st.executors.clone();
            for (id, c) in st.conns.iter_mut().filter(|(_, c)| c.sender.is_alive()) {
                let view: Vec<PaneInfo> =
                    list.iter().map(|p| PaneInfo { executor: executors.get(&p.id) == Some(id), ..p.clone() }).collect();
                if c.sent_panes.as_ref() != Some(&view) {
                    c.sender.send(&ToClient::Panes { panes: view.clone() });
                    c.sent_panes = Some(view.clone());
                }
                if let Some(pane) = watched(&view, c.watch) {
                    targets.push((id.clone(), c.id, pane));
                }
            }
        }
        if revoked {
            inner.changed();
        }
        // Screens are read outside the lock (they lock the terminal)
        let mut screens: HashMap<u64, Option<Screen>> = HashMap::new();
        for (device, conn_id, pane) in targets {
            let screen = screens.entry(pane).or_insert_with(|| inner.panes.screen(pane)).clone();
            let Some(screen) = screen else { continue };
            let mut st = inner.state.lock().unwrap();
            let Some(c) = st.conns.get_mut(&device).filter(|c| c.id == conn_id) else { continue };
            if c.sent_screen.as_ref().is_none_or(|(p, s)| *p != pane || *s != screen) {
                c.sender.send(&ToClient::Screen { pane, screen: screen.clone() });
                c.sent_screen = Some((pane, screen));
            }
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::client::{Conn, Event, Session, Target};
    use crate::devices::Code;
    use crate::exec::{Executor, Shell};
    use crate::proto::Run;
    use std::net::{Ipv4Addr, TcpListener};

    #[derive(Default)]
    struct FakePanes {
        typed: Mutex<HashMap<u64, String>>,
        focused: Mutex<Vec<u64>>,
        /// Working directory of pane 7
        cwd: Mutex<Option<PathBuf>>,
    }

    impl Panes for FakePanes {
        fn write(&self, pane: u64, text: &str, _paste: bool) -> bool {
            self.typed.lock().unwrap().entry(pane).or_default().push_str(text);
            true
        }
        fn screen(&self, pane: u64) -> Option<Screen> {
            let typed = self.typed.lock().unwrap().get(&pane).cloned().unwrap_or_default();
            Some(Screen { cols: 80, rows: 1, lines: vec![vec![Run { col: 0, text: format!("{pane}> {typed}"), ..Run::default() }]], ..Screen::default() })
        }
        fn list(&self) -> Vec<PaneInfo> {
            [7, 8].map(|id| PaneInfo { id, tab: 1, title: format!("p{id}"), active: id == 8, claude: id == 7, ..PaneInfo::default() }).to_vec()
        }
        fn focus(&self, pane: u64) -> bool {
            self.focused.lock().unwrap().push(pane);
            true
        }
        fn cwd(&self, pane: u64) -> Option<PathBuf> {
            (pane == 7).then(|| self.cwd.lock().unwrap().clone()).flatten()
        }
    }

    /// The real listener lives in vg-remote; tests accept link connections directly
    fn listen(hub: &Hub, tls: Arc<rustls::ServerConfig>) -> SocketAddr {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = hub.handle();
        std::thread::spawn(move || {
            for sock in listener.incoming().flatten() {
                let (handle, tls) = (handle.clone(), tls.clone());
                std::thread::spawn(move || {
                    if let Ok(link) = Link::accept(sock, tls) {
                        let _ = handle.serve(link);
                    }
                });
            }
        });
        addr
    }

    fn wait(what: &str, mut f: impl FnMut() -> bool) {
        let until = Instant::now() + Duration::from_secs(10);
        while !f() {
            assert!(Instant::now() < until, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn code(devices: &Devices) -> String {
        match devices.code() {
            Code::Active { code, .. } => code,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn pair_watch_run_reconnect_revoke() {
        let (tls, cert) = crate::wire::tests::test_server_config();
        let panes = Arc::new(FakePanes::default());
        let devices = Arc::new(Devices::in_memory());
        let hub = Hub::new(devices.clone(), pair::fingerprint(&cert), panes.clone()).unwrap();
        let addr = listen(&hub, tls);
        let dir = tempfile::tempdir().unwrap();
        let exec = Arc::new(Executor::new(Shell::Posix("/bin/zsh".into()), dir.path().canonicalize().unwrap()));

        // Wrong code: refused, nothing paired
        let right = code(&devices);
        let bad = Session::start(Target::Pair { addr, code: "2222-2222".into() }, exec.clone(), "t", false, || {});
        wait("refusal", || matches!(bad.conn(), Conn::Stopped { .. }));
        assert!(devices.list().is_empty());

        // Right code (typed in lowercase without the dash)
        let s = Session::start(Target::Pair { addr, code: right.to_lowercase().replace('-', "") }, exec.clone(), "t", false, || {});
        wait("connected", || matches!(s.conn(), Conn::Connected { .. }));
        let pairing = match s.take_events().as_slice() {
            [Event::Paired(p)] => p.clone(),
            other => panic!("{other:?}"),
        };
        assert_eq!(pairing.fingerprint, pair::fingerprint(&cert));
        let dev = devices.list().pop().expect("device stored");
        assert_eq!((dev.kind, dev.info.is_some()), (Kind::Client, true));
        assert!(hub.peer(&dev.id).is_some());

        // Pane list arrives; with no executor role the active pane (8) is mirrored
        wait("panes", || s.panes().len() == 2);
        wait("mirror of the active pane", || s.screen_pane() == Some(8));
        // Not an executor yet: requests fail
        let out = hub.call(7, Request::ListDir { path: None }, &AtomicBool::new(false));
        assert!(out.is_error && out.text.contains("no executor"), "{out:?}");

        // Executor for pane 7: flagged in the list, the request runs on the client
        assert!(hub.set_executor(7, Some(&dev.id)));
        wait("executor flag", || s.panes().iter().any(|p| p.id == 7 && p.executor));
        let out = hub.call(7, Request::Shell { command: "echo remote-ok".into(), timeout_ms: None }, &AtomicBool::new(false));
        assert_eq!(out, Output::ok("remote-ok"));
        assert_eq!(hub.recent(7), ["$ echo remote-ok"]);

        // Watch pane 7, type into it
        s.watch(7);
        wait("watching 7", || s.screen_pane() == Some(7));
        assert!(s.send_input("ls\r"));
        wait("mirror", || s.screen().1.is_some_and(|sc| sc.lines[0][0].text == "7> ls\r"));
        assert!(!panes.typed.lock().unwrap().contains_key(&8));
        // Pane list carries the claude badge; "show on server" reaches the app
        assert!(s.panes().iter().any(|p| p.id == 7 && p.claude));
        assert!(s.focus(7));
        wait("focus", || *panes.focused.lock().unwrap() == [7]);

        // Link drops: the client resumes with its token (new session = like a restarted client)
        drop(s);
        wait("disconnect seen", || hub.peer(&dev.id).is_none());
        let s = Session::start(Target::Resume(pairing.clone()), exec.clone(), "t", false, || {});
        wait("resumed", || matches!(s.conn(), Conn::Connected { .. }));
        assert!(!hub.call(7, Request::ListDir { path: None }, &AtomicBool::new(false)).is_error);

        // Revoke: the client stops and forgets its pairing; resuming is refused; the executor role is gone
        assert!(devices.revoke(&dev.id));
        wait("revoked", || matches!(s.conn(), Conn::Stopped { .. }));
        assert!(s.take_events().iter().any(|e| matches!(e, Event::Forget)));
        wait("executor dropped", || hub.executor(7).is_none());
        let again = Session::start(Target::Resume(pairing), exec, "t", false, || {});
        wait("resume refused", || matches!(again.conn(), Conn::Stopped { .. }));
        let out = hub.call(7, Request::ListDir { path: None }, &AtomicBool::new(false));
        assert!(out.is_error);
    }

    #[test]
    fn ask_mode_and_mcp_bridge() {
        let (tls, cert) = crate::wire::tests::test_server_config();
        let devices = Arc::new(Devices::in_memory());
        let hub = Hub::new(devices.clone(), pair::fingerprint(&cert), Arc::new(FakePanes::default())).unwrap();
        let addr = listen(&hub, tls);
        let dir = tempfile::tempdir().unwrap();
        let exec = Arc::new(Executor::new(Shell::Posix("/bin/zsh".into()), dir.path().to_path_buf()));
        let s = Arc::new(Session::start(Target::Pair { addr, code: code(&devices) }, exec, "t", true, || {}));
        wait("connected", || matches!(s.conn(), Conn::Connected { .. }));
        assert!(hub.set_executor(1, Some(&devices.list()[0].id)));

        let sock = dir.path().join("link.sock");
        let _ipc = crate::ipc::IpcServer::start(&sock, hub.handle()).unwrap();
        let info = crate::ipc::call(&sock, 1, None, &AtomicBool::new(false));
        assert!(info.text.contains("\"os\""), "{info:?}");

        // Declined on the client
        let s2 = s.clone();
        let t = std::thread::spawn(move || {
            wait("ask", || s2.activity().iter().any(|a| a.state == crate::client::ActState::Asking));
            let id = s2.activity()[0].id;
            s2.approve(id, false);
        });
        let out = crate::ipc::call(&sock, 1, Some(Request::Shell { command: "echo no".into(), timeout_ms: None }), &AtomicBool::new(false));
        t.join().unwrap();
        assert!(out.is_error && out.text.contains("declined"), "{out:?}");

        // Approved
        let s2 = s.clone();
        let t = std::thread::spawn(move || {
            wait("ask", || s2.activity().iter().filter(|a| a.state == crate::client::ActState::Asking).count() == 1);
            let id = s2.activity().last().unwrap().id;
            s2.approve(id, true);
        });
        let out = crate::ipc::call(&sock, 1, Some(Request::Shell { command: "echo yes".into(), timeout_ms: None }), &AtomicBool::new(false));
        t.join().unwrap();
        assert_eq!(out, Output::ok("yes"));

        // Cancel from the agent side while waiting for approval
        let cancel = Arc::new(AtomicBool::new(false));
        let c2 = cancel.clone();
        let t = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            c2.store(true, Ordering::SeqCst);
        });
        let out = crate::ipc::call(&sock, 1, Some(Request::Shell { command: "echo late".into(), timeout_ms: None }), &cancel);
        t.join().unwrap();
        assert!(out.is_error);
        wait("declined after cancel", || s.activity().last().unwrap().state == crate::client::ActState::Declined);
    }

    #[test]
    fn one_client_executes_for_several_panes() {
        let (tls, cert) = crate::wire::tests::test_server_config();
        let devices = Arc::new(Devices::in_memory());
        let hub = Hub::new(devices.clone(), pair::fingerprint(&cert), Arc::new(FakePanes::default())).unwrap();
        let addr = listen(&hub, tls);
        let dir = tempfile::tempdir().unwrap();
        let exec = Arc::new(Executor::new(Shell::Posix("/bin/zsh".into()), dir.path().to_path_buf()));
        let s = Session::start(Target::Pair { addr, code: code(&devices) }, exec, "t", false, || {});
        wait("connected", || matches!(s.conn(), Conn::Connected { .. }));
        let id = devices.list()[0].id.clone();
        assert!(hub.set_executor(7, Some(&id)) && hub.set_executor(8, Some(&id)));
        assert!(!hub.set_executor(9, Some("nope")));
        for pane in [7, 8] {
            assert_eq!(hub.call(pane, Request::Shell { command: format!("echo {pane}"), timeout_ms: None }, &AtomicBool::new(false)), Output::ok(pane.to_string()));
        }
        // Default mirror: a pane it executes for, not the active one
        wait("mirror an executor pane", || s.screen_pane() == Some(7));
        hub.forget_pane(7);
        assert_eq!(hub.executors().into_keys().collect::<Vec<_>>(), [8]);
    }

    /// Files of the server over the link: list, download and upload (bigger than the flow-control window, CJK names,
    /// no overwriting), errors, cancelling both ways, and a revoke in the middle of a transfer
    #[test]
    fn files_go_both_ways_over_the_link() {
        use crate::client::TransferState;
        use crate::files::ErrorCode;
        let (tls, cert) = crate::wire::tests::test_server_config();
        let panes = Arc::new(FakePanes::default());
        let devices = Arc::new(Devices::in_memory());
        let hub = Hub::new(devices.clone(), pair::fingerprint(&cert), panes.clone()).unwrap();
        let addr = listen(&hub, tls);
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap().join("server");
        let here = tmp.path().canonicalize().unwrap().join("downloads");
        std::fs::create_dir_all(root.join("子目录")).unwrap();
        std::fs::create_dir_all(&here).unwrap();
        let big: Vec<u8> = (0..(3 * TRANSFER_WINDOW as usize + 12345)).map(|i| (i * 7 % 256) as u8).collect();
        std::fs::write(root.join("子目录/大文件.bin"), &big).unwrap();
        std::fs::write(root.join(".secret"), "x").unwrap();
        let exec = Arc::new(Executor::new(Shell::Posix("/bin/sh".into()), tmp.path().to_path_buf()));
        let s = Session::start(Target::Pair { addr, code: code(&devices) }, exec, "t", false, || {});
        wait("connected", || matches!(s.conn(), Conn::Connected { .. }));

        let listing = |pane: u64, path: &str, hidden: bool| {
            let id = s.list_files(pane, path, hidden).unwrap();
            let mut got = None;
            wait("listing", || {
                got = s.files().filter(|(i, _)| *i == id).map(|(_, r)| r);
                got.is_some()
            });
            got.unwrap()
        };
        // No known working directory yet
        assert!(matches!(listing(7, "", false), FilesResult::Err(e) if e.code == ErrorCode::NoRoot));
        *panes.cwd.lock().unwrap() = Some(root.clone());
        match listing(7, "", false) {
            FilesResult::Ok(l) => assert_eq!(l.entries.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(), ["子目录"]),
            other => panic!("{other:?}"),
        }
        assert!(matches!(listing(7, "", true), FilesResult::Ok(l) if l.entries.len() == 2));
        assert!(matches!(listing(7, "..", false), FilesResult::Err(e) if e.code == ErrorCode::BadPath));
        assert!(matches!(listing(8, "", false), FilesResult::Err(e) if e.code == ErrorCode::NoRoot));

        let finished = |id: u64| {
            let mut t = None;
            wait(&format!("transfer {id}: {:?}", s.transfers().iter().find(|t| t.id == id)), || {
                t = s.transfers().into_iter().find(|t| t.id == id && !matches!(t.state, TransferState::Starting | TransferState::Running));
                t.is_some()
            });
            t.unwrap()
        };
        let parts_in = |dir: &std::path::Path| std::fs::read_dir(dir).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().ends_with(".part")).count();

        // Download twice: the second doesn't replace the first
        let t = finished(s.download(7, "子目录/大文件.bin", &here));
        assert_eq!(t.state, TransferState::Done, "{t:?}");
        assert_eq!((t.name.as_str(), t.size, t.done), ("大文件.bin", big.len() as u64, big.len() as u64));
        assert_eq!(std::fs::read(&t.local).unwrap(), big);
        let t = finished(s.download(7, "子目录/大文件.bin", &here));
        assert_eq!(t.local, here.join("大文件 (1).bin"));
        // Errors come back as transfer failures
        let t = finished(s.download(7, "../x", &here));
        assert!(matches!(t.state, TransferState::Failed(_)), "{t:?}");
        let t = finished(s.download(7, "子目录", &here));
        assert!(matches!(t.state, TransferState::Failed(_)), "{t:?}");

        // Upload twice into the subfolder
        let local = here.join("上传.bin");
        std::fs::write(&local, &big[..2 * TRANSFER_WINDOW as usize + 7]).unwrap();
        let t = finished(s.upload(7, "子目录", &local));
        assert_eq!((t.state.clone(), t.name.as_str()), (TransferState::Done, "上传.bin"), "{t:?}");
        assert_eq!(std::fs::read(root.join("子目录/上传.bin")).unwrap(), std::fs::read(&local).unwrap());
        let t = finished(s.upload(7, "子目录", &local));
        assert_eq!(t.name, "上传 (1).bin");
        let t = finished(s.upload(7, "nope", &local));
        assert!(matches!(t.state, TransferState::Failed(_)), "{t:?}");

        // Both directions at once on the same link (each side keeps reading while it sends)
        let (down, up) = (s.download(7, "子目录/大文件.bin", &here), s.upload(7, "", &here.join("大文件.bin")));
        assert_eq!((finished(down).state, finished(up).state), (TransferState::Done, TransferState::Done));
        assert_eq!(std::fs::read(root.join("大文件.bin")).unwrap(), big);

        // Cancel from the client, both directions: nothing left behind on either side
        let huge = root.join("huge.bin");
        std::fs::File::create(&huge).unwrap().set_len(512 * 1024 * 1024).unwrap();
        let id = s.download(7, "huge.bin", &here);
        wait("download running", || s.transfers().iter().any(|t| t.id == id && t.done > 0));
        s.cancel_transfer(id);
        assert_eq!(finished(id).state, TransferState::Cancelled);
        let local_huge = here.join("huge-up.bin");
        std::fs::File::create(&local_huge).unwrap().set_len(512 * 1024 * 1024).unwrap();
        let id = s.upload(7, "", &local_huge);
        wait("upload running", || s.transfers().iter().any(|t| t.id == id && t.done > 0));
        s.cancel_transfer(id);
        assert_eq!(finished(id).state, TransferState::Cancelled);
        wait("server cleaned up", || parts_in(&root) == 0 && !root.join("huge-up.bin").exists());
        assert_eq!(parts_in(&here), 0);

        // Revoked in the middle of a download: it stops, no partial file stays here
        let id = s.download(7, "huge.bin", &here);
        wait("download running", || s.transfers().iter().any(|t| t.id == id && t.done > 0));
        let t0 = Instant::now();
        assert!(devices.revoke(&devices.list()[0].id));
        assert!(t0.elapsed() < Duration::from_millis(500), "revoke waited for the transfer: {:?}", t0.elapsed());
        assert!(matches!(finished(id).state, TransferState::Failed(_)));
        wait("partial removed", || parts_in(&here) == 0);
        assert!(!here.join("huge.bin").exists());
    }

    /// MCP servers on the client computer, through the whole path: the client's host runs the fake server, the session
    /// announces its tools, the hub keeps them for the pane, the bridge lists them next to the built-ins and calls them
    /// (text, a > 1 MB image intact, cancel, approval deny / allow-this-tool), tells the agent about changes
    /// (list_changed: new tool, executor removed / back, client gone)
    #[test]
    fn relayed_mcp_tools_end_to_end() {
        use crate::client::{ActState, Work};
        use crate::mcp_host::{fake, McpHost, Status};
        use serde_json::json;

        let (tls, cert) = crate::wire::tests::test_server_config();
        let devices = Arc::new(Devices::in_memory());
        let hub = Hub::new(devices.clone(), pair::fingerprint(&cert), Arc::new(FakePanes::default())).unwrap();
        let addr = listen(&hub, tls);
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("mcp.json");
        let exe = std::env::current_exe().unwrap();
        std::fs::write(&cfg, json!({"mcpServers": {"fake": fake::spec(&exe, &[]), "web": {"url": "http://x"}}}).to_string()).unwrap();
        let host = Arc::new(McpHost::new(cfg));
        host.reload();
        // The first start can be slow (cold re-exec of the test binary, the login shell asked for its PATH)
        let until = Instant::now() + Duration::from_secs(60);
        while !host.servers().iter().any(|s| s.name == "fake" && s.status == Status::Running) {
            assert!(Instant::now() < until, "fake server didn't start: {:?}", host.servers());
            std::thread::sleep(Duration::from_millis(50));
        }

        let exec = Arc::new(Executor::new(Shell::Posix("/bin/sh".into()), dir.path().to_path_buf()));
        let s = Arc::new(Session::start_with_host(Target::Pair { addr, code: code(&devices) }, exec, Some(host.clone()), "t", false, || {}));
        wait("connected", || matches!(s.conn(), Conn::Connected { .. }));
        let device = devices.list()[0].id.clone();
        // Not an executor of pane 7 yet: nothing relayed
        assert!(hub.relayed(7).servers.is_empty());
        assert!(hub.set_executor(7, Some(&device)));
        wait("catalog at the hub", || hub.relayed(7).servers.first().is_some_and(|s| s.name == "fake" && s.tools.len() == 8));
        assert!(hub.relayed(7).online);

        let sock = dir.path().join("link.sock");
        let _ipc = crate::ipc::IpcServer::start(&sock, hub.handle()).unwrap();
        let (mut agent, bridge) = crate::mcp::testing::Agent::start(sock.clone(), 7);
        let id = agent.request("initialize", json!({"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "t", "version": "1"}}));
        let init = agent.reply(id, 10);
        assert_eq!(init["result"]["capabilities"]["tools"]["listChanged"], true);
        assert!(init["result"]["instructions"].as_str().unwrap().contains("MCP servers (fake)"), "{init}");
        agent.send(json!({"jsonrpc":"2.0","method":"notifications/initialized"}));

        // Built-ins first, then the relayed tools with clean names and a description saying where they run
        let id = agent.request("tools/list", json!({}));
        let list = agent.reply(id, 10)["result"]["tools"].as_array().unwrap().clone();
        let names: Vec<&str> = list.iter().map(|t| t["name"].as_str().unwrap()).collect();
        assert_eq!(names[0], "remote_shell");
        assert!(names.contains(&"fake__echo") && names.contains(&"fake__image") && names.len() == 6 + 8, "{names:?}");
        assert!(names.iter().all(|n| n.len() <= crate::mcp::MAX_TOOL_NAME), "{names:?}");
        let echo = list.iter().find(|t| t["name"] == "fake__echo").unwrap();
        assert!(echo["description"].as_str().unwrap().starts_with("[Runs on ") && echo["description"].as_str().unwrap().ends_with("Echo the text back"));
        assert_eq!(echo["annotations"]["readOnlyHint"], true);

        // Calls: text, an image over 1 MB intact (content passed through unchanged), an error result
        let r = agent.call("fake__echo", json!({"text": "héllo 你好"}));
        assert_eq!(r, json!({"content": [{"type": "text", "text": "héllo 你好"}]}));
        let n = 1_500_000;
        let r = agent.call("fake__image", json!({"bytes": n}));
        assert_eq!(r["content"][1]["mimeType"], "image/png");
        assert_eq!(crate::files::b64::decode(r["content"][1]["data"].as_str().unwrap()).unwrap(), fake::image_bytes(n));
        assert_eq!(r["structuredContent"]["bytes"], n);
        assert_eq!(agent.call("fake__fail", json!({}))["isError"], true);
        let shown = s.activity().into_iter().find(|a| matches!(&a.req, Work::Tool { tool, .. } if tool == "image")).unwrap();
        assert_eq!((shown.state, shown.output.as_deref()), (ActState::Done, Some("here\n[image image/png 1.5 MB]")));
        assert_eq!(hub.recent(7).last().unwrap(), "fake/fail");
        // Built-ins keep working next to them
        assert_eq!(agent.call("remote_shell", json!({"command": "echo builtin"}))["content"][0]["text"], "builtin");

        // Cancel from the agent: the slow call ends quickly, the client stops it
        let id = agent.request("tools/call", json!({"name": "fake__slow", "arguments": {}}));
        wait("slow running", || s.activity().iter().any(|a| a.state == ActState::Running && a.req.summary() == "fake/slow"));
        let t0 = Instant::now();
        agent.send(json!({"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId": id}}));
        assert_eq!(agent.reply(id, 10)["result"]["isError"], true);
        assert!(t0.elapsed() < Duration::from_secs(5));
        wait("stopped on the client", || s.activity().iter().any(|a| a.req.summary() == "fake/slow" && a.state == ActState::Failed));

        // Ask mode: declined → error result; "allow this tool" → this and later calls of it run without asking
        s.set_ask(true);
        let s2 = s.clone();
        let t = std::thread::spawn(move || {
            wait("ask", || s2.activity().iter().any(|a| a.state == ActState::Asking));
            let a = s2.activity().into_iter().find(|a| a.state == ActState::Asking).unwrap();
            assert!(matches!(&a.req, Work::Tool { read_only: true, .. }) && a.req.summary() == r#"fake/echo {"text":"x"}"#, "{:?}", a.req);
            s2.approve(a.id, false);
        });
        let r = agent.call("fake__echo", json!({"text": "x"}));
        t.join().unwrap();
        assert!(r["isError"] == true && r["content"][0]["text"].as_str().unwrap().contains("declined"), "{r}");
        let s2 = s.clone();
        let t = std::thread::spawn(move || {
            wait("ask", || s2.activity().iter().any(|a| a.state == ActState::Asking));
            s2.allow_tool("fake/echo");
        });
        assert_eq!(agent.call("fake__echo", json!({"text": "y"}))["content"][0]["text"], "y");
        t.join().unwrap();
        assert_eq!(agent.call("fake__echo", json!({"text": "z"}))["content"][0]["text"], "z");
        assert_eq!(s.allowed_tools(), ["fake/echo"]);
        s.set_ask(false);

        // The server adds a tool: the agent is told, and the new tool is listed and callable
        agent.call("fake__add_tool", json!({}));
        agent.list_changed(15);
        assert!(agent.tool_names().contains(&"fake__extra".to_string()));
        // The fake server lists it but doesn't implement it: its own error comes back, so the call reached it
        let r = agent.call("fake__extra", json!({}));
        assert!(r["isError"] == true && r["content"][0]["text"].as_str().unwrap().contains("unknown tool extra"), "{r}");

        // Executor removed: relayed tools disappear (told), calls fail clearly; picked again: back
        hub.set_executor(7, None);
        agent.list_changed(10);
        assert_eq!(agent.tool_names().len(), 6);
        let r = agent.call("fake__echo", json!({"text": "x"}));
        assert!(r["isError"] == true && r["content"][0]["text"].as_str().unwrap().contains("unknown tool"), "{r}");
        hub.set_executor(7, Some(&device));
        agent.list_changed(10);
        assert_eq!(agent.tool_names().len(), 6 + 9);

        // The server is disabled on the client: its tools go away
        host.set_enabled("fake", false).unwrap();
        agent.list_changed(10);
        assert_eq!(agent.tool_names().len(), 6);
        host.set_enabled("fake", true).unwrap();
        agent.list_changed(30);
        assert_eq!(agent.tool_names().len(), 6 + 8);

        // The client goes away: after a short grace its tools disappear and the agent is told
        drop(s);
        agent.list_changed(15);
        assert_eq!(agent.tool_names().len(), 6);
        let r = agent.call("fake__echo", json!({}));
        assert_eq!(r["isError"], true);

        drop(agent);
        bridge.join().unwrap();
        drop(host);
    }
}
