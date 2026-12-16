//! Remote: one HTTPS listener on the LAN for both front ends, the web page (any browser) and CompassOne Client.
//!
//! ```text
//! browser ──HTTPS (no ALPN / http/1.1)──> HTTP handler ──[`Host`]──> panes      (polling, token header per device)
//! client  ──TLS, ALPN "compassone-link"──> vg_link Hub (frames: pane list, screens, input, agent requests)
//! ```
//!
//! Uses only std threads and blocking IO; no async runtime. The web page polls `/api/state` once a second.
//! Reading state and writing input both happen directly on the connection thread via [`Host`], without waiting for the
//! App to repaint: works even when the Mac is locked or the window is minimized.
//!
//! Security constraints: every device pairs with the app-wide 8-character code (`vg_link::devices`) and gets its own
//! token, revocable one by one; no third-party servers. Listens only on the address the caller picked, never on 0.0.0.0.
//! TLS uses a self-signed certificate (see [`tls`]): stops passive sniffing, but on the web page not an active
//! man-in-the-middle; the UI must say so. Plain HTTP on the same port only gets a 301 redirect to https.

mod http;
mod net;
pub mod tls;

use std::collections::HashMap;
use std::io::{self, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use vg_core::i18n::t;
use vg_link::devices::{Devices, Kind, PairError};
use vg_link::server::HubHandle;

pub use net::lan_addresses;
/// HTTPS configuration (see [`tls::Identity::server_config`])
pub use rustls::ServerConfig as TlsConfig;

/// Default port (web page and clients). Avoids 5000 / 7000 (taken by the macOS AirPlay receiver)
pub const DEFAULT_PORT: u16 = vg_link::DEFAULT_PORT;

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

/// Devices that polled within this window count as "connected"
const WEB_TTL: Duration = Duration::from_secs(6);

struct Shared {
    /// Server has stopped (feature turned off, address changed): reject any requests still in flight
    closed: AtomicBool,
    devices: Arc<Devices>,
    host: Arc<dyn Host>,
    hub: Option<HubHandle>,
    /// Web device id → (last request, from where)
    seen: Mutex<HashMap<String, (Instant, IpAddr)>>,
}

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
        host: Arc<dyn Host>,
        hub: Option<HubHandle>,
    ) -> io::Result<Server> {
        if ip.is_unspecified() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "0.0.0.0"));
        }
        let listener = TcpListener::bind(SocketAddr::from((ip, port)))?;
        let addr = listener.local_addr()?;
        // Polled accept: stopping never depends on a wake-up connection (the address may be gone after a network change)
        listener.set_nonblocking(true)?;
        let shared = Arc::new(Shared { closed: AtomicBool::new(false), devices, host, hub, seen: Mutex::new(HashMap::new()) });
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
/// TLS handshake / request read timeout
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

fn handle(mut stream: TcpStream, shared: &Shared, tls: Arc<rustls::ServerConfig>) -> io::Result<()> {
    stream.set_read_timeout(Some(IO_TIMEOUT))?;
    stream.set_write_timeout(Some(IO_TIMEOUT))?;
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
    let req = match http::read_request(&mut tls) {
        Ok(r) => r,
        Err(e) => {
            let _ = http::respond(&mut tls, 400, "text/plain; charset=utf-8", b"bad request");
            return Err(e);
        }
    };
    let (status, kind, body) = route(&req, peer, shared);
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
    // Hold the guard until done reading/writing panes: revoking / stopping waits for this one, and everything after is refused.
    // The token is only accepted from request headers: one in the URL ends up in browser history, screenshots, and copied links
    let _guard = shared.devices.guard();
    let device = req.header("x-vg-token").and_then(|t| shared.devices.authenticate(t, Kind::Web));
    let Some(device) = device.filter(|_| !shared.closed.load(Ordering::SeqCst)) else {
        return forbidden();
    };
    shared.seen.lock().unwrap().insert(device.id, (Instant::now(), peer));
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
    use vg_link::devices::Code;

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

    fn start(devices: &Arc<Devices>, host: Arc<dyn Host>) -> Server {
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
        let devices = Arc::new(Devices::in_memory());
        let host = Arc::new(FakeHost::default());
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
        assert!(host.got.lock().unwrap().is_empty());
        assert!(host.asked.lock().unwrap().is_empty());
        assert!(server.web_seen().is_empty());
    }

    #[test]
    fn pairing_gives_each_browser_its_own_token() {
        let devices = Arc::new(Devices::in_memory());
        let server = start(&devices, Arc::new(FakeHost::default()));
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
        let server = start(&devices, Arc::new(FakeHost::default()));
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
        let host = Arc::new(FakeHost::default());
        let server = start(&devices, host.clone());
        let port = server.port();
        let token = token_of(&pair_with(port, &code(&devices), "t"));

        // A token in the URL is not accepted (request headers only)
        let in_query = request(port, &format!("GET /api/state?t={token} HTTP/1.1\r\n\r\n"));
        assert!(in_query.starts_with("HTTP/1.1 403"), "{in_query}");

        let state = request(port, &format!("GET /api/state?pane=7 HTTP/1.1\r\nX-VG-Token: {token}\r\n\r\n"));
        assert!(state.starts_with("HTTP/1.1 200"));
        assert!(state.contains(r#""title":"proj""#) && state.contains(r#""screen":"hello""#), "{state}");
        assert_eq!(*host.asked.lock().unwrap(), [Some(7)]);
        assert_eq!(server.web_seen().len(), 1);

        let body = r#"{"type":"text","pane":7,"text":"你好","enter":false}"#;
        let post = request(port, &format!("POST /api/command HTTP/1.1\r\nX-VG-Token: {token}\r\nContent-Length: {}\r\n\r\n{body}", body.len()));
        assert!(post.starts_with("HTTP/1.1 200"), "{post}");
        assert_eq!(host.got.lock().unwrap()[0], Command::Text { pane: 7, text: "你好".into(), enter: false });

        let body = r#"{"type":"key","pane":9,"key":"esc"}"#;
        let missing = request(port, &format!("POST /api/command HTTP/1.1\r\nX-VG-Token: {token}\r\nContent-Length: {}\r\n\r\n{body}", body.len()));
        assert!(missing.starts_with("HTTP/1.1 404"), "{missing}");
    }

    #[test]
    fn plain_http_only_redirects() {
        let devices = Arc::new(Devices::in_memory());
        let host = Arc::new(FakeHost::default());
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
        assert!(host.got.lock().unwrap().is_empty() && host.asked.lock().unwrap().is_empty());
    }

    #[test]
    fn listens_only_on_the_given_address() {
        let devices = Arc::new(Devices::in_memory());
        let server = start(&devices, Arc::new(FakeHost::default()));
        assert_eq!(server.ip(), IpAddr::from(Ipv4Addr::LOCALHOST));
        let tls = tls::generate(&[]).unwrap().server_config().unwrap();
        assert!(Server::start(Ipv4Addr::UNSPECIFIED, 0, tls, devices, Arc::new(FakeHost::default()), None).is_err());
    }

    /// Connections that were already open before the device was revoked / the server stopped, but hadn't finished
    /// sending the request: can't execute even after finishing
    #[test]
    fn requests_in_flight_are_refused_after_revoke_or_stop() {
        for stop in [false, true] {
            let devices = Arc::new(Devices::in_memory());
            let host = Arc::new(FakeHost::default());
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
            assert!(host.got.lock().unwrap().is_empty(), "作废之后不该再执行");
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
                vec![LinkPane { id: 1, tab: 1, title: "p".into(), status: "normal".into(), active: true, executor: false }]
            }
        }

        let devices = Arc::new(Devices::in_memory());
        let id = tls::generate(&[]).unwrap();
        let hub = vg_link::server::Hub::new(devices.clone(), vg_link::pair::fingerprint(&id.cert), Arc::new(OnePane)).unwrap();
        let server =
            Server::start(Ipv4Addr::LOCALHOST, 0, id.server_config().unwrap(), devices.clone(), Arc::new(FakeHost::default()), Some(hub.handle()))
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
