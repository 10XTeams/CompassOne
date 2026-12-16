//! Client side session: connect (pair or resume), run what the server asks, mirror the pane it watches, reconnect when
//! the link drops.
//!
//! Commands keep running while the link is down; their results are queued and sent after the reconnect, so the agent
//! still gets them if it is waiting.

use std::collections::{HashMap, VecDeque};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::exec::Executor;
use crate::pair::{self, Role};
use crate::proto::{Auth, Output, PaneInfo, Request, Screen, ToClient, ToServer, VERSION};
use crate::tls::{client_config, Expect};
use crate::wire::{Link, LinkSender};

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(15);
const RETRY_EVERY: Duration = Duration::from_secs(2);
const ACTIVITY_KEEP: usize = 200;

/// What to connect with
#[derive(Debug, Clone)]
pub enum Target {
    Pair { addr: SocketAddr, code: String },
    Resume(Pairing),
}

/// Saved after a successful pairing; used to reconnect without the code
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Pairing {
    pub addr: SocketAddr,
    pub token: String,
    pub fingerprint: String,
    pub server: String,
    /// Protocol version it was made with: pairings from an incompatible version are dropped on load
    #[serde(default)]
    pub version: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Conn {
    Connecting,
    Connected { server: String },
    /// Link dropped; retrying in the background
    Reconnecting { reason: String },
    /// Gave up: wrong code, device revoked, certificate changed… The user has to act
    Stopped { reason: String },
}

#[derive(Debug, Clone)]
pub enum Event {
    /// Save it: the next start can resume without a code
    Paired(Pairing),
    /// Saved pairing is no longer valid: delete it
    Forget,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActState {
    /// Waiting for the user to approve (ask mode)
    Asking,
    Running,
    Done,
    Failed,
    Declined,
}

#[derive(Debug, Clone)]
pub struct Activity {
    pub id: u64,
    pub req: Request,
    pub state: ActState,
    pub output: Option<String>,
    pub started: Instant,
    pub took: Option<Duration>,
}

struct Shared {
    stop: AtomicBool,
    ask: AtomicBool,
    executor: Arc<Executor>,
    version: String,
    notify: Arc<dyn Fn() + Send + Sync>,
    conn: Mutex<Conn>,
    link: Mutex<Option<LinkSender<ToServer>>>,
    /// (generation, pane, screen)
    screen: Mutex<(u64, Option<u64>, Option<Screen>)>,
    panes: Mutex<Vec<PaneInfo>>,
    /// Pane the user picked to mirror (sent again after a reconnect)
    watch: Mutex<Option<u64>>,
    activity: Mutex<VecDeque<Activity>>,
    events: Mutex<Vec<Event>>,
    unsent: Mutex<Vec<(u64, Output)>>,
    running: Mutex<HashMap<u64, Arc<AtomicBool>>>,
    approvals: Mutex<HashMap<u64, Sender<bool>>>,
}

impl Shared {
    fn set_conn(&self, c: Conn) {
        *self.conn.lock().unwrap() = c;
        (self.notify)();
    }

    fn update(&self, id: u64, f: impl FnOnce(&mut Activity)) {
        if let Some(a) = self.activity.lock().unwrap().iter_mut().find(|a| a.id == id) {
            f(a);
        }
        (self.notify)();
    }

    fn deliver(&self, id: u64, out: Output) {
        let sent = self.link.lock().unwrap().as_ref().is_some_and(|l| l.send(&ToServer::Result { id, out: out.clone() }));
        if !sent {
            self.unsent.lock().unwrap().push((id, out));
        }
    }
}

pub struct Session {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl Session {
    /// `notify` is called from background threads whenever something visible changed (repaint)
    pub fn start(target: Target, executor: Arc<Executor>, version: &str, ask: bool, notify: impl Fn() + Send + Sync + 'static) -> Session {
        let shared = Arc::new(Shared {
            stop: AtomicBool::new(false),
            ask: AtomicBool::new(ask),
            executor,
            version: version.to_string(),
            notify: Arc::new(notify),
            conn: Mutex::new(Conn::Connecting),
            link: Mutex::new(None),
            screen: Mutex::new((0, None, None)),
            panes: Mutex::new(Vec::new()),
            watch: Mutex::new(None),
            activity: Mutex::new(VecDeque::new()),
            events: Mutex::new(Vec::new()),
            unsent: Mutex::new(Vec::new()),
            running: Mutex::new(HashMap::new()),
            approvals: Mutex::new(HashMap::new()),
        });
        let thread = {
            let shared = shared.clone();
            std::thread::Builder::new().name("vg-link-client".into()).spawn(move || run(target, &shared)).ok()
        };
        Session { shared, thread }
    }

    pub fn conn(&self) -> Conn {
        self.shared.conn.lock().unwrap().clone()
    }

    /// (generation, screen): the generation changes with every new screen
    pub fn screen(&self) -> (u64, Option<Screen>) {
        let s = self.shared.screen.lock().unwrap();
        (s.0, s.2.clone())
    }

    /// The pane the mirrored screen belongs to
    pub fn screen_pane(&self) -> Option<u64> {
        self.shared.screen.lock().unwrap().1
    }

    /// The server's panes (`executor`: this computer runs that pane's agent commands)
    pub fn panes(&self) -> Vec<PaneInfo> {
        self.shared.panes.lock().unwrap().clone()
    }

    /// Mirror `pane` from now on
    pub fn watch(&self, pane: u64) {
        *self.shared.watch.lock().unwrap() = Some(pane);
        if let Some(l) = self.shared.link.lock().unwrap().as_ref() {
            l.send(&ToServer::Watch { pane });
        }
    }

    /// Switch to `pane` on the server
    pub fn focus(&self, pane: u64) -> bool {
        self.shared.link.lock().unwrap().as_ref().is_some_and(|l| l.send(&ToServer::Focus { pane }))
    }

    pub fn activity(&self) -> Vec<Activity> {
        self.shared.activity.lock().unwrap().iter().cloned().collect()
    }

    pub fn take_events(&self) -> Vec<Event> {
        std::mem::take(&mut *self.shared.events.lock().unwrap())
    }

    pub fn ask(&self) -> bool {
        self.shared.ask.load(Ordering::SeqCst)
    }

    pub fn set_ask(&self, ask: bool) {
        self.shared.ask.store(ask, Ordering::SeqCst);
    }

    /// Answer a pending approval
    pub fn approve(&self, id: u64, yes: bool) {
        if let Some(tx) = self.shared.approvals.lock().unwrap().remove(&id) {
            let _ = tx.send(yes);
        }
    }

    /// Kill a running command from the client side
    pub fn cancel(&self, id: u64) {
        self.approve(id, false);
        if let Some(c) = self.shared.running.lock().unwrap().get(&id) {
            c.store(true, Ordering::SeqCst);
        }
    }

    /// Typed on the client: goes into the pane being mirrored
    pub fn send_input(&self, text: &str) -> bool {
        self.send(text, false)
    }

    /// Pasted on the client
    pub fn send_paste(&self, text: &str) -> bool {
        self.send(text, true)
    }

    fn send(&self, text: &str, paste: bool) -> bool {
        let Some(pane) = self.screen_pane() else { return false };
        self.shared.link.lock().unwrap().as_ref().is_some_and(|l| l.send(&ToServer::Input { pane, text: text.to_string(), paste }))
    }

    pub fn executor(&self) -> &Arc<Executor> {
        &self.shared.executor
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        for c in self.shared.running.lock().unwrap().values() {
            c.store(true, Ordering::SeqCst);
        }
        self.shared.approvals.lock().unwrap().clear();
        if let Some(l) = self.shared.link.lock().unwrap().take() {
            l.close();
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

enum Fail {
    /// Network trouble: worth retrying when resuming
    Io(String),
    /// The server said no, or the server couldn't prove itself
    Refused { reason: String, retry: bool },
}

fn sleep_unless_stopped(shared: &Shared, d: Duration) {
    let until = Instant::now() + d;
    while Instant::now() < until && !shared.stop.load(Ordering::SeqCst) {
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn run(mut target: Target, shared: &Arc<Shared>) {
    while !shared.stop.load(Ordering::SeqCst) {
        match connect(&target, shared) {
            Ok((link, server, pairing)) => {
                if let Some(p) = pairing {
                    shared.events.lock().unwrap().push(Event::Paired(p.clone()));
                    target = Target::Resume(p);
                }
                shared.set_conn(Conn::Connected { server });
                match connected(link, shared) {
                    Some(reason) => {
                        shared.events.lock().unwrap().push(Event::Forget);
                        shared.set_conn(Conn::Stopped { reason });
                        return;
                    }
                    None if shared.stop.load(Ordering::SeqCst) => return,
                    None => shared.set_conn(Conn::Reconnecting { reason: vg_t("连接断开,正在重连…", "Connection lost, reconnecting…") }),
                }
                sleep_unless_stopped(shared, Duration::from_millis(500));
            }
            Err(Fail::Refused { reason, retry }) => {
                let resuming = matches!(target, Target::Resume(_));
                if resuming && retry {
                    shared.set_conn(Conn::Reconnecting { reason });
                    sleep_unless_stopped(shared, RETRY_EVERY * 5);
                    continue;
                }
                if resuming {
                    shared.events.lock().unwrap().push(Event::Forget);
                }
                shared.set_conn(Conn::Stopped { reason });
                return;
            }
            Err(Fail::Io(reason)) => {
                if matches!(target, Target::Pair { .. }) {
                    shared.set_conn(Conn::Stopped { reason });
                    return;
                }
                shared.set_conn(Conn::Reconnecting { reason });
                sleep_unless_stopped(shared, RETRY_EVERY);
            }
        }
    }
}

/// Plain bilingual helper so this crate doesn't depend on vg-core: Chinese / English picked by the client app via `set_english`
static ENGLISH: AtomicBool = AtomicBool::new(false);

pub fn set_english(en: bool) {
    ENGLISH.store(en, Ordering::Relaxed);
}

fn vg_t(zh: &str, en: &str) -> String {
    if ENGLISH.load(Ordering::Relaxed) { en.to_string() } else { zh.to_string() }
}

/// Server reasons come as "中文 / English"
fn pick(reason: &str) -> String {
    match reason.split_once(" / ") {
        Some((zh, en)) => vg_t(zh, en),
        None => reason.to_string(),
    }
}

type Connected = (Link<ToServer, ToClient>, String, Option<Pairing>);

fn connect(target: &Target, shared: &Shared) -> Result<Connected, Fail> {
    let (addr, expect) = match target {
        Target::Pair { addr, .. } => (*addr, Expect::Any),
        Target::Resume(p) => (p.addr, Expect::Pinned(p.fingerprint.clone())),
    };
    shared.set_conn(Conn::Connecting);
    let (config, seen) = client_config(expect).map_err(|e| Fail::Io(e.to_string()))?;
    let link: Link<ToServer, ToClient> = Link::connect(addr, config).map_err(|e| {
        if e.to_string().contains("certificate changed") {
            Fail::Refused {
                reason: vg_t(
                    "服务端证书变了:可能是 CompassOne 重装过,也可能有人冒充。请重新输入授权码配对",
                    "The server's certificate changed: CompassOne may have been reinstalled, or someone is impersonating it. Pair again with a new code",
                ),
                retry: false,
            }
        } else {
            Fail::Io(format!("{}: {e}", vg_t("连不上", "Can't connect")))
        }
    })?;
    let notify = shared.notify.clone();
    link.set_notify(move || notify());
    let fingerprint = seen.lock().unwrap().clone().unwrap_or_default();
    let info = shared.executor.info(&shared.version);
    let lost = || Fail::Io(vg_t("握手时连接断开", "Connection dropped during the handshake"));

    match target {
        Target::Pair { code, .. } => {
            let nonce_c = pair::new_nonce();
            link.send(&ToServer::Hello { version: VERSION, auth: Auth::Pair { nonce: nonce_c.clone() }, info });
            let nonce_s = match link.recv_timeout(HANDSHAKE_TIMEOUT) {
                Some(ToClient::Challenge { nonce }) => nonce,
                Some(ToClient::Reject { reason, retry }) => return Err(Fail::Refused { reason: pick(&reason), retry }),
                _ => return Err(lost()),
            };
            link.send(&ToServer::Proof { mac: pair::proof(code, Role::Client, &fingerprint, &nonce_c, &nonce_s) });
            match link.recv_timeout(HANDSHAKE_TIMEOUT) {
                Some(ToClient::Welcome { proof: Some(proof), token, server })
                    if pair::verify(code, Role::Server, &fingerprint, &nonce_c, &nonce_s, &proof) =>
                {
                    let pairing = Pairing { addr, token, fingerprint, server: server.clone(), version: VERSION };
                    Ok((link, server, Some(pairing)))
                }
                Some(ToClient::Welcome { .. }) => Err(Fail::Refused {
                    reason: vg_t("对方没能证明自己知道授权码,可能有人冒充 CompassOne,已断开", "The other side couldn't prove it knows the code; it may be impersonating CompassOne. Disconnected"),
                    retry: false,
                }),
                Some(ToClient::Reject { reason, retry }) => Err(Fail::Refused { reason: pick(&reason), retry }),
                _ => Err(lost()),
            }
        }
        Target::Resume(p) => {
            link.send(&ToServer::Hello { version: VERSION, auth: Auth::Resume { token: p.token.clone() }, info });
            match link.recv_timeout(HANDSHAKE_TIMEOUT) {
                Some(ToClient::Welcome { server, .. }) => Ok((link, server, None)),
                Some(ToClient::Reject { reason, retry }) => Err(Fail::Refused { reason: pick(&reason), retry }),
                _ => Err(lost()),
            }
        }
    }
}

/// Returns Some(reason) when the server revoked this device; None when the link just dropped
fn connected(link: Link<ToServer, ToClient>, shared: &Arc<Shared>) -> Option<String> {
    *shared.link.lock().unwrap() = Some(link.sender());
    if let Some(pane) = *shared.watch.lock().unwrap() {
        link.send(&ToServer::Watch { pane });
    }
    for (id, out) in std::mem::take(&mut *shared.unsent.lock().unwrap()) {
        if !link.send(&ToServer::Result { id, out: out.clone() }) {
            shared.unsent.lock().unwrap().push((id, out));
        }
    }
    let result = loop {
        if shared.stop.load(Ordering::SeqCst) {
            break None;
        }
        match link.recv_timeout(Duration::from_millis(200)) {
            Some(ToClient::Exec { id, req }) => start_request(id, req, shared),
            Some(ToClient::Cancel { id }) => {
                if let Some(tx) = shared.approvals.lock().unwrap().remove(&id) {
                    let _ = tx.send(false);
                }
                if let Some(c) = shared.running.lock().unwrap().get(&id) {
                    c.store(true, Ordering::SeqCst);
                }
            }
            Some(ToClient::Screen { pane, screen: s }) => {
                let mut screen = shared.screen.lock().unwrap();
                *screen = (screen.0 + 1, Some(pane), Some(s));
            }
            Some(ToClient::Panes { panes }) => {
                *shared.panes.lock().unwrap() = panes;
            }
            Some(ToClient::Unbound { reason }) => break Some(pick(&reason)),
            Some(_) => {}
            None if !link.is_alive() => break None,
            None => {}
        }
    };
    *shared.link.lock().unwrap() = None;
    result
}

fn start_request(id: u64, req: Request, shared: &Arc<Shared>) {
    let ask = shared.ask.load(Ordering::SeqCst);
    {
        let mut act = shared.activity.lock().unwrap();
        act.push_back(Activity {
            id,
            req: req.clone(),
            state: if ask { ActState::Asking } else { ActState::Running },
            output: None,
            started: Instant::now(),
            took: None,
        });
        while act.len() > ACTIVITY_KEEP {
            act.pop_front();
        }
    }
    (shared.notify)();
    let cancel = Arc::new(AtomicBool::new(false));
    shared.running.lock().unwrap().insert(id, cancel.clone());
    let shared = shared.clone();
    std::thread::spawn(move || {
        let approved = if ask {
            let (tx, rx) = mpsc::channel();
            shared.approvals.lock().unwrap().insert(id, tx);
            // A dropped sender (session closing / server cancelled) counts as no
            let yes = rx.recv().unwrap_or(false);
            if yes {
                shared.update(id, |a| a.state = ActState::Running);
            }
            yes
        } else {
            true
        };
        let before = shared.executor.cwd();
        let (out, state) = if approved {
            let out = shared.executor.run(&req, &cancel);
            let state = if out.is_error { ActState::Failed } else { ActState::Done };
            (out, state)
        } else {
            (Output::err("The user on the remote computer declined to run this request."), ActState::Declined)
        };
        shared.running.lock().unwrap().remove(&id);
        let text = out.text.clone();
        shared.update(id, |a| {
            a.state = state;
            a.output = Some(text);
            a.took = Some(a.started.elapsed());
        });
        shared.deliver(id, out);
        let after = shared.executor.cwd();
        if after != before {
            if let Some(l) = shared.link.lock().unwrap().as_ref() {
                l.send(&ToServer::Cwd { cwd: after.to_string_lossy().into_owned() });
            }
        }
    });
}
