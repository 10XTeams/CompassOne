//! Phone input: runs a small HTTP server on the LAN. After scanning a QR code and opening the web page, the phone can send text and keys to panes on the Mac and see pane status and screens.
//!
//! ```text
//! Phone browser ──HTTPS (LAN, with token)──> server thread ──channel──> App main loop ──> session.write() ──> pane
//!           <──── pane list / status lights / screen text (snapshot published by the App each frame) ────
//! ```
//!
//! Uses only std threads and blocking IO; no async runtime. The web page polls `/api/state` once a second.
//! Reading state and writing input both happen directly in the server thread via [`Host`], without waiting for the App to repaint: works even when the Mac is locked or the window is minimized.
//!
//! Security constraints: no token means reject (there is no unauthenticated option); the token is persisted by the caller and can be revoked at any time;
//! no third-party servers involved. Listens only on the address the caller picked, never on 0.0.0.0.
//! Uses HTTPS (self-signed certificate, see [`tls`]): stops passive sniffing on the same subnet, but not an active man-in-the-middle; the UI must say so.
//! Plain HTTP received on the same port only gets a 301 redirect to https; the token is not checked and panes are not touched.

mod http;
mod net;
pub mod tls;

use std::collections::HashMap;
use std::io::{self, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use vg_core::i18n::t;

pub use net::lan_addresses;
/// HTTPS configuration (see [`tls::Identity::server_config`])
pub use rustls::ServerConfig as TlsConfig;

/// Default port. Avoids 5000 / 7000 (taken by the macOS AirPlay receiver)
pub const DEFAULT_PORT: u16 = 8787;
/// Devices that polled within this window count as "connected"
const CLIENT_TTL: Duration = Duration::from_secs(6);
/// After this many wrong codes, rotate the code and pause verification for a while: 6 digits can't be brute-forced even on a LAN
const MAX_CODE_FAILURES: u32 = 5;
/// How long to pause verification after too many wrong codes
const CODE_LOCKOUT: Duration = Duration::from_secs(60);

/// How a pane looks on the web page
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct PaneInfo {
    pub id: u64,
    /// Which tab it is in (1-based)
    pub tab: usize,
    pub title: String,
    /// `normal` / `busy` / `done` / `waiting`
    pub status: &'static str,
    /// Description of the status (localized text)
    pub label: &'static str,
    /// The pane that currently holds focus on the Mac
    pub active: bool,
    /// claude is running in the pane
    pub claude: bool,
}

/// Snapshot sent to the web page
#[derive(Debug, Clone, Default, Serialize)]
pub struct Snapshot {
    pub panes: Vec<PaneInfo>,
    /// The pane that `screen` belongs to
    pub screen_pane: Option<u64>,
    /// Text on the screen of the pane the web page is viewing (visible area, trailing blank lines removed)
    pub screen: String,
}

/// Keys that can be sent from the phone
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Key {
    Enter,
    Esc,
    Tab,
    ShiftTab,
    Backspace,
    Up,
    Down,
    Left,
    Right,
    CtrlC,
}

impl Key {
    /// Bytes written to the PTY. `app_cursor`: the program has application cursor mode on (arrow keys send `ESC O x`)
    pub fn bytes(self, app_cursor: bool) -> &'static [u8] {
        let arrow = |normal: &'static [u8], app: &'static [u8]| if app_cursor { app } else { normal };
        match self {
            Key::Enter => b"\r",
            Key::Esc => b"\x1b",
            Key::Tab => b"\t",
            Key::ShiftTab => b"\x1b[Z",
            Key::Backspace => b"\x7f",
            Key::Up => arrow(b"\x1b[A", b"\x1bOA"),
            Key::Down => arrow(b"\x1b[B", b"\x1bOB"),
            Key::Right => arrow(b"\x1b[C", b"\x1bOC"),
            Key::Left => arrow(b"\x1b[D", b"\x1bOD"),
            Key::CtrlC => b"\x03",
        }
    }
}

/// Commands sent from the web page
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum Command {
    /// Type text into the pane; if `enter` is true, press Enter afterwards
    Text { pane: u64, text: String, enter: bool },
    Key { pane: u64, key: Key },
    /// Switch to this pane on the Mac
    Focus { pane: u64 },
}

/// App side: the server thread reads panes and writes input through this. Called concurrently from multiple connection threads
pub trait Host: Send + Sync + 'static {
    /// The current pane list, plus the screen of `pane` (the active pane on the Mac when None)
    fn snapshot(&self, pane: Option<u64>) -> Snapshot;
    /// Execute a command; returns false if the pane does not exist
    fn execute(&self, command: Command) -> bool;
}

struct Shared {
    token: String,
    /// Server has stopped (token revoked, feature turned off, address changed): reject any requests still in flight
    closed: AtomicBool,
    /// Hold the read lock while reading/writing panes; stopping takes the write lock, waits for the current command to finish, and everything after sees `closed`
    gate: RwLock<()>,
    clients: Mutex<HashMap<IpAddr, Instant>>,
    pairing: Mutex<Pairing>,
    host: Arc<dyn Host>,
}

/// Pairing code: enter the 6 digits shown on the computer into the web page to get a token. In memory only; changes when the server restarts
struct Pairing {
    code: String,
    failures: u32,
    locked_until: Option<Instant>,
}

impl Pairing {
    fn new() -> Pairing {
        Pairing { code: new_code(), failures: 0, locked_until: None }
    }

    fn locked(&self) -> Option<Duration> {
        self.locked_until.and_then(|t| t.checked_duration_since(Instant::now())).filter(|d| !d.is_zero())
    }

    /// Check the pairing code. On success, rotate to a new code (one use per code); after too many failures, rotate and pause verification
    fn check(&mut self, code: &str) -> PairResult {
        if let Some(left) = self.locked() {
            return PairResult::Locked(left);
        }
        let code: String = code.chars().filter(|c| !c.is_whitespace() && *c != '-').collect();
        if constant_time_eq(code.as_bytes(), self.code.as_bytes()) {
            *self = Pairing::new();
            return PairResult::Ok;
        }
        self.failures += 1;
        if self.failures >= MAX_CODE_FAILURES {
            *self = Pairing { locked_until: Some(Instant::now() + CODE_LOCKOUT), ..Pairing::new() };
            return PairResult::Locked(CODE_LOCKOUT);
        }
        PairResult::Wrong(MAX_CODE_FAILURES - self.failures)
    }
}

enum PairResult {
    Ok,
    /// Attempts left
    Wrong(u32),
    Locked(Duration),
}

/// Pairing code state shown on the computer
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PairingCode {
    Code(String),
    /// Too many wrong attempts, verification paused; still have to wait this long
    Locked(Duration),
}

/// The running server; on drop it stops listening and waits for in-flight commands to finish (all later requests are rejected)
pub struct Server {
    shared: Arc<Shared>,
    addr: SocketAddr,
    thread: Option<JoinHandle<()>>,
}

impl Server {
    /// Start listening for HTTPS on `ip:port` (when `port` is 0 the OS picks one).
    /// `ip` is the address in the QR code: devices on other interfaces (VPN, VM bridges) can't connect
    pub fn start(ip: Ipv4Addr, port: u16, token: &str, host: Arc<dyn Host>, tls: Arc<rustls::ServerConfig>) -> io::Result<Server> {
        if token.len() < 16 {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, t("token 太短", "Token is too short")));
        }
        if ip.is_unspecified() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "0.0.0.0"));
        }
        let listener = TcpListener::bind(SocketAddr::from((ip, port)))?;
        let addr = listener.local_addr()?;
        let shared = Arc::new(Shared {
            token: token.to_string(),
            closed: AtomicBool::new(false),
            gate: RwLock::new(()),
            clients: Mutex::new(HashMap::new()),
            pairing: Mutex::new(Pairing::new()),
            host,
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

    /// The pairing code to enter on the web page
    pub fn pairing_code(&self) -> PairingCode {
        let p = self.shared.pairing.lock().unwrap();
        match p.locked() {
            Some(left) => PairingCode::Locked(left),
            None => PairingCode::Code(p.code.clone()),
        }
    }

    /// Rotate the pairing code (the old code stops working immediately)
    pub fn renew_code(&self) {
        let mut p = self.shared.pairing.lock().unwrap();
        let locked_until = p.locked_until;
        *p = Pairing { locked_until, ..Pairing::new() };
    }

    /// Addresses of devices that polled recently
    pub fn clients(&self) -> Vec<IpAddr> {
        let mut clients = self.shared.clients.lock().unwrap();
        clients.retain(|_, at| at.elapsed() < CLIENT_TTL);
        let mut list: Vec<IpAddr> = clients.keys().copied().collect();
        list.sort();
        list
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.shared.closed.store(true, Ordering::SeqCst);
        // Wait for requests that are reading/writing panes to finish; once we hold the write lock, no request will touch a pane again
        drop(self.shared.gate.write().unwrap_or_else(|e| e.into_inner()));
        // accept is blocking: connect to ourselves once to wake it up
        let _ = TcpStream::connect_timeout(&self.addr, Duration::from_millis(300));
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// New token: 128 random bits as hex
pub fn new_token() -> String {
    let mut buf = [0u8; 16];
    if getrandom::fill(&mut buf).is_err() {
        // System random source unavailable (almost never happens): fall back to a hash of time + address, still unpredictable enough
        use std::hash::{BuildHasher, Hasher};
        for chunk in buf.chunks_mut(8) {
            let mut h = std::collections::hash_map::RandomState::new().build_hasher();
            h.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos());
            chunk.copy_from_slice(&h.finish().to_le_bytes()[..chunk.len()]);
        }
    }
    buf.iter().map(|b| format!("{b:02x}")).collect()
}

/// 6-digit pairing code
fn new_code() -> String {
    let mut buf = [0u8; 4];
    let n = if getrandom::fill(&mut buf).is_ok() {
        u32::from_le_bytes(buf)
    } else {
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().subsec_nanos()
    };
    format!("{:06}", n % 1_000_000)
}

/// Address without the token: typed into a browser by hand, then the pairing code is entered
pub fn base_url(ip: Ipv4Addr, port: u16) -> String {
    format!("https://{ip}:{port}/")
}

/// Address the phone opens by scanning. The token goes after `#`: the browser never sends it to the server, and the page wipes it from the address bar as soon as it reads it
pub fn pairing_url(ip: Ipv4Addr, port: u16, token: &str) -> String {
    format!("https://{ip}:{port}/#t={token}")
}

/// QR code: side length (in modules) and dark cells flattened row by row; None when the content is too long to encode
pub fn qr_matrix(text: &str) -> Option<(usize, Vec<bool>)> {
    let code = qrcode::QrCode::with_error_correction_level(text.as_bytes(), qrcode::EcLevel::M).ok()?;
    let width = code.width();
    let cells = code.to_colors().into_iter().map(|c| c == qrcode::Color::Dark).collect();
    Some((width, cells))
}

/// Cap on concurrent connections: the phone page only has one or two requests in flight; extra ones are dropped,
/// so nobody on the LAN can exhaust threads by opening lots of idle connections (the token is checked after the request is read)
const MAX_CONNECTIONS: usize = 32;

fn accept_loop(listener: TcpListener, shared: Arc<Shared>, tls: Arc<rustls::ServerConfig>) {
    let active = Arc::new(AtomicUsize::new(0));
    for stream in listener.incoming() {
        if shared.closed.load(Ordering::SeqCst) {
            break;
        }
        let Ok(stream) = stream else { continue };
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

fn handle(mut stream: TcpStream, shared: &Shared, tls: Arc<rustls::ServerConfig>) -> io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    stream.set_write_timeout(Some(Duration::from_secs(10)))?;
    let peer = stream.peer_addr()?.ip();
    // The first byte of a TLS handshake is 0x16 (handshake record); anything else is treated as plain HTTP and only gets a redirect
    let mut first = [0u8; 1];
    if stream.peek(&mut first)? == 0 {
        return Ok(());
    }
    if first[0] != 0x16 {
        return redirect_to_https(&mut stream);
    }
    let conn = rustls::ServerConnection::new(tls).map_err(io::Error::other)?;
    let mut tls = rustls::StreamOwned::new(conn, stream);
    let req = match http::read_request(&mut tls) {
        Ok(r) => r,
        Err(e) => {
            let _ = http::respond(&mut tls, 400, "text/plain; charset=utf-8", b"bad request");
            return Err(e);
        }
    };
    // The token is only accepted from request headers: one in the URL ends up in browser history, screenshots, and copied links
    let authorized = req.header("x-vg-token").is_some_and(|t| constant_time_eq(t.as_bytes(), shared.token.as_bytes()));
    let (status, kind, body) = route(&req, authorized, peer, shared);
    http::respond(&mut tls, status, kind, &body)?;
    tls.conn.send_close_notify();
    tls.flush()
}

/// Came in over plain HTTP (address typed without https://, or an old-version link): redirect to the https home page at the same address.
/// Doesn't read the token or return any data; query parameters in the URL (the token in old links) are not carried over
fn redirect_to_https(stream: &mut TcpStream) -> io::Result<()> {
    let req = http::read_request(stream)?;
    let host = req.header("host").filter(|h| {
        !h.is_empty() && h.len() <= 64 && h.bytes().all(|b| b.is_ascii_alphanumeric() || b".:-[]".contains(&b))
    });
    match host {
        Some(host) => http::redirect(stream, &format!("https://{host}/")),
        None => http::respond(stream, 400, "text/plain; charset=utf-8", b"use https"),
    }
}

type Reply = (u16, &'static str, Vec<u8>);



const JSON: &str = "application/json; charset=utf-8";
const HTML: &str = "text/html; charset=utf-8";

fn route(req: &http::Request, authorized: bool, peer: IpAddr, shared: &Shared) -> Reply {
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
    if !authorized {
        return forbidden();
    }
    // Hold the read lock until done reading/writing panes: stopping waits for this one to finish, and everything after sees closed
    let _gate = shared.gate.read().unwrap_or_else(|e| e.into_inner());
    if shared.closed.load(Ordering::SeqCst) {
        return forbidden();
    }
    shared.clients.lock().unwrap().insert(peer, Instant::now());
    match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/api/state") => {
            let pane = req.query("pane").and_then(|p| p.parse().ok());
            let snap = shared.host.snapshot(pane);
            (200, JSON, serde_json::to_vec(&snap).unwrap_or_default())
        }
        ("POST", "/api/command") => match serde_json::from_slice::<Command>(&req.body) {
            Ok(cmd) => match shared.host.execute(cmd) {
                true => (200, JSON, br#"{"ok":true}"#.to_vec()),
                false => (404, JSON, br#"{"error":"no such pane"}"#.to_vec()),
            },
            Err(_) => (400, JSON, br#"{"error":"bad command"}"#.to_vec()),
        },
        _ => (404, JSON, br#"{"error":"not found"}"#.to_vec()),
    }
}

fn forbidden() -> Reply {
    (403, JSON, br#"{"error":"forbidden"}"#.to_vec())
}

/// Exchange a pairing code for a token
fn pair(req: &http::Request, shared: &Shared) -> Reply {
    #[derive(Deserialize)]
    struct Body {
        code: String,
    }
    let Ok(body) = serde_json::from_slice::<Body>(&req.body) else {
        return (400, JSON, br#"{"error":"bad request"}"#.to_vec());
    };
    let _gate = shared.gate.read().unwrap_or_else(|e| e.into_inner());
    if shared.closed.load(Ordering::SeqCst) {
        return forbidden();
    }
    let result = shared.pairing.lock().unwrap().check(&body.code);
    match result {
        PairResult::Ok => (200, JSON, serde_json::to_vec(&serde_json::json!({ "token": shared.token })).unwrap_or_default()),
        PairResult::Wrong(left) => (403, JSON, serde_json::to_vec(&serde_json::json!({ "error": "wrong code", "left": left })).unwrap_or_default()),
        PairResult::Locked(d) => {
            (429, JSON, serde_json::to_vec(&serde_json::json!({ "error": "locked", "retry": d.as_secs().max(1) })).unwrap_or_default())
        }
    }
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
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

    /// Send a raw HTTP request (over TLS) and read the whole response
    pub fn request(addr: SocketAddr, raw: &str) -> io::Result<String> {
        let mut s = connect(addr)?;
        s.write_all(raw.as_bytes())?;
        read_all(&mut s)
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

    /// App for tests: records received commands, has only pane 7
    #[derive(Default)]
    struct FakeHost {
        got: Mutex<Vec<Command>>,
        asked: Mutex<Vec<Option<u64>>>,
    }

    impl Host for FakeHost {
        fn snapshot(&self, pane: Option<u64>) -> Snapshot {
            self.asked.lock().unwrap().push(pane);
            Snapshot {
                panes: vec![PaneInfo { id: 7, tab: 1, title: "proj".into(), status: "busy", label: "执行中", active: true, claude: true }],
                screen_pane: Some(7),
                screen: "hello".into(),
            }
        }
        fn execute(&self, command: Command) -> bool {
            let ok = matches!(command, Command::Text { pane: 7, .. } | Command::Key { pane: 7, .. } | Command::Focus { pane: 7 });
            self.got.lock().unwrap().push(command);
            ok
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

    fn start(token: &str, host: Arc<dyn Host>) -> Server {
        let tls = tls::generate(&[Ipv4Addr::LOCALHOST]).unwrap().server_config().unwrap();
        Server::start(Ipv4Addr::LOCALHOST, 0, token, host, tls).unwrap()
    }

    #[test]
    fn tokens_are_random_hex() {
        let (a, b) = (new_token(), new_token());
        assert_eq!(a.len(), 32);
        assert!(a.chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(a, b);
    }

    #[test]
    fn qr_encodes_pairing_url() {
        let token = new_token();
        let url = pairing_url(Ipv4Addr::new(192, 168, 1, 23), DEFAULT_PORT, &token);
        // The token is after #, so it isn't sent to the server with the request
        assert_eq!(url, format!("https://192.168.1.23:{DEFAULT_PORT}/#t={token}"));
        let (w, cells) = qr_matrix(&url).unwrap();
        assert_eq!(cells.len(), w * w);
        assert!(cells.iter().any(|c| *c));
    }

    #[test]
    fn keys_follow_cursor_mode() {
        assert_eq!(Key::Up.bytes(false), b"\x1b[A");
        assert_eq!(Key::Up.bytes(true), b"\x1bOA");
        assert_eq!(Key::Enter.bytes(true), b"\r");
    }

    #[test]
    fn commands_parse_from_json() {
        let c: Command = serde_json::from_str(r#"{"type":"text","pane":3,"text":"hi","enter":true}"#).unwrap();
        assert_eq!(c, Command::Text { pane: 3, text: "hi".into(), enter: true });
        let k: Command = serde_json::from_str(r#"{"type":"key","pane":1,"key":"shift-tab"}"#).unwrap();
        assert_eq!(k, Command::Key { pane: 1, key: Key::ShiftTab });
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
        let token = new_token();
        let host = Arc::new(FakeHost::default());
        let server = start(&token, host.clone());
        let port = server.port();

        // The page itself can be opened (asks for the pairing code), but contains no token
        let page = request(port, "GET / HTTP/1.1\r\nHost: x\r\n\r\n");
        assert!(page.starts_with("HTTP/1.1 200"), "{page}");
        assert!(!page.contains(&token));
        let wrong = request(port, "GET /api/state?t=0000000000000000ffffffffffffffff HTTP/1.1\r\n\r\n");
        assert!(wrong.starts_with("HTTP/1.1 403"));
        let body = r#"{"type":"text","pane":1,"text":"rm -rf ~","enter":true}"#;
        let post = request(port, &format!("POST /api/command HTTP/1.1\r\nContent-Length: {}\r\n\r\n{body}", body.len()));
        assert!(post.starts_with("HTTP/1.1 403"));
        assert!(host.got.lock().unwrap().is_empty());
        assert!(host.asked.lock().unwrap().is_empty());
        assert!(server.clients().is_empty());
    }

    fn pair_with(port: u16, code: &str) -> String {
        let body = format!(r#"{{"code":"{code}"}}"#);
        request(port, &format!("POST /api/pair HTTP/1.1\r\nContent-Length: {}\r\n\r\n{body}", body.len()))
    }

    #[test]
    fn codes_are_six_digits() {
        let c = new_code();
        assert_eq!(c.len(), 6);
        assert!(c.chars().all(|c| c.is_ascii_digit()));
    }

    #[test]
    fn pairing_code_trades_for_token_once() {
        let token = new_token();
        let server = start(&token, Arc::new(FakeHost::default()));
        let PairingCode::Code(code) = server.pairing_code() else { panic!("不该一开始就锁住") };

        let spaced = format!("{} {}", &code[..3], &code[3..]);
        let ok = pair_with(server.port(), &spaced);
        assert!(ok.starts_with("HTTP/1.1 200"), "{ok}");
        assert!(ok.contains(&token));

        // One use per code: rotated after use
        let PairingCode::Code(next) = server.pairing_code() else { panic!() };
        assert_ne!(next, code);
        let again = pair_with(server.port(), &code);
        assert!(again.starts_with("HTTP/1.1 403") && !again.contains(&token), "{again}");
    }

    #[test]
    fn wrong_codes_lock_pairing_and_rotate_code() {
        let token = new_token();
        let server = start(&token, Arc::new(FakeHost::default()));
        let PairingCode::Code(code) = server.pairing_code() else { panic!() };
        let wrong = if code == "000000" { "111111" } else { "000000" };
        for left in (1..MAX_CODE_FAILURES).rev() {
            let r = pair_with(server.port(), wrong);
            assert!(r.starts_with("HTTP/1.1 403") && r.contains(&format!(r#""left":{left}"#)), "{r}");
        }
        let r = pair_with(server.port(), wrong);
        assert!(r.contains("locked"), "{r}");
        assert!(matches!(server.pairing_code(), PairingCode::Locked(_)));
        // While locked, even the old correct code is rejected
        let r = pair_with(server.port(), &code);
        assert!(!r.contains(&token), "{r}");
    }

    #[test]
    fn delivers_commands_and_snapshots_with_token() {
        let token = new_token();
        let host = Arc::new(FakeHost::default());
        let server = start(&token, host.clone());
        let port = server.port();

        let page = request(port, "GET / HTTP/1.1\r\n\r\n");
        assert!(page.starts_with("HTTP/1.1 200"));
        assert!(page.contains("<html"));
        // A token in the URL is no longer accepted (request headers only)
        let in_query = request(port, &format!("GET /api/state?t={token} HTTP/1.1\r\n\r\n"));
        assert!(in_query.starts_with("HTTP/1.1 403"), "{in_query}");

        let state = request(port, &format!("GET /api/state?pane=7 HTTP/1.1\r\nX-VG-Token: {token}\r\n\r\n"));
        assert!(state.starts_with("HTTP/1.1 200"));
        assert!(state.contains(r#""title":"proj""#) && state.contains(r#""screen":"hello""#), "{state}");
        assert_eq!(*host.asked.lock().unwrap(), [Some(7)]);
        assert_eq!(server.clients().len(), 1);

        let body = r#"{"type":"text","pane":7,"text":"你好","enter":false}"#;
        let post = request(
            port,
            &format!("POST /api/command HTTP/1.1\r\nX-VG-Token: {token}\r\nContent-Length: {}\r\n\r\n{body}", body.len()),
        );
        assert!(post.starts_with("HTTP/1.1 200"), "{post}");
        assert_eq!(host.got.lock().unwrap()[0], Command::Text { pane: 7, text: "你好".into(), enter: false });

        let body = r#"{"type":"key","pane":9,"key":"esc"}"#;
        let missing = request(
            port,
            &format!("POST /api/command HTTP/1.1\r\nX-VG-Token: {token}\r\nContent-Length: {}\r\n\r\n{body}", body.len()),
        );
        assert!(missing.starts_with("HTTP/1.1 404"), "{missing}");
    }

    #[test]
    fn plain_http_only_redirects() {
        let token = new_token();
        let host = Arc::new(FakeHost::default());
        let server = start(&token, host.clone());
        let port = server.port();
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
        assert!(host.got.lock().unwrap().is_empty() && host.asked.lock().unwrap().is_empty());
    }

    #[test]
    fn listens_only_on_the_given_address() {
        let server = start(&new_token(), Arc::new(FakeHost::default()));
        assert_eq!(server.ip(), IpAddr::from(Ipv4Addr::LOCALHOST));
        let tls = tls::generate(&[]).unwrap().server_config().unwrap();
        assert!(Server::start(Ipv4Addr::UNSPECIFIED, 0, &new_token(), Arc::new(FakeHost::default()), tls).is_err());
    }

    /// Connections that were already open before the server stopped (link revoked) but hadn't finished sending the request: can't execute even after finishing
    #[test]
    fn requests_in_flight_are_refused_after_stop() {
        let token = new_token();
        let host = Arc::new(FakeHost::default());
        let server = start(&token, host.clone());
        let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, server.port()));
        let body = r#"{"type":"text","pane":7,"text":"rm -rf ~","enter":true}"#;
        let raw = format!("POST /api/command HTTP/1.1\r\nX-VG-Token: {token}\r\nContent-Length: {}\r\n\r\n{body}", body.len());
        // Handshake and send the request headers first; send the body only after the server stops
        let (head, tail) = raw.split_at(raw.len() - body.len());
        let mut conn = test_client::connect(addr).unwrap();
        conn.write_all(head.as_bytes()).unwrap();
        conn.flush().unwrap();
        std::thread::sleep(Duration::from_millis(300));
        drop(server);
        conn.write_all(tail.as_bytes()).unwrap();
        let reply = test_client::read_all(&mut conn).unwrap();
        assert!(!reply.starts_with("HTTP/1.1 200"), "{reply}");
        assert!(host.got.lock().unwrap().is_empty(), "作废之后不该再执行");
    }
}
