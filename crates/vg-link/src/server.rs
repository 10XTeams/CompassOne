//! Server side: listens for clients, pairs them with panes, forwards agent requests, pushes pane screens.
//!
//! A pane is *bound* when the user asks for a client on it: it gets a pairing code; the first client that proves the
//! code takes the binding and receives a token, which it uses to reconnect after a dropped link. One client per pane.
//! Requests made while the client is briefly away wait for it to come back; results finished during the outage are
//! delivered after the reconnect.

use std::collections::HashMap;
use std::io;
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::pair::{self, Role};
use crate::proto::{Auth, ClientInfo, Output, Request, Screen, ToClient, ToServer, VERSION};
use crate::wire::{Link, LinkSender};

/// A pairing code is valid this long
pub const CODE_TTL: Duration = Duration::from_secs(10 * 60);
const MAX_FAILURES: u32 = 5;
const LOCKOUT: Duration = Duration::from_secs(60);
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(15);
/// How long a request waits for a disconnected client to come back
const RECONNECT_WAIT: Duration = Duration::from_secs(20);
const MIRROR_EVERY: Duration = Duration::from_millis(60);
const MAX_CONNECTIONS: usize = 16;

/// What the hub needs from the app
pub trait Panes: Send + Sync + 'static {
    /// Type into the pane (`paste`: as a paste, bracketed if the program asked for it); false when the pane no longer exists
    fn write(&self, pane: u64, text: &str, paste: bool) -> bool;
    /// Current screen; None when the pane no longer exists
    fn screen(&self, pane: u64) -> Option<Screen>;
}

/// Binding state for the UI
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Status {
    /// Pairing code still waiting for a client (None once paired)
    pub code: Option<String>,
    pub code_left: Option<Duration>,
    pub paired: bool,
    pub connected: bool,
    pub info: Option<ClientInfo>,
    pub peer: Option<SocketAddr>,
    /// Requests in flight
    pub busy: usize,
    /// Latest requests, newest last
    pub recent: Vec<String>,
}

struct ClientConn {
    id: u64,
    sender: LinkSender<ToClient>,
    peer: SocketAddr,
}

#[derive(Default)]
struct Binding {
    code: Option<(String, Instant)>,
    token: Option<String>,
    client: Option<ClientConn>,
    info: Option<ClientInfo>,
    pending: HashMap<u64, Sender<Output>>,
    last_screen: Option<Screen>,
    recent: Vec<String>,
}

struct Inner {
    panes: Arc<dyn Panes>,
    bindings: Mutex<HashMap<u64, Binding>>,
    failures: Mutex<(u32, Option<Instant>)>,
    fingerprint: String,
    server_name: String,
    next_id: AtomicU64,
    closed: AtomicBool,
    changed: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
}

impl Inner {
    fn changed(&self) {
        if let Some(f) = self.changed.lock().unwrap().clone() {
            f();
        }
    }
}

/// Cloneable access for request forwarders (the local socket for MCP bridges)
#[derive(Clone)]
pub struct HubHandle(Arc<Inner>);

impl HubHandle {
    pub fn call(&self, pane: u64, req: Request, cancel: &AtomicBool) -> Output {
        if self.0.closed.load(Ordering::SeqCst) {
            return Output::err("CompassOne stopped the client link");
        }
        call(&self.0, pane, req, cancel)
    }

    pub fn info(&self, pane: u64) -> Option<ClientInfo> {
        self.0.bindings.lock().unwrap().get(&pane).and_then(|b| b.info.clone())
    }
}

pub struct Hub {
    inner: Arc<Inner>,
    addr: SocketAddr,
    threads: Vec<JoinHandle<()>>,
}

impl Hub {
    /// Listen on `ip:port` (0 = any free port). `fingerprint`: SHA-256 of the certificate in `tls`
    pub fn start(ip: Ipv4Addr, port: u16, tls: Arc<rustls::ServerConfig>, fingerprint: String, panes: Arc<dyn Panes>) -> io::Result<Hub> {
        if ip.is_unspecified() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "0.0.0.0"));
        }
        let listener = TcpListener::bind(SocketAddr::from((ip, port)))?;
        let addr = listener.local_addr()?;
        let inner = Arc::new(Inner {
            panes,
            bindings: Mutex::new(HashMap::new()),
            failures: Mutex::new((0, None)),
            fingerprint,
            server_name: crate::exec::hostname(),
            next_id: AtomicU64::new(1),
            closed: AtomicBool::new(false),
            changed: Mutex::new(None),
        });
        let accept = {
            let inner = inner.clone();
            std::thread::Builder::new().name("vg-link-accept".into()).spawn(move || accept_loop(listener, inner, tls))?
        };
        let mirror = {
            let inner = inner.clone();
            std::thread::Builder::new().name("vg-link-mirror".into()).spawn(move || mirror_loop(inner))?
        };
        Ok(Hub { inner, addr, threads: vec![accept, mirror] })
    }

    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    pub fn handle(&self) -> HubHandle {
        HubHandle(self.inner.clone())
    }

    /// Called when a binding's state changes (client connected / left, request done): repaint the UI
    pub fn set_on_change(&self, f: impl Fn() + Send + Sync + 'static) {
        *self.inner.changed.lock().unwrap() = Some(Arc::new(f));
    }

    /// Bind `pane`, or give it a fresh code while no client has paired yet. None when a client already paired
    /// (unbind first to switch to another client)
    pub fn bind(&self, pane: u64) -> Option<String> {
        let mut map = self.inner.bindings.lock().unwrap();
        let binding = map.entry(pane).or_default();
        if binding.token.is_some() {
            return None;
        }
        let code = pair::new_code();
        binding.code = Some((code.clone(), Instant::now()));
        drop(map);
        self.inner.changed();
        Some(code)
    }

    /// End the binding: the client is told to forget its token, requests in flight fail
    pub fn unbind(&self, pane: u64, reason: &str) {
        let removed = self.inner.bindings.lock().unwrap().remove(&pane);
        if let Some(b) = removed {
            finish_binding(b, reason);
        }
        self.inner.changed();
    }

    pub fn bound_panes(&self) -> Vec<u64> {
        let mut v: Vec<u64> = self.inner.bindings.lock().unwrap().keys().copied().collect();
        v.sort();
        v
    }

    pub fn status(&self, pane: u64) -> Option<Status> {
        let b = self.inner.bindings.lock().unwrap();
        let b = b.get(&pane)?;
        let code = b.code.as_ref().filter(|(_, at)| at.elapsed() < CODE_TTL);
        Some(Status {
            code: code.map(|(c, _)| c.clone()),
            code_left: code.map(|(_, at)| CODE_TTL.saturating_sub(at.elapsed())),
            paired: b.token.is_some(),
            connected: b.client.as_ref().is_some_and(|c| c.sender.is_alive()),
            info: b.info.clone(),
            peer: b.client.as_ref().map(|c| c.peer),
            busy: b.pending.len(),
            recent: b.recent.clone(),
        })
    }

    /// Info of the client bound to `pane`, if one has connected
    pub fn info(&self, pane: u64) -> Option<ClientInfo> {
        self.inner.bindings.lock().unwrap().get(&pane).and_then(|b| b.info.clone())
    }

    /// Run `req` on the client bound to `pane`; blocks until the result, a timeout, or `cancel`
    pub fn call(&self, pane: u64, req: Request, cancel: &AtomicBool) -> Output {
        call(&self.inner, pane, req, cancel)
    }
}

impl Drop for Hub {
    fn drop(&mut self) {
        self.inner.closed.store(true, Ordering::SeqCst);
        let bindings: Vec<Binding> = self.inner.bindings.lock().unwrap().drain().map(|(_, b)| b).collect();
        for b in bindings {
            // Not unbound: the client keeps its token and gets "pairing needed" if this app instance doesn't come back
            for (_, tx) in b.pending {
                let _ = tx.send(Output::err("CompassOne stopped the client link"));
            }
            if let Some(c) = b.client {
                c.sender.close();
            }
        }
        let _ = TcpStream::connect_timeout(&self.addr, Duration::from_millis(300));
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}

fn finish_binding(b: Binding, reason: &str) {
    for (_, tx) in b.pending {
        let _ = tx.send(Output::err(format!("the remote client was unbound: {reason}")));
    }
    if let Some(c) = b.client {
        c.sender.send(&ToClient::Unbound { reason: reason.to_string() });
        c.sender.close();
    }
}

fn call(inner: &Inner, pane: u64, req: Request, cancel: &AtomicBool) -> Output {
    let id = inner.next_id.fetch_add(1, Ordering::Relaxed);
    let (tx, rx) = mpsc::channel();
    let summary = req.summary();
    // Wait for a connected client (it may be reconnecting)
    let started = Instant::now();
    loop {
        {
            let mut map = inner.bindings.lock().unwrap();
            let Some(b) = map.get_mut(&pane) else {
                return Output::err("This CompassOne pane is not bound to a remote client any more. Ask the user to bind one (pane menu → Client mode).");
            };
            if let Some(c) = b.client.as_ref().filter(|c| c.sender.is_alive()) {
                if c.sender.send(&ToClient::Exec { id, req: req.clone() }) {
                    b.pending.insert(id, tx);
                    b.recent.push(summary);
                    if b.recent.len() > 20 {
                        b.recent.remove(0);
                    }
                    break;
                }
            }
        }
        if started.elapsed() > RECONNECT_WAIT || cancel.load(Ordering::SeqCst) || inner.closed.load(Ordering::SeqCst) {
            return Output::err("The remote client is not connected. Ask the user to start compassone-client on the other computer and connect it to this pane.");
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    inner.changed();

    let deadline = Instant::now() + req.wait_limit();
    let out = loop {
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(out) => break Some(out),
            Err(mpsc::RecvTimeoutError::Disconnected) => break None,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
        if cancel.load(Ordering::SeqCst) || Instant::now() > deadline {
            break None;
        }
    };
    let out = out.unwrap_or_else(|| {
        let mut map = inner.bindings.lock().unwrap();
        if let Some(b) = map.get_mut(&pane) {
            b.pending.remove(&id);
            if let Some(c) = &b.client {
                c.sender.send(&ToClient::Cancel { id });
            }
        }
        if cancel.load(Ordering::SeqCst) {
            Output::err("cancelled")
        } else {
            Output::err("no result from the remote client in time (it may have disconnected); the request was cancelled")
        }
    });
    inner.changed();
    out
}

/// Holds a connection slot; returns it on drop
struct Slot(Arc<AtomicUsize>);

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

fn accept_loop(listener: TcpListener, inner: Arc<Inner>, tls: Arc<rustls::ServerConfig>) {
    let active = Arc::new(AtomicUsize::new(0));
    for stream in listener.incoming() {
        if inner.closed.load(Ordering::SeqCst) {
            break;
        }
        let Ok(stream) = stream else { continue };
        if active.fetch_add(1, Ordering::AcqRel) >= MAX_CONNECTIONS {
            active.fetch_sub(1, Ordering::AcqRel);
            continue;
        }
        let slot = Slot(active.clone());
        let (inner, tls) = (inner.clone(), tls.clone());
        let _ = std::thread::Builder::new().name("vg-link-conn".into()).spawn(move || {
            let _slot = slot;
            if let Err(e) = serve(stream, &inner, tls) {
                log::debug!("link: {e}");
            }
        });
    }
}

fn reject(link: &Link<ToClient, ToServer>, reason: &str, retry: bool) -> io::Result<()> {
    link.send(&ToClient::Reject { reason: reason.to_string(), retry });
    // Give the pump a moment to flush before the link is dropped
    std::thread::sleep(Duration::from_millis(200));
    Err(io::Error::new(io::ErrorKind::PermissionDenied, reason.to_string()))
}

/// Locked after too many wrong codes; returns the time left
fn locked(inner: &Inner) -> Option<Duration> {
    let mut f = inner.failures.lock().unwrap();
    match f.1 {
        Some(until) if until > Instant::now() => Some(until - Instant::now()),
        Some(_) => {
            *f = (0, None);
            None
        }
        None => None,
    }
}

fn serve(stream: TcpStream, inner: &Arc<Inner>, tls: Arc<rustls::ServerConfig>) -> io::Result<()> {
    let link: Link<ToClient, ToServer> = Link::accept(stream, tls)?;
    let Some(ToServer::Hello { version, auth, info }) = link.recv_timeout(HANDSHAKE_TIMEOUT) else {
        return Err(io::Error::other("no hello"));
    };
    if version != VERSION {
        return reject(&link, "客户端和 CompassOne 版本不兼容,请升级到同一版本 / Client and CompassOne versions don't match; update both", false);
    }
    let pane = match auth {
        Auth::Pair { nonce: nonce_c } => {
            if let Some(left) = locked(inner) {
                return reject(&link, &format!("授权码错误次数太多,请 {} 秒后再试 / Too many wrong codes; try again in {}s", left.as_secs() + 1, left.as_secs() + 1), true);
            }
            let nonce_s = pair::new_nonce();
            link.send(&ToClient::Challenge { nonce: nonce_s.clone() });
            let Some(ToServer::Proof { mac }) = link.recv_timeout(HANDSHAKE_TIMEOUT) else {
                return Err(io::Error::other("no proof"));
            };
            let found = {
                let mut map = inner.bindings.lock().unwrap();
                let hit = map.iter_mut().find_map(|(pane, b)| {
                    let (code, at) = b.code.as_ref()?;
                    (at.elapsed() < CODE_TTL && pair::verify(code, Role::Client, &inner.fingerprint, &nonce_c, &nonce_s, &mac))
                        .then(|| (*pane, code.clone()))
                });
                hit.map(|(pane, code)| {
                    let b = map.get_mut(&pane).expect("found above");
                    let token = pair::new_token();
                    b.code = None;
                    b.token = Some(token.clone());
                    (pane, code, token)
                })
            };
            let Some((pane, code, token)) = found else {
                let mut f = inner.failures.lock().unwrap();
                f.0 += 1;
                if f.0 >= MAX_FAILURES {
                    *f = (0, Some(Instant::now() + LOCKOUT));
                }
                drop(f);
                return reject(&link, "授权码不对或已过期 / Wrong or expired code", true);
            };
            inner.failures.lock().unwrap().0 = 0;
            let proof = pair::proof(&code, Role::Server, &inner.fingerprint, &nonce_c, &nonce_s);
            link.send(&ToClient::Welcome { proof: Some(proof), token, server: inner.server_name.clone() });
            pane
        }
        Auth::Resume { token } => {
            let pane = inner
                .bindings
                .lock()
                .unwrap()
                .iter()
                .find(|(_, b)| b.token.as_deref().is_some_and(|t| pair::constant_time_eq(t.as_bytes(), token.as_bytes())))
                .map(|(p, _)| *p);
            let Some(pane) = pane else {
                return reject(&link, "这个配对已失效(窗格已关闭或已解除绑定),请重新输入授权码 / This pairing has ended (pane closed or unbound); enter a new code", false);
            };
            link.send(&ToClient::Welcome { proof: None, token, server: inner.server_name.clone() });
            pane
        }
    };

    // Attach: replaces an older connection of the same client
    let conn_id = inner.next_id.fetch_add(1, Ordering::Relaxed);
    {
        let mut map = inner.bindings.lock().unwrap();
        let Some(b) = map.get_mut(&pane) else { return Ok(()) };
        if let Some(old) = b.client.take() {
            old.sender.close();
        }
        b.client = Some(ClientConn { id: conn_id, sender: link.sender(), peer: link.peer() });
        b.info = Some(info);
        b.last_screen = None; // send a full screen right away
    }
    inner.changed();

    loop {
        let msg = link.recv_timeout(Duration::from_millis(500));
        if inner.closed.load(Ordering::SeqCst) {
            break;
        }
        match msg {
            Some(ToServer::Result { id, out }) => {
                let tx = inner.bindings.lock().unwrap().get_mut(&pane).and_then(|b| b.pending.remove(&id));
                if let Some(tx) = tx {
                    let _ = tx.send(out);
                }
            }
            Some(ToServer::Input { text, paste }) => {
                inner.panes.write(pane, &text, paste);
            }
            Some(ToServer::Cwd { cwd }) => {
                if let Some(info) = inner.bindings.lock().unwrap().get_mut(&pane).and_then(|b| b.info.as_mut()) {
                    info.cwd = cwd;
                }
                inner.changed();
            }
            Some(_) => {}
            None if !link.is_alive() => break,
            None => {
                // Binding removed or taken over by a newer connection: stop
                let mine = inner.bindings.lock().unwrap().get(&pane).and_then(|b| b.client.as_ref().map(|c| c.id)) == Some(conn_id);
                if !mine {
                    break;
                }
            }
        }
    }
    {
        let mut map = inner.bindings.lock().unwrap();
        if let Some(b) = map.get_mut(&pane) {
            if b.client.as_ref().is_some_and(|c| c.id == conn_id) {
                b.client = None;
            }
        }
    }
    inner.changed();
    Ok(())
}

fn mirror_loop(inner: Arc<Inner>) {
    while !inner.closed.load(Ordering::SeqCst) {
        std::thread::sleep(MIRROR_EVERY);
        let targets: Vec<(u64, LinkSender<ToClient>)> = inner
            .bindings
            .lock()
            .unwrap()
            .iter()
            .filter_map(|(p, b)| b.client.as_ref().filter(|c| c.sender.is_alive()).map(|c| (*p, c.sender.clone())))
            .collect();
        for (pane, sender) in targets {
            match inner.panes.screen(pane) {
                None => {
                    // Pane closed
                    let removed = inner.bindings.lock().unwrap().remove(&pane);
                    if let Some(b) = removed {
                        finish_binding(b, "窗格已关闭 / the pane was closed");
                    }
                    inner.changed();
                }
                Some(screen) => {
                    let mut map = inner.bindings.lock().unwrap();
                    let Some(b) = map.get_mut(&pane) else { continue };
                    if b.last_screen.as_ref() != Some(&screen) {
                        sender.send(&ToClient::Screen(screen.clone()));
                        b.last_screen = Some(screen);
                    }
                }
            }
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::client::{Conn, Event, Session, Target};
    use crate::exec::{Executor, Shell};
    use crate::proto::Run;

    #[derive(Default)]
    struct FakePanes {
        typed: Mutex<String>,
        gone: AtomicBool,
    }

    impl Panes for FakePanes {
        fn write(&self, _pane: u64, text: &str, _paste: bool) -> bool {
            self.typed.lock().unwrap().push_str(text);
            true
        }
        fn screen(&self, _pane: u64) -> Option<Screen> {
            if self.gone.load(Ordering::SeqCst) {
                return None;
            }
            let typed = self.typed.lock().unwrap().clone();
            Some(Screen { cols: 80, rows: 1, lines: vec![vec![Run { col: 0, text: format!("> {typed}"), ..Run::default() }]], ..Screen::default() })
        }
    }

    fn wait(what: &str, mut f: impl FnMut() -> bool) {
        let until = Instant::now() + Duration::from_secs(10);
        while !f() {
            assert!(Instant::now() < until, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn pair_run_mirror_reconnect_unbind() {
        let (tls, cert) = crate::wire::tests::test_server_config();
        let panes = Arc::new(FakePanes::default());
        let hub = Hub::start(Ipv4Addr::LOCALHOST, 0, tls, pair::fingerprint(&cert), panes.clone()).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let exec = Arc::new(Executor::new(Shell::Posix("/bin/zsh".into()), dir.path().canonicalize().unwrap()));

        // Wrong code: refused, nothing bound
        let code = hub.bind(7).unwrap();
        let bad = Session::start(Target::Pair { addr: hub.addr(), code: "2222-2222".into() }, exec.clone(), "t", false, || {});
        wait("refusal", || matches!(bad.conn(), Conn::Stopped { .. }));
        assert!(!hub.status(7).unwrap().paired);

        // Right code (typed in lowercase without the dash)
        let s = Session::start(Target::Pair { addr: hub.addr(), code: code.to_lowercase().replace('-', "") }, exec.clone(), "t", false, || {});
        wait("connected", || matches!(s.conn(), Conn::Connected { .. }));
        let pairing = match s.take_events().as_slice() {
            [Event::Paired(p)] => p.clone(),
            other => panic!("{other:?}"),
        };
        assert_eq!(pairing.fingerprint, pair::fingerprint(&cert));
        let st = hub.status(7).unwrap();
        assert!(st.paired && st.connected && st.code.is_none());
        assert_eq!(hub.bind(7), None, "already paired");

        // Agent request round trip
        let out = hub.call(7, Request::Shell { command: "echo remote-ok".into(), timeout_ms: None }, &AtomicBool::new(false));
        assert_eq!(out, Output::ok("remote-ok"));
        assert!(s.activity().iter().any(|a| a.output.as_deref() == Some("remote-ok")));

        // Typing on the client reaches the pane; the pane's screen reaches the client
        assert!(s.send_input("ls\r"));
        wait("mirror", || s.screen().1.is_some_and(|sc| sc.lines[0][0].text == "> ls\r"));

        // Link drops: the client resumes with its token (new session = like a restarted client)
        drop(s);
        wait("disconnect seen", || !hub.status(7).unwrap().connected);
        let s = Session::start(Target::Resume(pairing.clone()), exec.clone(), "t", false, || {});
        wait("resumed", || matches!(s.conn(), Conn::Connected { .. }));
        assert_eq!(hub.call(7, Request::ListDir { path: None }, &AtomicBool::new(false)).is_error, false);

        // Unbind: the client stops and forgets its pairing; resuming is refused
        hub.unbind(7, "test");
        wait("unbound", || matches!(s.conn(), Conn::Stopped { .. }));
        assert!(s.take_events().iter().any(|e| matches!(e, Event::Forget)));
        let again = Session::start(Target::Resume(pairing), exec, "t", false, || {});
        wait("resume refused", || matches!(again.conn(), Conn::Stopped { .. }));
        let out = hub.call(7, Request::ListDir { path: None }, &AtomicBool::new(false));
        assert!(out.is_error && out.text.contains("not bound"));
    }

    #[test]
    fn ask_mode_and_mcp_bridge() {
        let (tls, cert) = crate::wire::tests::test_server_config();
        let hub = Hub::start(Ipv4Addr::LOCALHOST, 0, tls, pair::fingerprint(&cert), Arc::new(FakePanes::default())).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let exec = Arc::new(Executor::new(Shell::Posix("/bin/zsh".into()), dir.path().to_path_buf()));
        let code = hub.bind(1).unwrap();
        let s = Arc::new(Session::start(Target::Pair { addr: hub.addr(), code }, exec, "t", true, || {}));
        wait("connected", || matches!(s.conn(), Conn::Connected { .. }));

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
}
