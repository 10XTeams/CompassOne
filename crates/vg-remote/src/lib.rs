//! Remote: one HTTPS listener on the LAN for both front ends, the web page (any browser) and CompassOne Client.
//!
//! ```text
//! browser ──HTTPS (no ALPN / http/1.1)──> HTTP handler ──[`Panes`]──> panes   (long polling, token header per device)
//! client  ──TLS, ALPN "compassone-link"──> vg_link Hub ──[`Panes`]──> panes   (frames: pane list, screens, input, agent requests)
//! ```
//!
//! Both front ends go through the same [`Panes`] and get the same data: the pane list ([`PaneInfo`]) and the colored
//! screen ([`Screen`]); keys from the page use the same key table as the client ([`vg_link::keys`]).
//!
//! Uses only std threads and blocking IO; no async runtime. The web page long-polls `/api/state`: it passes the
//! `version` it has, and the request returns as soon as the pane list or the screen differs, or with 204 after
//! [`LONG_POLL`]. Connections are kept alive, so polling and typing don't pay a TLS handshake per request.
//! Reading state and writing input both happen directly on the connection thread, without waiting for the App to
//! repaint: works even when the Mac is locked or the window is minimized.
//!
//! Files: `/api/files` lists a folder of the selected pane's working directory, `/api/files/upload` streams a request
//! body into it, and downloads stream from disk through `/api/files/download` (see [`vg_link::files`] for the path rules).
//! A plain link can't carry the token header, so the page first asks `/api/files/ticket` (with the header) for a
//! single-use ticket valid for [`TICKET_TTL`], and the browser downloads `/api/files/download?ticket=…` natively.
//!
//! Security constraints: every device pairs with the app-wide 8-character code (`vg_link::devices`) and gets its own
//! token, revocable one by one; no third-party servers. Listens only on the address the caller picked, never on 0.0.0.0.
//! TLS uses a self-signed certificate (see [`tls`]): stops passive sniffing, but on the web page not an active
//! man-in-the-middle; the UI must say so. Plain HTTP on the same port only gets a 301 redirect to https.

mod http;
mod net;
pub mod tls;

use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use vg_core::i18n::t;
use vg_link::devices::{Devices, Kind, PairError};
use vg_link::files::{self, Access, ErrorCode, FsError};
use vg_link::server::HubHandle;

pub use net::lan_addresses;
/// HTTPS configuration (see [`tls::Identity::server_config`])
pub use rustls::ServerConfig as TlsConfig;

/// Default port (web page and clients). Avoids 5000 / 7000 (taken by the macOS AirPlay receiver)
pub const DEFAULT_PORT: u16 = vg_link::DEFAULT_PORT;

pub use vg_link::proto::{PaneInfo, PaneStatus, Screen};
pub use vg_link::server::Panes;

/// One input event from the page's keyboard handling. JSON: `{"text":"ls"}`, `{"paste":"…"}`,
/// `{"key":"ArrowUp","shift":false,"alt":false,"ctrl":false,"meta":false}`
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(untagged)]
pub enum Input {
    /// Typed characters (IME commits included), written as is
    Text { text: String },
    /// Pasted text: bracketed when the program in the pane asked for it
    Paste { paste: String },
    /// A key (DOM name) with modifiers, turned into bytes by the shared key table
    Key(vg_link::keys::WebKey),
}

/// Commands sent from the web page
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum Command {
    /// The text box: type the text into the pane (several lines as a paste); if `enter` is true, press Enter afterwards
    Text { pane: u64, text: String, enter: bool },
    /// Keyboard input typed straight into the screen, or a key from the key bar, in order
    Input { pane: u64, events: Vec<Input> },
    /// Switch to this pane on the Mac
    Focus { pane: u64 },
}

/// Press Return a moment after writing the text: claude treats a Return right after a big chunk of input as a newline inside a paste
const ENTER_DELAY: Duration = Duration::from_millis(120);
/// Most input events in one request (keys pile up only while the previous request is in flight)
const MAX_EVENTS: usize = 512;

impl Command {
    /// Run the command against the panes; false if the pane does not exist
    pub fn run(self, panes: &dyn Panes) -> bool {
        match self {
            Command::Text { pane, text, enter } => {
                if !text.is_empty() {
                    // Multi-line text is handled as a paste so the shell doesn't execute each line on the spot
                    if !panes.write(pane, &text, text.contains('\n')) {
                        return false;
                    }
                    if enter {
                        std::thread::sleep(ENTER_DELAY);
                    }
                }
                !enter || panes.write(pane, "\r", false)
            }
            Command::Input { pane, events } => {
                // Application cursor mode decides what arrows send: read it once, and only when a key needs it
                let app_cursor = match events.iter().any(|e| matches!(e, Input::Key(_))) {
                    true => match panes.screen(pane) {
                        Some(s) => s.app_cursor,
                        None => return false,
                    },
                    false => false,
                };
                // Consecutive typing and keys go out as one write; pastes on their own
                let mut typed = String::new();
                for e in events.into_iter().take(MAX_EVENTS) {
                    match e {
                        Input::Text { text } => typed.push_str(&text),
                        Input::Key(k) => {
                            if let Some(bytes) = k.bytes(app_cursor) {
                                typed.push_str(&String::from_utf8_lossy(&bytes));
                            }
                        }
                        Input::Paste { paste } => {
                            if !typed.is_empty() && !panes.write(pane, &std::mem::take(&mut typed), false) {
                                return false;
                            }
                            if !paste.is_empty() && !panes.write(pane, &paste, true) {
                                return false;
                            }
                        }
                    }
                }
                typed.is_empty() || panes.write(pane, &typed, false)
            }
            Command::Focus { pane } => panes.focus(pane),
        }
    }
}

/// What `/api/state` returns: the pane list and the screen of one pane, same data the client gets over the link
#[derive(Debug, Clone, Default, Serialize)]
pub struct State {
    pub panes: Vec<PaneInfo>,
    /// The pane `screen` belongs to: the one asked for, else the one focused on the Mac
    pub pane: Option<u64>,
    pub screen: Option<Screen>,
}

impl State {
    pub fn read(panes: &dyn Panes, asked: Option<u64>) -> State {
        let list = panes.list();
        let pane = asked
            .filter(|p| list.iter().any(|x| x.id == *p))
            .or_else(|| list.iter().find(|p| p.active).map(|p| p.id))
            .or_else(|| list.first().map(|p| p.id));
        let screen = pane.and_then(|p| panes.screen(p));
        State { panes: list, pane, screen }
    }

    /// JSON with a `version` field in front: a hash of everything else, so the page can ask "anything newer than this?"
    pub fn to_json(&self) -> (String, Vec<u8>) {
        use std::hash::{Hash, Hasher};
        let json = serde_json::to_vec(self).unwrap_or_else(|_| b"{}".to_vec());
        let mut h = std::collections::hash_map::DefaultHasher::new();
        json.hash(&mut h);
        let version = format!("{:016x}", h.finish());
        let mut out = format!(r#"{{"version":"{version}""#).into_bytes();
        if json.len() > 2 {
            out.push(b',');
        }
        out.extend_from_slice(&json[1..]);
        (version, out)
    }
}

/// How long `/api/state?since=…` waits for a change before answering 204
pub const LONG_POLL: Duration = if cfg!(test) { Duration::from_secs(2) } else { Duration::from_secs(20) };
/// How often a waiting long poll looks for changes (the client mirror is pushed every 60 ms)
const POLL_EVERY: Duration = Duration::from_millis(80);

/// Devices that polled within this window count as "connected"
const WEB_TTL: Duration = Duration::from_secs(6);

struct Shared {
    /// Server has stopped (feature turned off, address changed): reject any requests still in flight
    closed: AtomicBool,
    devices: Arc<Devices>,
    panes: Arc<dyn Panes>,
    hub: Option<HubHandle>,
    /// Web device id → (last request, from where)
    seen: Mutex<HashMap<String, (Instant, IpAddr)>>,
    /// Download tickets → what they open
    tickets: Mutex<HashMap<String, Ticket>>,
}

/// A single-use permission to download one file, so a plain link (which can't send the token header) can start a
/// native browser download. The file is resolved again, under the device guard, when the ticket is used
struct Ticket {
    device: String,
    pane: u64,
    path: String,
    until: Instant,
}

/// How long a download ticket can be used
pub const TICKET_TTL: Duration = Duration::from_secs(60);
/// Most tickets outstanding (old ones are dropped)
const MAX_TICKETS: usize = 64;
/// Read / write timeout while a file streams: a slow phone on Wi-Fi may stall a while, longer than between requests
const TRANSFER_TIMEOUT: Duration = Duration::from_secs(30);

/// The running listener; on drop it stops listening and waits for in-flight commands to finish (all later requests are
/// rejected). Client links already served keep running until the [`vg_link::server::Hub`] is dropped too
pub struct Server {
    shared: Arc<Shared>,
    addr: SocketAddr,
    thread: Option<JoinHandle<()>>,
}

impl Server {
    /// Start listening on `ip:port` (when `port` is 0 the OS picks one). `tls` must come from
    /// [`tls::Identity::server_config`] (ALPN). `hub`: where client connections go (None = web page only).
    /// `ip` is the address in the QR code: devices on other interfaces (VPN, VM bridges) can't connect
    pub fn start(
        ip: Ipv4Addr,
        port: u16,
        tls: Arc<rustls::ServerConfig>,
        devices: Arc<Devices>,
        panes: Arc<dyn Panes>,
        hub: Option<HubHandle>,
    ) -> io::Result<Server> {
        if ip.is_unspecified() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "0.0.0.0"));
        }
        let listener = TcpListener::bind(SocketAddr::from((ip, port)))?;
        let addr = listener.local_addr()?;
        // Polled accept: stopping never depends on a wake-up connection (the address may be gone after a network change)
        listener.set_nonblocking(true)?;
        let shared = Arc::new(Shared {
            closed: AtomicBool::new(false),
            devices,
            panes,
            hub,
            seen: Mutex::new(HashMap::new()),
            tickets: Mutex::new(HashMap::new()),
        });
        let thread = {
            let shared = shared.clone();
            std::thread::Builder::new().name("vg-remote".into()).spawn(move || accept_loop(listener, shared, tls))?
        };
        Ok(Server { shared, addr, thread: Some(thread) })
    }

    pub fn port(&self) -> u16 {
        self.addr.port()
    }

    /// The address being listened on
    pub fn ip(&self) -> IpAddr {
        self.addr.ip()
    }

    /// Web devices that polled recently: (device id, address)
    pub fn web_seen(&self) -> Vec<(String, IpAddr)> {
        let mut seen = self.shared.seen.lock().unwrap();
        seen.retain(|_, (at, _)| at.elapsed() < WEB_TTL);
        let mut list: Vec<(String, IpAddr)> = seen.iter().map(|(id, (_, ip))| (id.clone(), *ip)).collect();
        list.sort();
        list
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.shared.closed.store(true, Ordering::SeqCst);
        // Wait for requests that are reading/writing panes to finish; after that every request sees `closed`
        self.shared.devices.wait_idle();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Address without the code: typed into a browser by hand, then the pairing code is entered
pub fn base_url(ip: Ipv4Addr, port: u16) -> String {
    format!("https://{ip}:{port}/")
}

/// Address the phone opens by scanning. The code goes after `#`: the browser never sends it to the server, and the page
/// wipes it from the address bar as soon as it reads it
pub fn pairing_url(ip: Ipv4Addr, port: u16, code: &str) -> String {
    format!("https://{ip}:{port}/#c={code}")
}

/// QR code: side length (in modules) and dark cells flattened row by row; None when the content is too long to encode
pub fn qr_matrix(text: &str) -> Option<(usize, Vec<bool>)> {
    let code = qrcode::QrCode::with_error_correction_level(text.as_bytes(), qrcode::EcLevel::M).ok()?;
    let width = code.width();
    let cells = code.to_colors().into_iter().map(|c| c == qrcode::Color::Dark).collect();
    Some((width, cells))
}

/// Cap on concurrent connections (web requests and client links together): a page has one or two requests in flight
/// and a client holds one link; extra ones are dropped, so nobody on the LAN can exhaust threads with idle connections
const MAX_CONNECTIONS: usize = 32;
/// How often the accept loop checks whether the server stopped
const ACCEPT_POLL: Duration = Duration::from_millis(50);
/// TLS handshake / request read timeout; also how long an idle kept-alive connection stays open
const IO_TIMEOUT: Duration = Duration::from_secs(10);

fn accept_loop(listener: TcpListener, shared: Arc<Shared>, tls: Arc<rustls::ServerConfig>) {
    let active = Arc::new(AtomicUsize::new(0));
    while !shared.closed.load(Ordering::SeqCst) {
        let stream = match listener.accept() {
            // Accepted sockets may inherit non-blocking mode (BSD): connection threads use blocking IO with timeouts
            Ok((s, _)) if s.set_nonblocking(false).is_ok() => s,
            Ok(_) => continue,
            Err(e) => {
                if e.kind() != io::ErrorKind::WouldBlock {
                    log::debug!("remote accept: {e}");
                }
                std::thread::sleep(ACCEPT_POLL);
                continue;
            }
        };
        if active.fetch_add(1, Ordering::AcqRel) >= MAX_CONNECTIONS {
            active.fetch_sub(1, Ordering::AcqRel);
            continue; // stream is dropped here, closing the connection
        }
        // The slot is returned whether the thread finishes or never starts (closure dropped)
        let slot = Slot(active.clone());
        let (shared, tls) = (shared.clone(), tls.clone());
        let _ = std::thread::Builder::new().name("vg-remote-conn".into()).spawn(move || {
            let _slot = slot;
            if let Err(e) = handle(stream, &shared, tls) {
                log::debug!("remote: {e}");
            }
        });
    }
}

/// Holds a connection slot; returns it on drop
struct Slot(Arc<AtomicUsize>);

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

/// TCP keepalive on every accepted connection: after [`KEEPALIVE_IDLE`] without traffic the kernel probes the peer every
/// [`KEEPALIVE_EVERY`], and gives up after [`KEEPALIVE_PROBES`] unanswered probes.
///
/// Why: a connection whose only traffic is the peer sending (an upload body) never learns that the peer went away when
/// its FIN / RST doesn't arrive: a phone leaving Wi-Fi sends nothing, and macOS may drop the single RST a closing peer
/// sends (seen on loopback: the RST of a browser-like client closing with unread TLS tickets was discarded, the upload
/// thread then sat in `recv` until the 30 s transfer timeout, holding the partial file and a connection slot). A probe
/// gets a fresh RST from a peer whose socket is gone, or no answer from a vanished one, so the read fails within seconds
const KEEPALIVE_IDLE: Duration = Duration::from_secs(3);
const KEEPALIVE_EVERY: Duration = Duration::from_secs(2);
const KEEPALIVE_PROBES: u32 = 3;

#[cfg(unix)]
fn keepalive(sock: &TcpStream) -> io::Result<()> {
    use std::os::unix::io::AsRawFd;
    let fd = sock.as_raw_fd();
    let set = |level: libc::c_int, name: libc::c_int, value: libc::c_int| -> io::Result<()> {
        let r = unsafe {
            libc::setsockopt(fd, level, name, &value as *const libc::c_int as *const libc::c_void, std::mem::size_of::<libc::c_int>() as libc::socklen_t)
        };
        if r == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
    };
    set(libc::SOL_SOCKET, libc::SO_KEEPALIVE, 1)?;
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    set(libc::IPPROTO_TCP, libc::TCP_KEEPALIVE, KEEPALIVE_IDLE.as_secs() as libc::c_int)?;
    #[cfg(not(any(target_os = "macos", target_os = "ios")))]
    set(libc::IPPROTO_TCP, libc::TCP_KEEPIDLE, KEEPALIVE_IDLE.as_secs() as libc::c_int)?;
    set(libc::IPPROTO_TCP, libc::TCP_KEEPINTVL, KEEPALIVE_EVERY.as_secs() as libc::c_int)?;
    set(libc::IPPROTO_TCP, libc::TCP_KEEPCNT, KEEPALIVE_PROBES as libc::c_int)
}

/// Windows: std has no keepalive setter and this crate doesn't pull in the Windows API; the read / write timeouts
/// still bound how long a vanished peer can hold a connection
#[cfg(not(unix))]
fn keepalive(_sock: &TcpStream) -> io::Result<()> {
    Ok(())
}

fn handle(mut stream: TcpStream, shared: &Shared, tls: Arc<rustls::ServerConfig>) -> io::Result<()> {
    stream.set_read_timeout(Some(IO_TIMEOUT))?;
    stream.set_write_timeout(Some(IO_TIMEOUT))?;
    if let Err(e) = keepalive(&stream) {
        log::debug!("remote: keepalive: {e}");
    }
    let peer = stream.peer_addr()?.ip();
    // The first byte of a TLS handshake is 0x16 (handshake record); anything else is treated as plain HTTP and only gets a redirect
    let mut first = [0u8; 1];
    if stream.peek(&mut first)? == 0 {
        return Ok(());
    }
    if first[0] != 0x16 {
        return redirect_to_https(&mut stream);
    }
    let mut conn = rustls::ServerConnection::new(tls).map_err(io::Error::other)?;
    while conn.is_handshaking() {
        conn.complete_io(&mut stream)?;
    }
    // ALPN decides who this is: CompassOne Client offers its protocol, browsers offer http/1.1 or nothing
    if conn.alpn_protocol() == Some(vg_link::ALPN) {
        let Some(hub) = &shared.hub else { return Ok(()) };
        if shared.closed.load(Ordering::SeqCst) {
            return Ok(());
        }
        return hub.serve(vg_link::wire::Link::from_server(conn, stream)?);
    }
    let mut tls = rustls::StreamOwned::new(conn, stream);
    // Keep-alive: requests one after another on this connection until the browser closes it, goes idle, or an error
    let mut buf = Vec::new();
    // A CompassOne Client from before 4.0 offers no ALPN and lands here: tell it, in its own framing, to upgrade
    let mut chunk = [0u8; 4096];
    let n = tls.read(&mut chunk)?;
    buf.extend_from_slice(&chunk[..n]);
    if is_old_link_client(&buf) {
        let _ = tls.write_all(&old_client_reject());
        tls.conn.send_close_notify();
        return tls.flush();
    }
    let mut first = true;
    loop {
        let mut req = match http::read_head(&mut tls, &mut buf) {
            Ok(r) => r,
            // An idle kept-alive connection closing (or timing out) between requests is normal
            Err(e) if !first && buf.is_empty() && is_idle_end(&e) => break,
            Err(e) => {
                let _ = http::respond(&mut tls, 400, "text/plain; charset=utf-8", b"bad request", false);
                return Err(e);
            }
        };
        first = false;
        let keep = match (req.method.as_str(), req.path.as_str()) {
            // Streamed both ways: the file never sits in memory
            ("GET", "/api/files/download") => download(&mut tls, &req, peer, shared)?,
            ("POST", "/api/files/upload") => {
                let ((status, kind, body), read_all) = upload(&mut tls, &mut buf, &req, peer, shared);
                // A body not read to the end leaves the connection out of step: close it
                let keep = read_all && req.keep_alive && status < 300 && !shared.closed.load(Ordering::SeqCst);
                http::respond(&mut tls, status, kind, &body, keep)?;
                keep
            }
            _ => {
                if let Err(e) = http::read_body(&mut tls, &mut buf, &mut req) {
                    let _ = http::respond(&mut tls, 400, "text/plain; charset=utf-8", b"bad request", false);
                    return Err(e);
                }
                let (status, kind, body) = route(&req, peer, shared);
                // Errors (bad token, revoked, stopped) end the connection
                let keep = req.keep_alive && status < 300 && !shared.closed.load(Ordering::SeqCst);
                http::respond(&mut tls, status, kind, &body, keep)?;
                keep
            }
        };
        if !keep {
            break;
        }
    }
    tls.conn.send_close_notify();
    tls.flush()
}

/// The first bytes of a pre-4.0 link client: its frames are a 4-byte big-endian length and that much JSON (`{"t":"hello",…}`),
/// maybe after zero-length heartbeats. A browser starts with an ASCII method name, never with a zero byte
fn is_old_link_client(buf: &[u8]) -> bool {
    let mut rest = buf;
    while rest.len() >= 4 && rest[..4] == [0, 0, 0, 0] {
        rest = &rest[4..];
    }
    rest.len() > 4 && rest[0] == 0 && rest[4] == b'{'
}

/// What a pre-4.0 client understands as "refused, show this, don't retry": its `reject` frame
fn old_client_reject() -> Vec<u8> {
    let msg = serde_json::json!({
        "t": "reject",
        "reason": "CompassOne 已升级,和这个客户端版本不一致:请把 CompassOne Client 升级到同一版本后重新配对 / \
CompassOne was updated and no longer matches this client: update CompassOne Client to the same version and pair again",
        "retry": false,
    })
    .to_string();
    let mut frame = (msg.len() as u32).to_be_bytes().to_vec();
    frame.extend_from_slice(msg.as_bytes());
    frame
}

fn is_idle_end(e: &io::Error) -> bool {
    matches!(e.kind(), io::ErrorKind::UnexpectedEof | io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut | io::ErrorKind::ConnectionReset)
}

/// Came in over plain HTTP (address typed without https://, or an old-version link): redirect to the https home page at the same address.
/// Doesn't read the token or return any data; query parameters in the URL (the token in old links) are not carried over
fn redirect_to_https(stream: &mut TcpStream) -> io::Result<()> {
    let req = http::read_request(stream, &mut Vec::new())?;
    let host = req.header("host").filter(|h| {
        !h.is_empty() && h.len() <= 64 && h.bytes().all(|b| b.is_ascii_alphanumeric() || b".:-[]".contains(&b))
    });
    match host {
        Some(host) => http::redirect(stream, &format!("https://{host}/")),
        None => http::respond(stream, 400, "text/plain; charset=utf-8", b"use https", false),
    }
}

type Reply = (u16, &'static str, Vec<u8>);

const JSON: &str = "application/json; charset=utf-8";
const HTML: &str = "text/html; charset=utf-8";

fn json(status: u16, v: serde_json::Value) -> Reply {
    (status, JSON, serde_json::to_vec(&v).unwrap_or_default())
}

fn route(req: &http::Request, peer: IpAddr, shared: &Shared) -> Reply {
    // The page itself contains no secrets: without a token, the page shows the pairing code input
    if req.path == "/" && req.method == "GET" {
        return (200, HTML, page().into_bytes());
    }
    if !req.path.starts_with("/api/") {
        return (404, "text/plain; charset=utf-8", b"not found".to_vec());
    }
    if req.path == "/api/pair" && req.method == "POST" {
        return pair(req, shared);
    }
    // File operations check the device under the guard themselves, one step at a time
    if req.path == "/api/files" || req.path == "/api/files/ticket" {
        return files_route(req, peer, shared);
    }
    // Hold the guard until done reading/writing panes: revoking / stopping waits for this one, and everything after is refused.
    // The token is only accepted from request headers: one in the URL ends up in browser history, screenshots, and copied links
    let guard = shared.devices.guard();
    let device = req.header("x-vg-token").and_then(|t| shared.devices.authenticate(t, Kind::Web));
    let Some(device) = device.filter(|_| !shared.closed.load(Ordering::SeqCst)) else {
        return forbidden();
    };
    shared.seen.lock().unwrap().insert(device.id.clone(), (Instant::now(), peer));
    match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/api/state") => {
            let pane = req.query("pane").and_then(|p| p.parse().ok());
            let since = req.query("since").filter(|v| !v.is_empty());
            let (version, body) = State::read(shared.panes.as_ref(), pane).to_json();
            match since {
                Some(since) if since == version => {
                    drop(guard);
                    long_poll(shared, &device.id, peer, pane, since)
                }
                _ => (200, JSON, body),
            }
        }
        ("POST", "/api/command") => match serde_json::from_slice::<Command>(&req.body) {
            Ok(cmd) => match cmd.run(shared.panes.as_ref()) {
                true => (200, JSON, br#"{"ok":true}"#.to_vec()),
                false => (404, JSON, br#"{"error":"no such pane"}"#.to_vec()),
            },
            Err(_) => (400, JSON, br#"{"error":"bad command"}"#.to_vec()),
        },
        _ => (404, JSON, br#"{"error":"not found"}"#.to_vec()),
    }
}

/// The page already has `since`: wait until something differs, or answer 204 after [`LONG_POLL`]. Not under the guard
/// while sleeping (revoking must not wait for it); every look is under the guard and checks the device still exists, so
/// nothing is read for a revoked device or a stopped server
fn long_poll(shared: &Shared, device: &str, peer: IpAddr, pane: Option<u64>, since: &str) -> Reply {
    let until = Instant::now() + LONG_POLL;
    while Instant::now() < until {
        std::thread::sleep(POLL_EVERY);
        let _guard = shared.devices.guard();
        if shared.closed.load(Ordering::SeqCst) || shared.devices.get(device).is_none() {
            return forbidden();
        }
        // Waiting counts as connected
        shared.seen.lock().unwrap().insert(device.to_string(), (Instant::now(), peer));
        let (version, body) = State::read(shared.panes.as_ref(), pane).to_json();
        if version != since {
            return (200, JSON, body);
        }
    }
    (204, JSON, Vec::new())
}

fn forbidden() -> Reply {
    (403, JSON, br#"{"error":"forbidden"}"#.to_vec())
}

/// The web device sending this request (token header), recorded as seen. Not under the guard: what it does next checks
/// the device again under the guard ([`Access::hold`])
fn web_device(req: &http::Request, peer: IpAddr, shared: &Shared) -> Option<String> {
    let device = req.header("x-vg-token").and_then(|t| shared.devices.authenticate(t, Kind::Web))?;
    if shared.closed.load(Ordering::SeqCst) {
        return None;
    }
    shared.seen.lock().unwrap().insert(device.id.clone(), (Instant::now(), peer));
    Some(device.id)
}

fn access<'a>(shared: &'a Shared, device: &'a str) -> Access<'a> {
    Access { devices: &shared.devices, device, closed: &shared.closed, cancel: None }
}

/// `{"error":"not_found","detail":"…"}`; a revoked device gets the usual 403 (the page asks for a new code)
fn fs_error(e: FsError) -> Reply {
    let status = match e.code {
        ErrorCode::Revoked => return forbidden(),
        ErrorCode::NotFound => 404,
        ErrorCode::NoRoot => 409,
        ErrorCode::Busy => 429,
        ErrorCode::Io => 500,
        _ => 400,
    };
    json(status, serde_json::json!({ "error": e.code, "detail": e.detail }))
}

fn pane_of(req: &http::Request) -> Option<u64> {
    req.query("pane").and_then(|p| p.parse().ok())
}

/// Listing, and download tickets
fn files_route(req: &http::Request, peer: IpAddr, shared: &Shared) -> Reply {
    let Some(device) = web_device(req, peer, shared) else { return forbidden() };
    let access = access(shared, &device);
    match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/api/files") => {
            let Some(pane) = pane_of(req) else { return json(400, serde_json::json!({ "error": "bad_path" })) };
            let hidden = req.query("hidden") == Some("1");
            match files::list(&access, || shared.panes.cwd(pane), req.query("path").unwrap_or(""), hidden) {
                Ok(listing) => json(200, serde_json::to_value(listing).unwrap_or_default()),
                Err(e) => fs_error(e),
            }
        }
        ("POST", "/api/files/ticket") => {
            #[derive(Deserialize)]
            struct Body {
                pane: u64,
                path: String,
            }
            let Ok(body) = serde_json::from_slice::<Body>(&req.body) else { return json(400, serde_json::json!({ "error": "bad_path" })) };
            // Opened (and closed) now so the page gets errors right away instead of a failed browser download
            let dl = match files::open_download(&access, || shared.panes.cwd(body.pane), &body.path) {
                Ok(dl) => dl,
                Err(e) => return fs_error(e),
            };
            let ticket = format!("{}{}", vg_link::pair::new_nonce(), vg_link::pair::new_nonce());
            let mut tickets = shared.tickets.lock().unwrap();
            tickets.retain(|_, t| t.until > Instant::now());
            if tickets.len() >= MAX_TICKETS {
                return fs_error(FsError::new(ErrorCode::Busy, ""));
            }
            tickets.insert(ticket.clone(), Ticket { device, pane: body.pane, path: body.path, until: Instant::now() + TICKET_TTL });
            json(200, serde_json::json!({ "ticket": ticket, "name": dl.name, "size": dl.size }))
        }
        _ => json(404, serde_json::json!({ "error": "not found" })),
    }
}

/// Stream a file: by ticket (a plain browser download) or with the token header plus `pane` and `path`. Supports one
/// `Range`, so an interrupted download can resume (with the header; a ticket works once). Every chunk is read under the
/// device guard: after a revoke nothing more is read and the connection is cut. Returns whether to keep the connection
fn download(tls: &mut TlsStream, req: &http::Request, peer: IpAddr, shared: &Shared) -> io::Result<bool> {
    let fail = |tls: &mut TlsStream, (status, kind, body): Reply| http::respond(tls, status, kind, &body, false).map(|()| false);
    let (device, pane, path) = match req.query("ticket") {
        Some(ticket) => {
            let found = shared.tickets.lock().unwrap().remove(ticket).filter(|t| t.until > Instant::now());
            let Some(t) = found else {
                return fail(tls, json(404, serde_json::json!({ "error": "expired" })));
            };
            shared.seen.lock().unwrap().insert(t.device.clone(), (Instant::now(), peer));
            (t.device, t.pane, t.path)
        }
        None => {
            let Some(device) = web_device(req, peer, shared) else { return fail(tls, forbidden()) };
            let Some(pane) = pane_of(req) else { return fail(tls, json(400, serde_json::json!({ "error": "bad_path" }))) };
            (device, pane, req.query("path").unwrap_or("").to_string())
        }
    };
    let access = access(shared, &device);
    let mut dl = match files::open_download(&access, || shared.panes.cwd(pane), &path) {
        Ok(dl) => dl,
        Err(e) => return fail(tls, fs_error(e)),
    };
    let size = dl.size;
    let mut headers = vec![("Content-Disposition", http::content_disposition(&dl.name)), ("Accept-Ranges", "bytes".to_string())];
    let (status, len) = match http::parse_range(req.header("range"), size) {
        http::Range::Full => (200, size),
        http::Range::Part(start, len) => {
            if let Err(e) = dl.range(start, len) {
                return fail(tls, fs_error(e));
            }
            headers.push(("Content-Range", format!("bytes {start}-{}/{size}", start + len - 1)));
            (206, len)
        }
        http::Range::Unsatisfiable => {
            let head = [("Content-Range", format!("bytes */{size}"))];
            http::respond_head(tls, 416, JSON, 0, &head, false)?;
            return Ok(false);
        }
    };
    let keep = req.keep_alive && !shared.closed.load(Ordering::SeqCst);
    http::respond_head(tls, status, files::content_type(&dl.name), len, &headers, keep)?;
    tls.sock.set_write_timeout(Some(TRANSFER_TIMEOUT))?;
    let mut buf = vec![0u8; files::CHUNK];
    let mut seen_at = Instant::now();
    loop {
        match dl.read_chunk(&access, &mut buf) {
            Ok(0) => break,
            Ok(n) => tls.write_all(&buf[..n])?,
            // Revoked / stopped / file shrank: cut the connection, the browser sees an incomplete download
            Err(e) => return Err(io::Error::other(e.to_string())),
        }
        if seen_at.elapsed() > Duration::from_secs(1) {
            shared.seen.lock().unwrap().insert(device.clone(), (Instant::now(), peer));
            seen_at = Instant::now();
        }
    }
    tls.flush()?;
    tls.sock.set_write_timeout(Some(IO_TIMEOUT))?;
    Ok(keep)
}

/// Stream the request body into a new file: `?pane=&path=<folder>&name=<file name>`, Content-Length = file size.
/// Never replaces a file (`name (1).ext`); a body that stops early, a revoke or Remote turning off leaves nothing behind.
/// Returns the reply and whether the whole body was read (only then can the connection carry another request)
fn upload(tls: &mut TlsStream, buf: &mut Vec<u8>, req: &http::Request, peer: IpAddr, shared: &Shared) -> (Reply, bool) {
    let Some(device) = web_device(req, peer, shared) else { return (forbidden(), false) };
    let Some(pane) = pane_of(req) else { return (json(400, serde_json::json!({ "error": "bad_path" })), false) };
    let access = access(shared, &device);
    let name = req.query("name").unwrap_or("");
    let up = files::begin_upload(&access, || shared.panes.cwd(pane), req.query("path").unwrap_or(""), name, req.content_length);
    let mut up = match up {
        Ok(up) => up,
        Err(e) => return (fs_error(e), false),
    };
    if req.header("expect").is_some_and(|v| v.eq_ignore_ascii_case("100-continue")) && tls.write_all(b"HTTP/1.1 100 Continue\r\n\r\n").is_err() {
        return (fs_error(FsError::new(ErrorCode::Io, "connection lost")), false);
    }
    let _ = tls.sock.set_read_timeout(Some(TRANSFER_TIMEOUT));
    let mut chunk = vec![0u8; files::CHUNK];
    let mut body = http::Body::new(tls, buf, req.content_length);
    let mut seen_at = Instant::now();
    loop {
        let n = match body.read_full(&mut chunk) {
            Ok(n) => n,
            // The page cancelled, or the link dropped: `up` is dropped with its partial file
            Err(e) => return (fs_error(FsError::new(ErrorCode::Size, e.to_string())), false),
        };
        if n == 0 {
            break;
        }
        if let Err(e) = up.write_chunk(&access, &chunk[..n]) {
            return (fs_error(e), false);
        }
        if seen_at.elapsed() > Duration::from_secs(1) {
            shared.seen.lock().unwrap().insert(device.clone(), (Instant::now(), peer));
            seen_at = Instant::now();
        }
    }
    let _ = tls.sock.set_read_timeout(Some(IO_TIMEOUT));
    match up.finish(&access) {
        Ok(name) => (json(200, serde_json::json!({ "name": name })), true),
        Err(e) => (fs_error(e), true),
    }
}

type TlsStream = rustls::StreamOwned<rustls::ServerConnection, TcpStream>;

/// Exchange the pairing code for this browser's own token
fn pair(req: &http::Request, shared: &Shared) -> Reply {
    #[derive(Deserialize)]
    struct Body {
        code: String,
        #[serde(default)]
        name: String,
    }
    let Ok(body) = serde_json::from_slice::<Body>(&req.body) else {
        return json(400, serde_json::json!({ "error": "bad request" }));
    };
    if shared.closed.load(Ordering::SeqCst) {
        return forbidden();
    }
    match shared.devices.redeem_typed(&body.code) {
        Ok(_) => {
            let name = if body.name.trim().is_empty() { t("浏览器", "Browser") } else { body.name.as_str() };
            let (_, token) = shared.devices.add(Kind::Web, name, None);
            json(200, serde_json::json!({ "token": token }))
        }
        Err(PairError::Wrong { left }) => json(403, serde_json::json!({ "error": "wrong code", "left": left })),
        Err(PairError::Locked(d)) => json(429, serde_json::json!({ "error": "locked", "retry": d.as_secs().max(1) })),
    }
}

const PAGE: &str = include_str!("page.html");

/// The phone page follows the computer's UI language (not the phone browser's language): only rewrites `<html lang>`,
/// and the page JS picks one of two text sets from it. If the computer switches language while the phone is open, refresh the page to apply
fn page() -> String {
    if !vg_core::i18n::is_en() {
        return PAGE.to_string();
    }
    PAGE.replacen(r#"<html lang="zh-CN">"#, r#"<html lang="en">"#, 1)
}

/// HTTPS client for tests: doesn't check who signed the certificate (self-signed), but still checks that the handshake signature matches the certificate's public key.
/// Only compiled in with the `test-client` feature; not in release builds
#[cfg(any(test, feature = "test-client"))]
pub mod test_client {
    use std::io::{self, Read, Write};
    use std::net::{SocketAddr, TcpStream};
    use std::sync::Arc;

    use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
    use rustls::crypto::{verify_tls12_signature, verify_tls13_signature, CryptoProvider};
    use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
    use rustls::{DigitallySignedStruct, SignatureScheme};

    #[derive(Debug)]
    struct AnyCert(Arc<CryptoProvider>);

    impl ServerCertVerifier for AnyCert {
        fn verify_server_cert(
            &self,
            _: &CertificateDer<'_>,
            _: &[CertificateDer<'_>],
            _: &ServerName<'_>,
            _: &[u8],
            _: UnixTime,
        ) -> Result<ServerCertVerified, rustls::Error> {
            Ok(ServerCertVerified::assertion())
        }
        fn verify_tls12_signature(&self, m: &[u8], c: &CertificateDer<'_>, d: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
            verify_tls12_signature(m, c, d, &self.0.signature_verification_algorithms)
        }
        fn verify_tls13_signature(&self, m: &[u8], c: &CertificateDer<'_>, d: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
            verify_tls13_signature(m, c, d, &self.0.signature_verification_algorithms)
        }
        fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
            self.0.signature_verification_algorithms.supported_schemes()
        }
    }

    pub type Stream = rustls::StreamOwned<rustls::ClientConnection, TcpStream>;

    /// Send a raw HTTP request (over TLS) and read the whole response. Adds `Connection: close` unless the request says
    /// otherwise, so the server ends the connection after replying
    pub fn request(addr: SocketAddr, raw: &str) -> io::Result<String> {
        let mut s = connect(addr)?;
        let raw = match (raw.to_ascii_lowercase().contains("\r\nconnection:"), raw.split_once("\r\n")) {
            (false, Some((line, rest))) => format!("{line}\r\nConnection: close\r\n{rest}"),
            _ => raw.to_string(),
        };
        s.write_all(raw.as_bytes())?;
        read_all(&mut s)
    }

    /// Read one response (headers + Content-Length body) from a kept-alive connection
    pub fn read_response(s: &mut Stream) -> io::Result<String> {
        let mut out = Vec::new();
        let mut byte = [0u8; 1];
        while !out.ends_with(b"\r\n\r\n") {
            if s.read(&mut byte)? == 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            out.push(byte[0]);
        }
        let head = String::from_utf8_lossy(&out).to_ascii_lowercase();
        let len: usize = head.lines().find_map(|l| l.strip_prefix("content-length:")).and_then(|v| v.trim().parse().ok()).unwrap_or(0);
        let mut body = vec![0u8; len];
        s.read_exact(&mut body)?;
        out.extend_from_slice(&body);
        Ok(String::from_utf8_lossy(&out).into_owned())
    }

    /// Connect (the handshake happens on the first read/write)
    pub fn connect(addr: SocketAddr) -> io::Result<Stream> {
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let config = rustls::ClientConfig::builder_with_provider(provider.clone())
            .with_safe_default_protocol_versions()
            .map_err(io::Error::other)?
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(AnyCert(provider)))
            .with_no_client_auth();
        let name = ServerName::IpAddress(addr.ip().into());
        let conn = rustls::ClientConnection::new(Arc::new(config), name).map_err(io::Error::other)?;
        Ok(rustls::StreamOwned::new(conn, TcpStream::connect(addr)?))
    }

    pub fn read_all(s: &mut Stream) -> io::Result<String> {
        let mut out = Vec::new();
        match s.read_to_end(&mut out) {
            Ok(_) => {}
            // Counts as fully read even if the peer closes without sending close_notify
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => {}
            Err(e) => return Err(e),
        }
        Ok(String::from_utf8_lossy(&out).into_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use vg_link::devices::Code;

    /// App for tests: only pane 7; its screen shows what was typed into it
    #[derive(Default)]
    struct FakePanes {
        /// (pane, text, paste)
        got: Mutex<Vec<(u64, String, bool)>>,
        focused: Mutex<Vec<u64>>,
        reads: AtomicUsize,
        app_cursor: AtomicBool,
        /// Working directory of pane 7
        cwd: Mutex<Option<std::path::PathBuf>>,
    }

    impl FakePanes {
        fn typed(&self) -> Vec<(u64, String, bool)> {
            self.got.lock().unwrap().clone()
        }
    }

    impl Panes for FakePanes {
        fn write(&self, pane: u64, text: &str, paste: bool) -> bool {
            if pane != 7 {
                return false;
            }
            self.got.lock().unwrap().push((pane, text.to_string(), paste));
            true
        }
        fn screen(&self, pane: u64) -> Option<Screen> {
            (pane == 7).then(|| {
                self.reads.fetch_add(1, Ordering::SeqCst);
                let typed: String = self.got.lock().unwrap().iter().map(|(_, t, _)| t.as_str()).collect();
                let line = vec![vg_link::proto::Run { col: 0, text: format!("hello{typed}"), fg: [1, 2, 3], ..Default::default() }];
                Screen { cols: 80, rows: 1, lines: vec![line], app_cursor: self.app_cursor.load(Ordering::SeqCst), ..Screen::default() }
            })
        }
        fn list(&self) -> Vec<PaneInfo> {
            self.reads.fetch_add(1, Ordering::SeqCst);
            vec![PaneInfo { id: 7, tab: 1, title: "proj".into(), status: PaneStatus::Busy, active: true, claude: true, ..PaneInfo::default() }]
        }
        fn focus(&self, pane: u64) -> bool {
            self.focused.lock().unwrap().push(pane);
            pane == 7
        }
        fn cwd(&self, pane: u64) -> Option<std::path::PathBuf> {
            (pane == 7).then(|| self.cwd.lock().unwrap().clone()).flatten()
        }
    }

    fn request(port: u16, raw: &str) -> String {
        test_client::request(SocketAddr::from((Ipv4Addr::LOCALHOST, port)), raw).unwrap()
    }

    fn plain_request(port: u16, raw: &str) -> String {
        let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
        s.write_all(raw.as_bytes()).unwrap();
        let mut out = String::new();
        s.read_to_string(&mut out).unwrap();
        out
    }

    fn start(devices: &Arc<Devices>, host: Arc<dyn Panes>) -> Server {
        let tls = tls::generate(&[Ipv4Addr::LOCALHOST]).unwrap().server_config().unwrap();
        Server::start(Ipv4Addr::LOCALHOST, 0, tls, devices.clone(), host, None).unwrap()
    }

    fn code(devices: &Devices) -> String {
        match devices.code() {
            Code::Active { code, .. } => code,
            other => panic!("{other:?}"),
        }
    }

    fn pair_with(port: u16, code: &str, name: &str) -> String {
        let body = serde_json::json!({ "code": code, "name": name }).to_string();
        request(port, &format!("POST /api/pair HTTP/1.1\r\nContent-Length: {}\r\n\r\n{body}", body.len()))
    }

    fn token_of(reply: &str) -> String {
        let body = &reply[reply.find("\r\n\r\n").unwrap() + 4..];
        serde_json::from_str::<serde_json::Value>(body).unwrap()["token"].as_str().unwrap().to_string()
    }

    #[test]
    fn qr_encodes_pairing_url() {
        let url = pairing_url(Ipv4Addr::new(192, 168, 1, 23), DEFAULT_PORT, "ABCD-EFGH");
        // The code is after #, so it isn't sent to the server with the request
        assert_eq!(url, format!("https://192.168.1.23:{DEFAULT_PORT}/#c=ABCD-EFGH"));
        let (w, cells) = qr_matrix(&url).unwrap();
        assert_eq!(cells.len(), w * w);
        assert!(cells.iter().any(|c| *c));
    }

    #[test]
    fn input_goes_through_the_shared_key_table() {
        let panes = FakePanes::default();
        let events = r#"{"type":"input","pane":7,"events":[{"text":"你好"},{"key":"ArrowUp"},{"key":"c","ctrl":true},{"paste":"a\nb"},{"key":"Enter"}]}"#;
        let cmd: Command = serde_json::from_str(events).unwrap();
        assert!(cmd.clone().run(&panes));
        // Typing and keys are merged into one write, the paste stays a paste; arrows follow the pane's cursor mode
        assert_eq!(panes.typed(), [(7, "你好\x1b[A\x03".into(), false), (7, "a\nb".into(), true), (7, "\r".into(), false)]);
        panes.got.lock().unwrap().clear();
        panes.app_cursor.store(true, Ordering::SeqCst);
        let up: Command = serde_json::from_str(r#"{"type":"input","pane":7,"events":[{"key":"ArrowUp"},{"key":"Tab","shift":true}]}"#).unwrap();
        assert!(up.run(&panes));
        assert_eq!(panes.typed(), [(7, "\x1bOA\x1b[Z".into(), false)]);
        // Unknown pane: nothing written
        let gone: Command = serde_json::from_str(r#"{"type":"input","pane":9,"events":[{"key":"Enter"}]}"#).unwrap();
        assert!(!gone.run(&panes));
    }

    #[test]
    fn text_box_and_focus_commands() {
        let panes = FakePanes::default();
        let c: Command = serde_json::from_str(r#"{"type":"text","pane":7,"text":"hi","enter":true}"#).unwrap();
        assert_eq!(c, Command::Text { pane: 7, text: "hi".into(), enter: true });
        assert!(c.run(&panes));
        let multi: Command = serde_json::from_str(r#"{"type":"text","pane":7,"text":"a\nb","enter":false}"#).unwrap();
        assert!(multi.run(&panes));
        assert_eq!(panes.typed(), [(7, "hi".into(), false), (7, "\r".into(), false), (7, "a\nb".into(), true)]);
        assert!(Command::Focus { pane: 7 }.run(&panes));
        assert!(!Command::Focus { pane: 8 }.run(&panes));
        assert!(serde_json::from_str::<Command>(r#"{"type":"key","pane":1,"key":"esc"}"#).is_err());
    }

    #[test]
    fn state_versions_change_with_the_screen() {
        let panes = FakePanes::default();
        let (v1, body) = State::read(&panes, None).to_json();
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(json["version"], v1.as_str());
        assert_eq!(json["pane"], 7);
        assert_eq!(json["panes"][0]["status"], "busy");
        assert_eq!(json["panes"][0]["claude"], true);
        assert_eq!(json["screen"]["lines"][0][0]["text"], "hello");
        assert_eq!(State::read(&panes, Some(7)).to_json().0, v1, "same content, same version");
        panes.write(7, "x", false);
        assert_ne!(State::read(&panes, None).to_json().0, v1);
        // An unknown pane falls back to the active one
        assert_eq!(State::read(&panes, Some(99)).pane, Some(7));
        let empty = State::default().to_json().1;
        assert!(serde_json::from_slice::<serde_json::Value>(&empty).is_ok());
    }

    #[test]
    fn pages_follow_desktop_language() {
        use vg_core::i18n::{set_thread_lang, Lang};
        set_thread_lang(Some(Lang::Zh));
        assert!(page().contains(r#"<html lang="zh-CN">"#));
        set_thread_lang(Some(Lang::En));
        let en = page();
        assert!(en.contains(r#"<html lang="en">"#) && !en.contains("zh-CN"), "注入点没找到");
        assert!(en.contains(r#"document.documentElement.lang === "en""#));
        set_thread_lang(None);
    }

    #[test]
    fn rejects_requests_without_token() {
        let devices = Arc::new(Devices::in_memory());
        let host = Arc::new(FakePanes::default());
        let server = start(&devices, host.clone());
        let port = server.port();

        // The page itself can be opened (asks for the pairing code)
        let page = request(port, "GET / HTTP/1.1\r\nHost: x\r\n\r\n");
        assert!(page.starts_with("HTTP/1.1 200"), "{page}");
        let wrong = request(port, "GET /api/state HTTP/1.1\r\nX-VG-Token: 0000000000000000ffffffffffffffff\r\n\r\n");
        assert!(wrong.starts_with("HTTP/1.1 403"));
        let body = r#"{"type":"text","pane":1,"text":"rm -rf ~","enter":true}"#;
        let post = request(port, &format!("POST /api/command HTTP/1.1\r\nContent-Length: {}\r\n\r\n{body}", body.len()));
        assert!(post.starts_with("HTTP/1.1 403"));
        assert!(host.typed().is_empty());
        assert_eq!(host.reads.load(Ordering::SeqCst), 0);
        assert!(server.web_seen().is_empty());
    }

    #[test]
    fn pairing_gives_each_browser_its_own_token() {
        let devices = Arc::new(Devices::in_memory());
        let server = start(&devices, Arc::new(FakePanes::default()));
        let first = code(&devices);
        let ok = pair_with(server.port(), &first.to_lowercase(), "iPhone · Safari");
        assert!(ok.starts_with("HTTP/1.1 200"), "{ok}");
        let a = token_of(&ok);

        // One use per code
        let again = pair_with(server.port(), &first, "x");
        assert!(again.starts_with("HTTP/1.1 403"), "{again}");
        let b = token_of(&pair_with(server.port(), &code(&devices), ""));
        assert_ne!(a, b);
        let list = devices.list();
        assert_eq!(list.iter().map(|d| (d.name.as_str(), d.kind)).collect::<Vec<_>>(), [("iPhone · Safari", Kind::Web), ("浏览器", Kind::Web)]);

        // Revoking one leaves the other working
        let state = |tok: &str| request(server.port(), &format!("GET /api/state HTTP/1.1\r\nX-VG-Token: {tok}\r\n\r\n"));
        assert!(state(&a).starts_with("HTTP/1.1 200") && state(&b).starts_with("HTTP/1.1 200"));
        devices.revoke(&list[0].id);
        assert!(state(&a).starts_with("HTTP/1.1 403"));
        assert!(state(&b).starts_with("HTTP/1.1 200"));
        assert_eq!(server.web_seen().len(), 2);
    }

    #[test]
    fn wrong_codes_lock_pairing() {
        let devices = Arc::new(Devices::in_memory());
        let server = start(&devices, Arc::new(FakePanes::default()));
        let right = code(&devices);
        for left in (1..vg_link::devices::MAX_FAILURES).rev() {
            let r = pair_with(server.port(), "2222-2222", "x");
            assert!(r.starts_with("HTTP/1.1 403") && r.contains(&format!(r#""left":{left}"#)), "{r}");
        }
        let r = pair_with(server.port(), "2222-2222", "x");
        assert!(r.starts_with("HTTP/1.1 429") && r.contains("retry"), "{r}");
        assert!(matches!(devices.code(), Code::Locked(_)));
        // While locked, even the old correct code is rejected
        let r = pair_with(server.port(), &right, "x");
        assert!(!r.contains("token"), "{r}");
    }

    #[test]
    fn delivers_commands_and_snapshots_with_token() {
        let devices = Arc::new(Devices::in_memory());
        let host = Arc::new(FakePanes::default());
        let server = start(&devices, host.clone());
        let port = server.port();
        let token = token_of(&pair_with(port, &code(&devices), "t"));

        // A token in the URL is not accepted (request headers only)
        let in_query = request(port, &format!("GET /api/state?t={token} HTTP/1.1\r\n\r\n"));
        assert!(in_query.starts_with("HTTP/1.1 403"), "{in_query}");

        let state = request(port, &format!("GET /api/state?pane=7 HTTP/1.1\r\nX-VG-Token: {token}\r\n\r\n"));
        assert!(state.starts_with("HTTP/1.1 200"));
        assert!(state.contains(r#""title":"proj""#) && state.contains(r#""text":"hello""#), "{state}");
        assert!(state.contains(r#""version":""#), "{state}");
        assert_eq!(server.web_seen().len(), 1);

        let body = r#"{"type":"text","pane":7,"text":"你好","enter":false}"#;
        let post = request(port, &format!("POST /api/command HTTP/1.1\r\nX-VG-Token: {token}\r\nContent-Length: {}\r\n\r\n{body}", body.len()));
        assert!(post.starts_with("HTTP/1.1 200"), "{post}");
        assert_eq!(host.typed(), [(7, "你好".to_string(), false)]);
        let focus = r#"{"type":"focus","pane":7}"#;
        let post = request(port, &format!("POST /api/command HTTP/1.1\r\nX-VG-Token: {token}\r\nContent-Length: {}\r\n\r\n{focus}", focus.len()));
        assert!(post.starts_with("HTTP/1.1 200") && *host.focused.lock().unwrap() == [7], "{post}");

        let body = r#"{"type":"input","pane":9,"events":[{"key":"Escape"}]}"#;
        let missing = request(port, &format!("POST /api/command HTTP/1.1\r\nX-VG-Token: {token}\r\nContent-Length: {}\r\n\r\n{body}", body.len()));
        assert!(missing.starts_with("HTTP/1.1 404"), "{missing}");
    }

    #[test]
    fn plain_http_only_redirects() {
        let devices = Arc::new(Devices::in_memory());
        let host = Arc::new(FakePanes::default());
        let server = start(&devices, host.clone());
        let port = server.port();
        let token = token_of(&pair_with(port, &code(&devices), "t"));
        // Old-version link: token in the URL, over plain HTTP. Only redirect, without the token, and don't touch panes
        let old = plain_request(port, &format!("GET /?t={token} HTTP/1.1\r\nHost: 192.168.1.23:{port}\r\n\r\n"));
        assert!(old.starts_with("HTTP/1.1 301"), "{old}");
        assert!(old.contains(&format!("Location: https://192.168.1.23:{port}/\r\n")) && !old.contains(&token), "{old}");
        let body = r#"{"type":"text","pane":7,"text":"x","enter":true}"#;
        let post = plain_request(
            port,
            &format!("POST /api/command HTTP/1.1\r\nHost: h\r\nX-VG-Token: {token}\r\nContent-Length: {}\r\n\r\n{body}", body.len()),
        );
        assert!(post.starts_with("HTTP/1.1 301"), "{post}");
        let evil = plain_request(port, "GET / HTTP/1.1\r\nHost: a\r\nLocation: x\r\n\r\n");
        assert!(evil.contains("Location: https://a/\r\n"), "{evil}");
        let evil = plain_request(port, "GET / HTTP/1.1\r\nHost: a/b?c\r\n\r\n");
        assert!(evil.starts_with("HTTP/1.1 400"), "{evil}");
        assert!(host.typed().is_empty() && host.reads.load(Ordering::SeqCst) == 0);
    }

    fn get_state(addr: SocketAddr, token: &str, since: &str) -> String {
        test_client::request(addr, &format!("GET /api/state?pane=7&since={since} HTTP/1.1\r\nX-VG-Token: {token}\r\n\r\n")).unwrap()
    }

    fn version_of(reply: &str) -> String {
        let body = &reply[reply.find("\r\n\r\n").unwrap() + 4..];
        serde_json::from_str::<serde_json::Value>(body).unwrap()["version"].as_str().unwrap().to_string()
    }

    /// `since` = current version: the request waits for a change (typing shows up at once) or answers 204 when nothing changed
    #[test]
    fn long_poll_returns_on_change_or_times_out() {
        let devices = Arc::new(Devices::in_memory());
        let host = Arc::new(FakePanes::default());
        let server = start(&devices, host.clone());
        let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, server.port()));
        let token = token_of(&pair_with(server.port(), &code(&devices), "t"));
        let v1 = version_of(&get_state(addr, &token, ""));
        // A stale version answers at once
        let t0 = Instant::now();
        assert!(get_state(addr, &token, "stale").starts_with("HTTP/1.1 200") && t0.elapsed() < Duration::from_secs(1));

        let typer = {
            let host = host.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(400));
                host.write(7, "!", false);
            })
        };
        let t0 = Instant::now();
        let changed = get_state(addr, &token, &v1);
        typer.join().unwrap();
        assert!(changed.starts_with("HTTP/1.1 200") && changed.contains("hello!"), "{changed}");
        assert!(t0.elapsed() >= Duration::from_millis(300) && t0.elapsed() < LONG_POLL, "{:?}", t0.elapsed());
        let v2 = version_of(&changed);
        assert_ne!(v1, v2);

        let t0 = Instant::now();
        let same = get_state(addr, &token, &v2);
        assert!(same.starts_with("HTTP/1.1 204"), "{same}");
        assert!(t0.elapsed() >= LONG_POLL);
        // Waiting counts as connected
        assert_eq!(server.web_seen().len(), 1);
    }

    /// Revoking doesn't wait for a long poll, and the waiting request reads nothing more afterwards
    #[test]
    fn revoke_ends_a_waiting_long_poll() {
        let devices = Arc::new(Devices::in_memory());
        let host = Arc::new(FakePanes::default());
        let server = start(&devices, host.clone());
        let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, server.port()));
        let token = token_of(&pair_with(server.port(), &code(&devices), "t"));
        let v1 = version_of(&get_state(addr, &token, ""));
        let waiting = {
            let token = token.clone();
            std::thread::spawn(move || get_state(addr, &token, &v1))
        };
        std::thread::sleep(Duration::from_millis(300));
        let t0 = Instant::now();
        devices.revoke_all();
        assert!(t0.elapsed() < Duration::from_millis(500), "revoke waited for the long poll: {:?}", t0.elapsed());
        let reads = host.reads.load(Ordering::SeqCst);
        // The screen changes after the revocation: the waiting request must not deliver it
        host.write(7, "secret", false);
        let reply = waiting.join().unwrap();
        assert!(reply.starts_with("HTTP/1.1 403"), "{reply}");
        assert!(!reply.contains("secret"));
        assert_eq!(host.reads.load(Ordering::SeqCst), reads, "read panes after the revocation");
    }

    /// A CompassOne Client from before 4.0 (no ALPN, its own frames) gets a reject it can show, not an HTTP error
    #[test]
    fn a_pre_4_client_is_told_to_upgrade() {
        let devices = Arc::new(Devices::in_memory());
        let server = start(&devices, Arc::new(FakePanes::default()));
        let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, server.port()));
        // What it sent: a heartbeat, then its hello frame, over TLS without ALPN
        let hello = br#"{"t":"hello","version":1,"auth":{"kind":"pair","nonce":"n"},"info":{}}"#;
        let mut frames = vec![0u8; 4];
        frames.extend_from_slice(&(hello.len() as u32).to_be_bytes());
        frames.extend_from_slice(hello);
        let mut conn = test_client::connect(addr).unwrap();
        conn.write_all(&frames).unwrap();
        let mut got = Vec::new();
        let _ = conn.read_to_end(&mut got);
        let len = u32::from_be_bytes(got[..4].try_into().unwrap()) as usize;
        assert_eq!(len, got.len() - 4);
        let msg: serde_json::Value = serde_json::from_slice(&got[4..]).unwrap();
        assert_eq!((msg["t"].as_str(), msg["retry"].as_bool()), (Some("reject"), Some(false)));
        assert!(msg["reason"].as_str().unwrap().contains("same version"), "{msg}");
        assert!(!is_old_link_client(b"GET / HTTP/1.1\r\n") && !is_old_link_client(&[0, 0, 0, 0]));
        // Browsers are unaffected
        assert!(request(server.port(), "GET / HTTP/1.1\r\n\r\n").starts_with("HTTP/1.1 200"));
    }

    /// Several requests on one connection (no TLS handshake per poll / keystroke); errors close it
    #[test]
    fn connections_are_kept_alive() {
        let devices = Arc::new(Devices::in_memory());
        let host = Arc::new(FakePanes::default());
        let server = start(&devices, host.clone());
        let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, server.port()));
        let token = token_of(&pair_with(server.port(), &code(&devices), "t"));
        let mut conn = test_client::connect(addr).unwrap();
        for text in ["a", "b"] {
            let body = format!(r#"{{"type":"input","pane":7,"events":[{{"text":"{text}"}}]}}"#);
            write!(conn, "POST /api/command HTTP/1.1\r\nX-VG-Token: {token}\r\nContent-Length: {}\r\n\r\n{body}", body.len()).unwrap();
            let reply = test_client::read_response(&mut conn).unwrap();
            assert!(reply.starts_with("HTTP/1.1 200") && reply.contains("Connection: keep-alive"), "{reply}");
        }
        write!(conn, "GET /api/state HTTP/1.1\r\nX-VG-Token: {token}\r\n\r\n").unwrap();
        assert!(test_client::read_response(&mut conn).unwrap().contains("helloab"));
        // A bad token ends the connection
        write!(conn, "GET /api/state HTTP/1.1\r\nX-VG-Token: 0000000000000000ffffffffffffffff\r\n\r\n").unwrap();
        let reply = test_client::read_all(&mut conn).unwrap();
        assert!(reply.starts_with("HTTP/1.1 403") && reply.contains("Connection: close"), "{reply}");
        assert_eq!(host.typed().len(), 2);
    }

    /// Response head (as text) and its Content-Length
    fn read_head(s: &mut test_client::Stream) -> (String, usize) {
        let mut out = Vec::new();
        let mut byte = [0u8; 1];
        while !out.ends_with(b"\r\n\r\n") {
            assert_eq!(s.read(&mut byte).unwrap(), 1, "connection closed in the head: {}", String::from_utf8_lossy(&out));
            out.push(byte[0]);
        }
        let head = String::from_utf8(out).unwrap();
        let len = head.to_ascii_lowercase().lines().find_map(|l| l.strip_prefix("content-length:").map(|v| v.trim().parse().unwrap())).unwrap_or(0);
        (head, len)
    }

    fn read_reply(s: &mut test_client::Stream) -> (String, Vec<u8>) {
        let (head, len) = read_head(s);
        let mut body = vec![0u8; len];
        s.read_exact(&mut body).unwrap();
        (head, body)
    }

    fn enc(s: &str) -> String {
        s.bytes().map(|b| if b.is_ascii_alphanumeric() || b == b'.' { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
    }

    struct FilesFixture {
        _tmp: tempfile::TempDir,
        root: std::path::PathBuf,
        devices: Arc<Devices>,
        server: Option<Server>,
        token: String,
        addr: SocketAddr,
    }

    fn files_fixture() -> FilesFixture {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap().join("项目");
        std::fs::create_dir_all(root.join("docs")).unwrap();
        std::fs::write(root.join(".env"), "x").unwrap();
        let devices = Arc::new(Devices::in_memory());
        let host = Arc::new(FakePanes::default());
        *host.cwd.lock().unwrap() = Some(root.clone());
        let server = start(&devices, host);
        let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, server.port()));
        let token = token_of(&pair_with(server.port(), &code(&devices), "t"));
        FilesFixture { _tmp: tmp, root, devices, server: Some(server), token, addr }
    }

    fn parts_in(dir: &std::path::Path) -> Vec<String> {
        std::fs::read_dir(dir).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).filter(|n| n.ends_with(".part")).collect()
    }

    /// Upload a file far bigger than the in-memory body cap with a Chinese name, list, download it again (whole, by
    /// range, by ticket), all on one kept-alive connection; names never clash; errors come back as JSON
    #[test]
    fn files_stream_both_ways_over_https() {
        let f = files_fixture();
        let tok = &f.token;
        let data: Vec<u8> = (0..(5 * http::MAX_BODY as usize + 321)).map(|i| (i * 31 % 251) as u8).collect();
        let mut c = test_client::connect(f.addr).unwrap();
        let name = "报告 v1.bin";
        for expect_name in ["报告 v1.bin", "报告 v1 (1).bin"] {
            write!(c, "POST /api/files/upload?pane=7&path=docs&name={} HTTP/1.1\r\nX-VG-Token: {tok}\r\nContent-Length: {}\r\n\r\n", enc(name), data.len()).unwrap();
            c.write_all(&data).unwrap();
            let (head, body) = read_reply(&mut c);
            assert!(head.starts_with("HTTP/1.1 200") && head.contains("keep-alive"), "{head}");
            assert_eq!(serde_json::from_slice::<serde_json::Value>(&body).unwrap()["name"], expect_name);
        }
        assert_eq!(std::fs::read(f.root.join("docs/报告 v1.bin")).unwrap(), data);

        // Same connection: list
        write!(c, "GET /api/files?pane=7&path=docs HTTP/1.1\r\nX-VG-Token: {tok}\r\n\r\n").unwrap();
        let (head, body) = read_reply(&mut c);
        assert!(head.starts_with("HTTP/1.1 200"), "{head}");
        let l: files::Listing = serde_json::from_slice(&body).unwrap();
        assert_eq!(l.entries.iter().map(|e| (e.name.as_str(), e.size)).collect::<Vec<_>>(), [("报告 v1 (1).bin", data.len() as u64), ("报告 v1.bin", data.len() as u64)]);
        assert!(l.root.ends_with("项目"), "{}", l.root);
        write!(c, "GET /api/files?pane=7 HTTP/1.1\r\nX-VG-Token: {tok}\r\n\r\n").unwrap();
        assert!(!String::from_utf8_lossy(&read_reply(&mut c).1).contains(".env"));
        write!(c, "GET /api/files?pane=7&hidden=1 HTTP/1.1\r\nX-VG-Token: {tok}\r\n\r\n").unwrap();
        assert!(String::from_utf8_lossy(&read_reply(&mut c).1).contains(".env"));

        // Same connection: download it whole, then the tail by range
        let path = enc("docs/报告 v1.bin");
        write!(c, "GET /api/files/download?pane=7&path={path} HTTP/1.1\r\nX-VG-Token: {tok}\r\n\r\n").unwrap();
        let (head, body) = read_reply(&mut c);
        assert!(head.starts_with("HTTP/1.1 200") && head.contains("filename*=UTF-8''%E6%8A%A5%E5%91%8A%20v1.bin"), "{head}");
        assert!(head.contains("Accept-Ranges: bytes") && head.contains("Connection: keep-alive"), "{head}");
        assert!(body == data);
        write!(c, "GET /api/files/download?pane=7&path={path} HTTP/1.1\r\nX-VG-Token: {tok}\r\nRange: bytes=1000-\r\n\r\n").unwrap();
        let (head, body) = read_reply(&mut c);
        assert!(head.starts_with("HTTP/1.1 206") && head.contains(&format!("Content-Range: bytes 1000-{}/{}", data.len() - 1, data.len())), "{head}");
        assert!(body == data[1000..]);
        write!(c, "GET /api/files/download?pane=7&path={path} HTTP/1.1\r\nX-VG-Token: {tok}\r\nRange: bytes={}-\r\n\r\n", data.len()).unwrap();
        assert!(read_reply(&mut c).0.starts_with("HTTP/1.1 416"));

        // Ticket: fetched with the header, then a plain GET without it, once
        let mut c = test_client::connect(f.addr).unwrap();
        let req = r#"{"pane":7,"path":"docs/报告 v1.bin"}"#;
        write!(c, "POST /api/files/ticket HTTP/1.1\r\nX-VG-Token: {tok}\r\nContent-Length: {}\r\n\r\n{req}", req.len()).unwrap();
        let (head, body) = read_reply(&mut c);
        assert!(head.starts_with("HTTP/1.1 200"), "{head}");
        let ticket = serde_json::from_slice::<serde_json::Value>(&body).unwrap()["ticket"].as_str().unwrap().to_string();
        assert!(!ticket.contains(tok.as_str()) && ticket.len() == 64);
        write!(c, "GET /api/files/download?ticket={ticket} HTTP/1.1\r\n\r\n").unwrap();
        let (head, body) = read_reply(&mut c);
        assert!(head.starts_with("HTTP/1.1 200") && head.contains("Content-Disposition: attachment") && body == data, "{head}");
        let again = test_client::request(f.addr, &format!("GET /api/files/download?ticket={ticket} HTTP/1.1\r\n\r\n")).unwrap();
        assert!(again.starts_with("HTTP/1.1 404"), "{again}");

        // Errors: outside, missing, a folder, no token, the token in the URL, no working directory
        let get = |q: &str, h: &str| test_client::request(f.addr, &format!("GET {q} HTTP/1.1\r\n{h}\r\n")).unwrap();
        let auth = format!("X-VG-Token: {tok}\r\n");
        assert!(get("/api/files?pane=7&path=..", &auth).starts_with("HTTP/1.1 400"));
        assert!(get("/api/files?pane=7&path=%2Fetc", &auth).starts_with("HTTP/1.1 400"));
        assert!(get("/api/files?pane=7&path=nope", &auth).contains(r#""error":"not_found""#));
        assert!(get("/api/files/download?pane=7&path=docs", &auth).contains(r#""error":"not_file""#));
        assert!(get("/api/files?pane=8", &auth).starts_with("HTTP/1.1 409"));
        assert!(get(&format!("/api/files/download?pane=7&path={path}"), "").starts_with("HTTP/1.1 403"));
        assert!(get(&format!("/api/files/download?pane=7&path={path}&t={tok}"), "").starts_with("HTTP/1.1 403"));
        let r = test_client::request(f.addr, &format!("POST /api/files/upload?pane=7&name=..%2Fx HTTP/1.1\r\n{auth}Content-Length: 1\r\n\r\nx")).unwrap();
        assert!(r.contains(r#""error":"bad_name""#), "{r}");
        // Other endpoints keep the small body cap
        let big = test_client::request(f.addr, &format!("POST /api/command HTTP/1.1\r\n{auth}Content-Length: {}\r\n\r\n", http::MAX_BODY + 1)).unwrap();
        assert!(big.starts_with("HTTP/1.1 400"), "{big}");
        assert!(parts_in(&f.root.join("docs")).is_empty());
    }

    /// An upload cut off halfway leaves no file and no temporary file
    #[test]
    fn aborted_upload_leaves_nothing() {
        let f = files_fixture();
        let mut c = test_client::connect(f.addr).unwrap();
        write!(c, "POST /api/files/upload?pane=7&name=half.bin HTTP/1.1\r\nX-VG-Token: {}\r\nContent-Length: 4000000\r\n\r\n", f.token).unwrap();
        c.write_all(&vec![1u8; 1_000_000]).unwrap();
        c.flush().unwrap();
        let until = Instant::now() + Duration::from_secs(5);
        while parts_in(&f.root).is_empty() {
            assert!(Instant::now() < until, "upload never started");
            std::thread::sleep(Duration::from_millis(20));
        }
        // Closing with unread TLS tickets sends an RST, which macOS sometimes drops: then the keepalive probe (after
        // KEEPALIVE_IDLE) gets a fresh one. Either way well before the 30 s transfer timeout
        drop(c);
        let until = Instant::now() + KEEPALIVE_IDLE + Duration::from_secs(5);
        while !parts_in(&f.root).is_empty() {
            assert!(Instant::now() < until, "partial file left: {:?}", parts_in(&f.root));
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(!f.root.join("half.bin").exists());
    }

    /// Revoking (or turning Remote off) doesn't wait for a running download / upload, and stops it at the next chunk
    #[test]
    fn revoke_stops_transfers() {
        for stop in [false, true] {
            let mut f = files_fixture();
            let size = 256 * 1024 * 1024u64;
            std::fs::File::create(f.root.join("huge.bin")).unwrap().set_len(size).unwrap();
            // Download, read slowly
            let mut down = test_client::connect(f.addr).unwrap();
            write!(down, "GET /api/files/download?pane=7&path=huge.bin HTTP/1.1\r\nX-VG-Token: {}\r\n\r\n", f.token).unwrap();
            let (head, len) = read_head(&mut down);
            assert!(head.starts_with("HTTP/1.1 200") && len as u64 == size, "{head}");
            let mut buf = vec![0u8; 64 * 1024];
            down.read_exact(&mut buf).unwrap();
            // Upload, half sent
            let mut up = test_client::connect(f.addr).unwrap();
            write!(up, "POST /api/files/upload?pane=7&name=up.bin HTTP/1.1\r\nX-VG-Token: {}\r\nContent-Length: 2000000\r\n\r\n", f.token).unwrap();
            up.write_all(&vec![2u8; 1_000_000]).unwrap();
            up.flush().unwrap();
            let until = Instant::now() + Duration::from_secs(5);
            while parts_in(&f.root).is_empty() {
                assert!(Instant::now() < until, "upload never started");
                std::thread::sleep(Duration::from_millis(20));
            }
            let t0 = Instant::now();
            if stop {
                f.server = None;
            } else {
                f.devices.revoke_all();
            }
            assert!(t0.elapsed() < Duration::from_millis(1500), "stopping waited for the transfers: {:?}", t0.elapsed());
            // The download ends early
            let mut got = 64 * 1024u64;
            loop {
                match down.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => got += n as u64,
                }
            }
            assert!(got < size / 2, "download kept going: {got}");
            // The rest of the upload goes nowhere
            let _ = up.write_all(&vec![2u8; 1_000_000]);
            let _ = up.flush();
            let reply = test_client::read_all(&mut up).unwrap_or_default();
            assert!(!reply.starts_with("HTTP/1.1 200"), "{reply}");
            let until = Instant::now() + Duration::from_secs(10);
            while !parts_in(&f.root).is_empty() {
                assert!(Instant::now() < until, "partial file left");
                std::thread::sleep(Duration::from_millis(20));
            }
            assert!(!f.root.join("up.bin").exists());
        }
    }

    /// A server with two demo panes (colors, CJK, a cursor, a counter that ticks) for trying the page in a real browser.
    /// Skipped by default: VG_DEMO_SECS=300 cargo test -p vg-remote demo_server -- --ignored --nocapture
    /// (`VG_DEMO_DIR=<folder>`: what the Files view shows; uploads land there)
    #[test]
    #[ignore]
    fn demo_server() {
        use vg_link::proto::Run;
        struct Demo(Mutex<String>, Instant);
        impl Panes for Demo {
            fn write(&self, _: u64, text: &str, paste: bool) -> bool {
                eprintln!("input {:?} (paste: {paste})", text);
                let mut typed = self.0.lock().unwrap();
                for c in text.chars() {
                    match c {
                        '\x7f' => drop(typed.pop()),
                        '\r' => typed.clear(),
                        c if !c.is_control() => typed.push(c),
                        _ => {}
                    }
                }
                true
            }
            fn screen(&self, pane: u64) -> Option<Screen> {
                let (fg, bg) = ([0xd4, 0xd4, 0xd4], [0x1e, 0x1e, 0x1e]);
                let run = |col: u16, text: &str, c: [u8; 3], flags: u8| Run { col, text: text.into(), fg: c, bg, flags };
                let mut lines = vec![Vec::new(); 30];
                lines[0] = vec![run(0, "me@mac project % ", fg, 0), run(17, "claude", [0x5c, 0xc8, 0xff], Run::BOLD)];
                lines[2] = vec![run(0, "⏺ ", [0x3f, 0xb9, 0x50], 0), run(2, "remote_shell (MCP)(command: \"git status\")", fg, 0)];
                lines[3] = vec![run(0, "  ⎿  On branch main · nothing to commit", [0x99, 0x99, 0x99], 0)];
                lines[5] = vec![run(0, "⏺ ", fg, 0), run(2, "工作区是干净的,", fg, Run::WIDE), run(18, "没有", [0xe5, 0xe5, 0x10], Run::WIDE | Run::UNDERLINE)];
                lines[6] = vec![Run { col: 0, text: " selected ".into(), fg: bg, bg: [0x5c, 0xc8, 0xff], flags: 0 }, run(10, " struck", fg, Run::STRIKE)];
                lines[8] = vec![run(0, &format!("tick {} · pane {pane} · {}", self.1.elapsed().as_secs() / 2, "-".repeat(100)), [0xe0, 0x5a, 0x4f], 0)];
                let typed = self.0.lock().unwrap().clone();
                let width: u16 = typed.chars().map(|c| if c.is_ascii() { 1 } else { 2 }).sum();
                lines[29] = vec![run(0, &format!("> {typed}"), fg, 0)];
                Some(Screen { cols: 120, rows: 30, fg, bg, cursor_color: [0xff, 0xff, 0xff], cursor: Some((2 + width, 29)), lines, title: "demo".into(), app_cursor: false })
            }
            fn list(&self) -> Vec<PaneInfo> {
                vec![
                    PaneInfo { id: 1, tab: 1, title: "project".into(), status: PaneStatus::Busy, claude: true, ..PaneInfo::default() },
                    PaneInfo { id: 2, tab: 2, title: "docs".into(), active: true, ..PaneInfo::default() },
                    PaneInfo { id: 3, tab: 2, title: "server".into(), status: PaneStatus::Waiting, ..PaneInfo::default() },
                ]
            }
            fn focus(&self, pane: u64) -> bool {
                eprintln!("focus {pane}");
                true
            }
            fn cwd(&self, _: u64) -> Option<std::path::PathBuf> {
                std::env::var_os("VG_DEMO_DIR").map(Into::into)
            }
        }
        let Some(secs) = std::env::var("VG_DEMO_SECS").ok().and_then(|s| s.parse().ok()) else {
            eprintln!("skipped: set VG_DEMO_SECS");
            return;
        };
        let devices = Arc::new(Devices::in_memory());
        let server = start(&devices, Arc::new(Demo(Mutex::new(String::new()), Instant::now())));
        eprintln!("demo: https://127.0.0.1:{}/  code {}", server.port(), code(&devices));
        std::thread::sleep(Duration::from_secs(secs));
    }

    #[test]
    fn listens_only_on_the_given_address() {
        let devices = Arc::new(Devices::in_memory());
        let server = start(&devices, Arc::new(FakePanes::default()));
        assert_eq!(server.ip(), IpAddr::from(Ipv4Addr::LOCALHOST));
        let tls = tls::generate(&[]).unwrap().server_config().unwrap();
        assert!(Server::start(Ipv4Addr::UNSPECIFIED, 0, tls, devices, Arc::new(FakePanes::default()), None).is_err());
    }

    /// Connections that were already open before the device was revoked / the server stopped, but hadn't finished
    /// sending the request: can't execute even after finishing
    #[test]
    fn requests_in_flight_are_refused_after_revoke_or_stop() {
        for stop in [false, true] {
            let devices = Arc::new(Devices::in_memory());
            let host = Arc::new(FakePanes::default());
            let server = start(&devices, host.clone());
            let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, server.port()));
            let token = token_of(&pair_with(server.port(), &code(&devices), "t"));
            let body = r#"{"type":"text","pane":7,"text":"rm -rf ~","enter":true}"#;
            let raw = format!("POST /api/command HTTP/1.1\r\nX-VG-Token: {token}\r\nContent-Length: {}\r\n\r\n{body}", body.len());
            // Handshake and send the request headers first; send the body only after the revocation / stop
            let (head, tail) = raw.split_at(raw.len() - body.len());
            let mut conn = test_client::connect(addr).unwrap();
            conn.write_all(head.as_bytes()).unwrap();
            conn.flush().unwrap();
            std::thread::sleep(Duration::from_millis(300));
            let _keep = if stop {
                drop(server);
                None
            } else {
                devices.revoke_all();
                Some(server)
            };
            conn.write_all(tail.as_bytes()).unwrap();
            let reply = test_client::read_all(&mut conn).unwrap();
            assert!(!reply.starts_with("HTTP/1.1 200"), "{reply}");
            assert!(host.typed().is_empty(), "作废之后不该再执行");
        }
    }

    /// Native clients reach the hub on the same port; the pairing code and the lockout are shared with the web page
    #[cfg(unix)]
    #[test]
    fn clients_and_browsers_share_the_port_and_the_code() {
        use vg_link::client::{Conn, Session, Target};
        use vg_link::exec::{Executor, Shell};
        use vg_link::proto::{PaneInfo as LinkPane, Screen};

        struct OnePane;
        impl vg_link::server::Panes for OnePane {
            fn write(&self, _: u64, _: &str, _: bool) -> bool {
                true
            }
            fn screen(&self, _: u64) -> Option<Screen> {
                Some(Screen { cols: 1, rows: 1, title: "p".into(), ..Screen::default() })
            }
            fn list(&self) -> Vec<LinkPane> {
                vec![LinkPane { id: 1, tab: 1, title: "p".into(), active: true, ..LinkPane::default() }]
            }
            fn focus(&self, _: u64) -> bool {
                true
            }
        }

        let devices = Arc::new(Devices::in_memory());
        let id = tls::generate(&[]).unwrap();
        let hub = vg_link::server::Hub::new(devices.clone(), vg_link::pair::fingerprint(&id.cert), Arc::new(OnePane)).unwrap();
        let server =
            Server::start(Ipv4Addr::LOCALHOST, 0, id.server_config().unwrap(), devices.clone(), Arc::new(FakePanes::default()), Some(hub.handle()))
                .unwrap();
        let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, server.port()));
        let exec = Arc::new(Executor::new(Shell::Posix("/bin/sh".into()), std::env::temp_dir()));
        let wait = |s: &Session| {
            let until = Instant::now() + Duration::from_secs(10);
            loop {
                match s.conn() {
                    Conn::Connected { .. } | Conn::Stopped { .. } => return s.conn(),
                    _ if Instant::now() > until => panic!("timeout"),
                    _ => std::thread::sleep(Duration::from_millis(20)),
                }
            }
        };

        // A browser uses the code; the client can't reuse it
        let used = code(&devices);
        assert!(pair_with(server.port(), &used, "web").starts_with("HTTP/1.1 200"));
        let s = Session::start(Target::Pair { addr, code: used }, exec.clone(), "t", false, || {});
        assert!(matches!(wait(&s), Conn::Stopped { .. }));
        // The next code works for the client
        let s = Session::start(Target::Pair { addr, code: code(&devices) }, exec.clone(), "t", false, || {});
        assert!(matches!(wait(&s), Conn::Connected { .. }), "{:?}", s.conn());
        assert_eq!(devices.list().iter().map(|d| d.kind).collect::<Vec<_>>(), [Kind::Web, Kind::Client]);
        // Wrong attempts from both front ends add up
        for _ in 0..2 {
            let bad = Session::start(Target::Pair { addr, code: "2222-2222".into() }, exec.clone(), "t", false, || {});
            assert!(matches!(wait(&bad), Conn::Stopped { .. }));
        }
        for _ in 0..3 {
            pair_with(server.port(), "3333-3333", "x");
        }
        let until = Instant::now() + Duration::from_secs(10);
        while !matches!(devices.code(), Code::Locked(_)) {
            assert!(Instant::now() < until, "not locked");
            std::thread::sleep(Duration::from_millis(50));
        }
        // The page still loads on the same port
        assert!(request(server.port(), "GET / HTTP/1.1\r\n\r\n").starts_with("HTTP/1.1 200"));
    }
}
