//! Server side: client handshakes, pane lists and screens for every connected client, and forwarding agent requests
//! to the executor device a pane picked.
//!
//! The hub has no listener: the shared Remote listener (`vg-remote`) hands it TLS connections that negotiated
//! [`crate::ALPN`] ([`HubHandle::serve`]). Clients pair with the App through the app-wide code in [`Devices`] and come
//! back with their token after a dropped link or an App restart. A client may be the executor for several panes; one
//! connection per device (a newer one replaces the older). Requests made while the executor is briefly away wait for it;
//! results finished during the outage are delivered after the reconnect.

use std::collections::HashMap;
use std::io;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::devices::{Devices, Kind, PairError};
use crate::pair::{self, Role};
use crate::proto::{Auth, ClientInfo, Output, PaneInfo, Request, Screen, ToClient, ToServer, VERSION};
use crate::wire::{Link, LinkSender};

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(15);
/// How long a request waits for a disconnected executor to come back
const RECONNECT_WAIT: Duration = Duration::from_secs(20);
const MIRROR_EVERY: Duration = Duration::from_millis(60);
const RECENT_KEEP: usize = 20;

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
    tx: Sender<Output>,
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
}

impl Inner {
    fn changed(&self) {
        if let Some(f) = self.changed.lock().unwrap().clone() {
            f();
        }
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
            let _ = p.tx.send(Output::err(reason));
        }
    }
}

fn call(inner: &Inner, pane: u64, req: Request, cancel: &AtomicBool) -> Output {
    if inner.closed.load(Ordering::SeqCst) {
        return Output::err("CompassOne stopped the remote link");
    }
    let id = inner.next_id.fetch_add(1, Ordering::Relaxed);
    let (tx, rx) = mpsc::channel();
    let summary = req.summary();
    // Wait for the executor to be connected (it may be reconnecting)
    let started = Instant::now();
    let device = loop {
        {
            let mut st = inner.state.lock().unwrap();
            let Some(device) = st.executors.get(&pane).cloned() else {
                return Output::err("This CompassOne pane has no executor device any more. Ask the user to pick one (status bar → Remote → Executor).");
            };
            if let Some(c) = st.conns.get(&device).filter(|c| c.sender.is_alive()) {
                if c.sender.send(&ToClient::Exec { id, req: req.clone() }) {
                    st.pending.insert(id, Pending { device: device.clone(), pane, tx });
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
            return Output::err("The executor device is not connected. Ask the user to start CompassOne Client on that computer and connect it.");
        }
        std::thread::sleep(Duration::from_millis(100));
    };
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
        let mut st = inner.state.lock().unwrap();
        st.pending.remove(&id);
        if let Some(c) = st.conns.get(&device) {
            c.sender.send(&ToClient::Cancel { id });
        }
        if cancel.load(Ordering::SeqCst) {
            Output::err("cancelled")
        } else {
            Output::err("no result from the executor device in time (it may have disconnected); the request was cancelled")
        }
    });
    inner.changed();
    out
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
                        let _ = p.tx.send(out);
                    }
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
    {
        let mut st = inner.state.lock().unwrap();
        if st.conns.get(&me).is_some_and(|c| c.id == conn_id) {
            st.conns.remove(&me);
        }
    }
    inner.devices.touch(&me);
    inner.changed();
    Ok(())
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
}
