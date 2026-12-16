//! Client side session: connect (pair or resume), run what the server asks, mirror the pane it watches, reconnect when
//! the link drops.
//!
//! Commands keep running while the link is down; their results are queued and sent after the reconnect, so the agent
//! still gets them if it is waiting.
//!
//! With an [`McpHost`], the tools of this computer's own MCP servers are announced to the server (again whenever they
//! change) and its tool calls run through the same approval as commands; results go back unchanged, in pieces, paced by
//! the server's acknowledgements.

use std::collections::{HashMap, HashSet, VecDeque};
use std::io::Read;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::exec::Executor;
use crate::files::{self, b64, FsError, Partial};
use crate::mcp_host::McpHost;
use crate::pair::{self, Role};
use crate::proto::{
    Auth, FilesResult, Output, PaneInfo, RelayServer, Request, Screen, ToClient, ToServer, MAX_TOOL_RESULT, TOOL_RESULT_CHUNK, TRANSFER_WINDOW, VERSION,
};
use serde_json::Value;
use crate::tls::{client_config, Expect};
use crate::wire::{Link, LinkSender};

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(15);
const RETRY_EVERY: Duration = Duration::from_secs(2);
const ACTIVITY_KEEP: usize = 200;
const TRANSFERS_KEEP: usize = 50;
/// The server stopped answering an upload for this long: give up
const STALL: Duration = Duration::from_secs(60);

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

/// What the server asked for: a built-in request, or a tool of one of this computer's MCP servers
#[derive(Debug, Clone, PartialEq)]
pub enum Work {
    Exec(Request),
    Tool {
        server: String,
        tool: String,
        args: Value,
        /// The tool says it only reads (`readOnlyHint`): shown, never used to skip the approval
        read_only: bool,
    },
}

impl Work {
    /// One line for the activity list: `$ ls`, `blender/get_scene_info {"limit":3}`
    pub fn summary(&self) -> String {
        match self {
            Work::Exec(r) => r.summary(),
            Work::Tool { server, tool, args, .. } => {
                let args = match args {
                    Value::Object(m) if m.is_empty() => String::new(),
                    Value::Null => String::new(),
                    other => {
                        let s = other.to_string();
                        let mut a: String = s.chars().take(120).collect();
                        if a.len() < s.len() {
                            a.push('…');
                        }
                        format!(" {a}")
                    }
                };
                format!("{server}/{tool}{args}")
            }
        }
    }

    /// Key for "allow this tool from now on": `server/tool`
    pub fn tool_key(&self) -> Option<String> {
        match self {
            Work::Tool { server, tool, .. } => Some(format!("{server}/{tool}")),
            Work::Exec(_) => None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Activity {
    pub id: u64,
    pub req: Work,
    pub state: ActState,
    pub output: Option<String>,
    pub started: Instant,
    pub took: Option<Duration>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransferState {
    /// Asked; waiting for the server
    Starting,
    Running,
    Done,
    Failed(String),
    Cancelled,
}

/// A file going between the server computer and this one
#[derive(Debug, Clone)]
pub struct Transfer {
    pub id: u64,
    /// true: from this computer to the server
    pub upload: bool,
    pub name: String,
    pub size: u64,
    /// Bytes done (downloads: written here; uploads: written on the server)
    pub done: u64,
    pub state: TransferState,
    /// Downloads: the folder, then the saved file once done; uploads: the local file
    pub local: PathBuf,
}

/// A download being written here
struct Down {
    dir: PathBuf,
    partial: Option<Partial>,
    size: u64,
}

/// An upload being sent from its own thread
#[derive(Default)]
struct Up {
    ready: AtomicBool,
    acked: AtomicU64,
    cancel: AtomicBool,
    /// The server's final word: the name it got, or why not
    result: Mutex<Option<Result<String, FsError>>>,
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
    /// Ids for file requests
    next_id: AtomicU64,
    /// Latest folder listing answer
    files: Mutex<Option<(u64, FilesResult)>>,
    transfers: Mutex<VecDeque<Transfer>>,
    downs: Mutex<HashMap<u64, Down>>,
    ups: Mutex<HashMap<u64, Arc<Up>>>,
    /// This computer's MCP servers, whose tools the agent may call
    host: Option<Arc<McpHost>>,
    /// `server/tool` keys the user allowed without asking again
    allowed_tools: Mutex<HashSet<String>>,
    /// Tool results finished while the link was down (JSON text), sent after the reconnect
    unsent_tools: Mutex<Vec<(u64, Arc<String>)>>,
    /// Tool results being sent: bytes the server acknowledged
    tool_acks: Mutex<HashMap<u64, Arc<AtomicU64>>>,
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

    fn transfer(&self, id: u64, f: impl FnOnce(&mut Transfer)) {
        if let Some(t) = self.transfers.lock().unwrap().iter_mut().find(|t| t.id == id) {
            f(t);
        }
        (self.notify)();
    }

    fn fail(&self, id: u64, why: String) {
        self.transfer(id, |t| {
            if matches!(t.state, TransferState::Starting | TransferState::Running) {
                t.state = TransferState::Failed(why);
            }
        });
    }

    fn send(&self, msg: &ToServer) -> bool {
        self.link.lock().unwrap().as_ref().is_some_and(|l| l.send(msg))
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
        Session::start_with_host(target, executor, None, version, ask, notify)
    }

    /// Like [`Session::start`], also offering the tools of `host`'s MCP servers to the server's agents
    pub fn start_with_host(
        target: Target,
        executor: Arc<Executor>,
        host: Option<Arc<McpHost>>,
        version: &str,
        ask: bool,
        notify: impl Fn() + Send + Sync + 'static,
    ) -> Session {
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
            next_id: AtomicU64::new(1),
            files: Mutex::new(None),
            transfers: Mutex::new(VecDeque::new()),
            downs: Mutex::new(HashMap::new()),
            ups: Mutex::new(HashMap::new()),
            host,
            allowed_tools: Mutex::new(HashSet::new()),
            unsent_tools: Mutex::new(Vec::new()),
            tool_acks: Mutex::new(HashMap::new()),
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

    /// Tools (`server/tool`) that run without asking even in ask mode
    pub fn allowed_tools(&self) -> Vec<String> {
        let mut v: Vec<String> = self.shared.allowed_tools.lock().unwrap().iter().cloned().collect();
        v.sort();
        v
    }

    pub fn set_allowed_tools(&self, keys: impl IntoIterator<Item = String>) {
        *self.shared.allowed_tools.lock().unwrap() = keys.into_iter().collect();
    }

    /// "Allow this tool and stop asking": approves every waiting call of the same tool too
    pub fn allow_tool(&self, key: &str) {
        self.shared.allowed_tools.lock().unwrap().insert(key.to_string());
        let waiting: Vec<u64> =
            self.activity().iter().filter(|a| a.state == ActState::Asking && a.req.tool_key().as_deref() == Some(key)).map(|a| a.id).collect();
        for id in waiting {
            self.approve(id, true);
        }
    }

    pub fn host(&self) -> Option<&Arc<McpHost>> {
        self.shared.host.as_ref()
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

    /// Ask for a folder listing of the server computer (relative to `pane`'s working directory); the answer shows up in
    /// [`Session::files`] under the returned id. None when not connected
    pub fn list_files(&self, pane: u64, path: &str, hidden: bool) -> Option<u64> {
        let id = self.shared.next_id.fetch_add(1, Ordering::Relaxed);
        self.shared.send(&ToServer::FilesList { id, pane, path: path.to_string(), hidden }).then_some(id)
    }

    /// The latest listing answer: (request id, result)
    pub fn files(&self) -> Option<(u64, FilesResult)> {
        self.shared.files.lock().unwrap().clone()
    }

    fn add_transfer(&self, t: Transfer) {
        let mut list = self.shared.transfers.lock().unwrap();
        list.push_back(t);
        while list.len() > TRANSFERS_KEEP {
            let Some(i) = list.iter().position(|t| !matches!(t.state, TransferState::Starting | TransferState::Running)) else { break };
            list.remove(i);
        }
    }

    /// Download `path` (relative to `pane`'s working directory) into `dir` on this computer; never replaces a file
    /// there (`name (1).ext`). Progress in [`Session::transfers`]
    pub fn download(&self, pane: u64, path: &str, dir: &Path) -> u64 {
        let id = self.shared.next_id.fetch_add(1, Ordering::Relaxed);
        let name = path.rsplit('/').next().unwrap_or(path).to_string();
        self.add_transfer(Transfer { id, upload: false, name, size: 0, done: 0, state: TransferState::Starting, local: dir.to_path_buf() });
        self.shared.downs.lock().unwrap().insert(id, Down { dir: dir.to_path_buf(), partial: None, size: 0 });
        if !self.shared.send(&ToServer::Download { id, pane, path: path.to_string() }) {
            self.shared.downs.lock().unwrap().remove(&id);
            self.shared.fail(id, vg_t("没有连接", "Not connected"));
        }
        (self.shared.notify)();
        id
    }

    /// Upload the local file `local` into the folder `dir` (relative to `pane`'s working directory) on the server
    pub fn upload(&self, pane: u64, dir: &str, local: &Path) -> u64 {
        let id = self.shared.next_id.fetch_add(1, Ordering::Relaxed);
        let name = local.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        self.add_transfer(Transfer { id, upload: true, name, size: 0, done: 0, state: TransferState::Starting, local: local.to_path_buf() });
        let up = Arc::new(Up::default());
        self.shared.ups.lock().unwrap().insert(id, up.clone());
        let (shared, dir, local) = (self.shared.clone(), dir.to_string(), local.to_path_buf());
        std::thread::spawn(move || {
            let result = run_upload(&shared, id, pane, &dir, &local, &up);
            shared.ups.lock().unwrap().remove(&id);
            match result {
                Ok(name) => shared.transfer(id, |t| {
                    t.state = TransferState::Done;
                    t.done = t.size;
                    t.name = name;
                }),
                Err(None) => shared.transfer(id, |t| t.state = TransferState::Cancelled),
                Err(Some(why)) => shared.fail(id, why),
            }
        });
        (self.shared.notify)();
        id
    }

    /// Stop a download (the partial file is removed) or an upload (nothing is left on the server)
    pub fn cancel_transfer(&self, id: u64) {
        if self.shared.downs.lock().unwrap().remove(&id).is_some() {
            self.shared.send(&ToServer::TransferCancel { id });
            self.shared.transfer(id, |t| t.state = TransferState::Cancelled);
        }
        if let Some(up) = self.shared.ups.lock().unwrap().get(&id) {
            up.cancel.store(true, Ordering::SeqCst);
        }
    }

    /// Recent transfers, oldest first
    pub fn transfers(&self) -> Vec<Transfer> {
        self.shared.transfers.lock().unwrap().iter().cloned().collect()
    }

    /// Forget finished / failed / cancelled transfers
    pub fn clear_transfers(&self) {
        self.shared.transfers.lock().unwrap().retain(|t| matches!(t.state, TransferState::Starting | TransferState::Running));
        (self.shared.notify)();
    }
}

fn fs_text(e: &FsError) -> String {
    let (zh, en) = e.text();
    if ENGLISH.load(Ordering::Relaxed) { en } else { zh }
}

/// Upload thread: announce, wait for the server, send chunks within the window, finish. Ok(name it got);
/// Err(None) = cancelled here; Err(Some(why)) = failed
fn run_upload(shared: &Shared, id: u64, pane: u64, dir: &str, local: &Path, up: &Up) -> Result<String, Option<String>> {
    let mut file = std::fs::File::open(local).map_err(|e| Some(e.to_string()))?;
    let meta = file.metadata().map_err(|e| Some(e.to_string()))?;
    if !meta.is_file() {
        return Err(Some(vg_t("只能上传文件(不能上传文件夹)", "Only files can be uploaded (not folders)")));
    }
    let size = meta.len();
    let name = local.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    shared.transfer(id, |t| t.size = size);
    let Some(link) = shared.link.lock().unwrap().clone() else { return Err(Some(vg_t("没有连接", "Not connected"))) };
    let lost = || Some(vg_t("连接断开", "Connection lost"));
    if !link.send(&ToServer::Upload { id, pane, dir: dir.to_string(), name, size }) {
        return Err(lost());
    }
    // Waits until `ready` holds, the server answered, or it's time to give up (cancel wins). Ok = go on
    let wait = |ready: &dyn Fn() -> bool| -> Result<(), Option<String>> {
        let since = Instant::now();
        loop {
            if let Some(r) = up.result.lock().unwrap().clone() {
                return match r {
                    Ok(_) => Ok(()),
                    Err(e) => Err(Some(fs_text(&e))),
                };
            }
            if up.cancel.load(Ordering::SeqCst) || shared.stop.load(Ordering::SeqCst) {
                link.send(&ToServer::TransferCancel { id });
                return Err(None);
            }
            if ready() {
                return Ok(());
            }
            if !link.is_alive() {
                return Err(lost());
            }
            if since.elapsed() > STALL {
                link.send(&ToServer::TransferCancel { id });
                return Err(Some(vg_t("服务端没有响应", "The server stopped responding")));
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    };
    wait(&|| up.ready.load(Ordering::SeqCst))?;
    shared.transfer(id, |t| t.state = TransferState::Running);
    let mut buf = vec![0u8; files::CHUNK];
    let mut sent = 0u64;
    loop {
        wait(&|| sent.saturating_sub(up.acked.load(Ordering::SeqCst)) < TRANSFER_WINDOW)?;
        let n = file.read(&mut buf).map_err(|e| Some(e.to_string()))?;
        if n == 0 {
            break;
        }
        if sent + n as u64 > size || !link.send(&ToServer::UploadChunk { id, data: b64::encode(&buf[..n]) }) {
            link.send(&ToServer::TransferCancel { id });
            return Err(if sent + n as u64 > size { Some(vg_t("文件在上传时变了", "The file changed while uploading")) } else { lost() });
        }
        sent += n as u64;
    }
    if sent != size {
        link.send(&ToServer::TransferCancel { id });
        return Err(Some(vg_t("文件在上传时变了", "The file changed while uploading")));
    }
    link.send(&ToServer::UploadEnd { id });
    wait(&|| false)?;
    match up.result.lock().unwrap().clone() {
        Some(Ok(name)) => Ok(name),
        Some(Err(e)) => Err(Some(fs_text(&e))),
        None => Err(lost()),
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
    // The tool catalog: announced now (even empty) and again whenever it changes
    let mut announced: Option<(u64, Vec<RelayServer>)> = None;
    let mut announce = |link: &Link<ToServer, ToClient>| {
        let gen = shared.host.as_ref().map(|h| h.generation()).unwrap_or(0);
        if announced.as_ref().is_some_and(|(g, _)| *g == gen) {
            return;
        }
        let servers = shared.host.as_ref().map(|h| h.catalog()).unwrap_or_default();
        if announced.as_ref().is_none_or(|(_, s)| *s != servers) {
            link.send(&ToServer::Tools { servers: servers.clone() });
        }
        announced = Some((gen, servers));
    };
    announce(&link);
    for (id, text) in std::mem::take(&mut *shared.unsent_tools.lock().unwrap()) {
        let shared = shared.clone();
        std::thread::spawn(move || send_tool_result(&shared, id, text));
    }
    let result = loop {
        if shared.stop.load(Ordering::SeqCst) {
            break None;
        }
        announce(&link);
        match link.recv_timeout(Duration::from_millis(200)) {
            Some(ToClient::Exec { id, req }) => start_request(id, Work::Exec(req), shared),
            Some(ToClient::ToolCall { id, server, tool, args }) => {
                let read_only = shared.host.as_ref().and_then(|h| h.tool(&server, &tool)).is_some_and(|t| t.read_only());
                start_request(id, Work::Tool { server, tool, args, read_only }, shared);
            }
            Some(ToClient::ToolResultAck { id, upto }) => {
                if let Some(a) = shared.tool_acks.lock().unwrap().get(&id) {
                    a.fetch_max(upto, Ordering::SeqCst);
                }
            }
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
            Some(ToClient::Files { id, result }) => {
                *shared.files.lock().unwrap() = Some((id, result));
                (shared.notify)();
            }
            Some(ToClient::DownloadStart { id, name, size }) => download_start(shared, id, name, size),
            Some(ToClient::DownloadChunk { id, data }) => download_chunk(shared, id, &data),
            Some(ToClient::DownloadEnd { id }) => download_end(shared, id),
            Some(ToClient::UploadReady { id }) => {
                if let Some(up) = shared.ups.lock().unwrap().get(&id) {
                    up.ready.store(true, Ordering::SeqCst);
                }
            }
            Some(ToClient::UploadAck { id, upto }) => {
                if let Some(up) = shared.ups.lock().unwrap().get(&id) {
                    up.acked.fetch_max(upto, Ordering::SeqCst);
                }
                shared.transfer(id, |t| t.done = upto);
            }
            Some(ToClient::UploadDone { id, name }) => {
                if let Some(up) = shared.ups.lock().unwrap().get(&id) {
                    *up.result.lock().unwrap() = Some(Ok(name));
                }
            }
            Some(ToClient::TransferError { id, error }) => {
                if shared.downs.lock().unwrap().remove(&id).is_some() {
                    shared.fail(id, fs_text(&error));
                }
                if let Some(up) = shared.ups.lock().unwrap().get(&id) {
                    *up.result.lock().unwrap() = Some(Err(error));
                }
            }
            Some(_) => {}
            None if !link.is_alive() => break None,
            None => {}
        }
    };
    *shared.link.lock().unwrap() = None;
    // Downloads in flight can't continue on a new link: drop their partial files
    let gone: Vec<u64> = shared.downs.lock().unwrap().drain().map(|(id, _)| id).collect();
    for id in gone {
        shared.fail(id, vg_t("连接断开", "Connection lost"));
    }
    result
}

fn download_start(shared: &Shared, id: u64, name: String, size: u64) {
    let mut downs = shared.downs.lock().unwrap();
    let Some(d) = downs.get_mut(&id) else { return };
    // The name comes from the server: only ever a plain file name inside the chosen folder
    let name = if files::check_name(&name).is_ok() { name } else { "download".to_string() };
    match Partial::create(&d.dir, &name) {
        Ok(p) => {
            d.partial = Some(p);
            d.size = size;
            drop(downs);
            shared.transfer(id, |t| {
                t.name = name;
                t.size = size;
                t.state = TransferState::Running;
            });
        }
        Err(e) => {
            downs.remove(&id);
            drop(downs);
            shared.send(&ToServer::TransferCancel { id });
            shared.fail(id, e.to_string());
        }
    }
}

fn download_chunk(shared: &Shared, id: u64, data: &str) {
    let mut downs = shared.downs.lock().unwrap();
    let Some(d) = downs.get_mut(&id) else { return };
    let written = match (b64::decode(data), d.partial.as_mut()) {
        (Some(bytes), Some(p)) if p.written + bytes.len() as u64 <= d.size => p.write(&bytes).map(|()| p.written).map_err(|e| e.to_string()),
        _ => Err(vg_t("收到的数据不对", "Received bad data")),
    };
    match written {
        Ok(upto) => {
            drop(downs);
            shared.send(&ToServer::DownloadAck { id, upto });
            shared.transfer(id, |t| t.done = upto);
        }
        Err(why) => {
            downs.remove(&id);
            drop(downs);
            shared.send(&ToServer::TransferCancel { id });
            shared.fail(id, why);
        }
    }
}

fn download_end(shared: &Shared, id: u64) {
    let Some(d) = shared.downs.lock().unwrap().remove(&id) else { return };
    let done = match d.partial {
        Some(p) if p.written == d.size => p.commit().map_err(|e| e.to_string()),
        _ => Err(vg_t("传输不完整", "Transfer incomplete")),
    };
    match done {
        Ok(path) => shared.transfer(id, |t| {
            t.state = TransferState::Done;
            t.done = t.size;
            t.name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            t.local = path;
        }),
        Err(why) => shared.fail(id, why),
    }
}

/// Send a tool result in pieces, at most [`TRANSFER_WINDOW`] bytes ahead of the server's acknowledgements, so other
/// traffic keeps flowing; kept for after the reconnect when the link drops
fn send_tool_result(shared: &Shared, id: u64, text: Arc<String>) {
    let acked = Arc::new(AtomicU64::new(0));
    shared.tool_acks.lock().unwrap().insert(id, acked.clone());
    let keep = |shared: &Shared| {
        shared.tool_acks.lock().unwrap().remove(&id);
        if !shared.stop.load(Ordering::SeqCst) {
            shared.unsent_tools.lock().unwrap().push((id, text.clone()));
        }
    };
    let Some(link) = shared.link.lock().unwrap().clone() else { return keep(shared) };
    let mut off = 0usize;
    loop {
        let since = Instant::now();
        while (off as u64).saturating_sub(acked.load(Ordering::SeqCst)) >= TRANSFER_WINDOW {
            if !link.is_alive() || shared.stop.load(Ordering::SeqCst) || since.elapsed() > STALL {
                return keep(shared);
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        let mut end = (off + TOOL_RESULT_CHUNK).min(text.len());
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        let last = end == text.len();
        if !link.send(&ToServer::ToolResult { id, offset: off as u64, data: text[off..end].to_string(), last }) {
            return keep(shared);
        }
        off = end;
        if last {
            break;
        }
    }
    shared.tool_acks.lock().unwrap().remove(&id);
}

/// Run a tool call on this computer's MCP host; the result JSON as the server will get it, and the activity line
fn run_tool(shared: &Shared, server: &str, tool: &str, args: &Value, cancel: &AtomicBool) -> (String, Output) {
    use crate::mcp_host::{error_result, result_summary};
    let result = match shared.host.as_ref() {
        None => Err("This CompassOne Client runs no MCP servers.".to_string()),
        Some(h) => h.call(server, tool, args.clone(), cancel),
    };
    let (value, failed) = match result {
        Ok(v) => {
            let failed = v.get("isError").and_then(Value::as_bool).unwrap_or(false);
            (v, failed)
        }
        Err(e) => (error_result(&e), true),
    };
    let mut json = serde_json::to_string(&value).unwrap_or_default();
    if json.len() > MAX_TOOL_RESULT {
        let mb = |n: usize| n as f64 / 1024.0 / 1024.0;
        let msg = format!(
            "The result of {server}/{tool} is too large to send ({:.1} MB; the limit is {:.0} MB). Ask for a smaller result (e.g. a smaller image or fewer items).",
            mb(json.len()),
            mb(MAX_TOOL_RESULT)
        );
        json = error_result(&msg).to_string();
        return (json, Output::err(msg));
    }
    let summary = result_summary(&value, 4000);
    (json, Output { text: summary, is_error: failed })
}

fn start_request(id: u64, req: Work, shared: &Arc<Shared>) {
    let allowed = req.tool_key().is_some_and(|k| shared.allowed_tools.lock().unwrap().contains(&k));
    let ask = shared.ask.load(Ordering::SeqCst) && !allowed;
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
        let declined = Output::err("The user on the remote computer declined to run this request.");
        let (out, tool_json) = match (&req, approved) {
            (Work::Exec(r), true) => (shared.executor.run(r, &cancel), None),
            (Work::Tool { server, tool, args, .. }, true) => {
                let (json, out) = run_tool(&shared, server, tool, args, &cancel);
                (out, Some(json))
            }
            (Work::Exec(_), false) => (declined, None),
            (Work::Tool { .. }, false) => (declined.clone(), Some(crate::mcp_host::error_result(&declined.text).to_string())),
        };
        let state = match (approved, out.is_error) {
            (false, _) => ActState::Declined,
            (true, true) => ActState::Failed,
            (true, false) => ActState::Done,
        };
        shared.running.lock().unwrap().remove(&id);
        let text = out.text.clone();
        shared.update(id, |a| {
            a.state = state;
            a.output = Some(text);
            a.took = Some(a.started.elapsed());
        });
        match tool_json {
            Some(json) => send_tool_result(&shared, id, Arc::new(json)),
            None => shared.deliver(id, out),
        }
        let after = shared.executor.cwd();
        if after != before {
            if let Some(l) = shared.link.lock().unwrap().as_ref() {
                l.send(&ToServer::Cwd { cwd: after.to_string_lossy().into_owned() });
            }
        }
    });
}
