//! 手机输入:在局域网里开一个小型 HTTP 服务,手机扫码打开网页后,向 Mac 上的窗格发文字和按键、看窗格状态与屏幕。
//!
//! ```text
//! 手机浏览器 ──HTTP(局域网,带 token)──> 服务线程 ──channel──> App 主循环 ──> session.write() ──> 窗格
//!           <──── 窗格列表 / 状态灯 / 屏幕文本(App 每帧发布的快照)────
//! ```
//!
//! 只用标准库线程和阻塞 IO,不引入异步运行时。网页每秒轮询一次 `/api/state`。
//! 读状态、写输入都在服务线程里经 [`Host`] 直接完成,不等 App 重绘:Mac 锁屏、窗口最小化时照样能用。
//!
//! 安全约束:没有 token 一律拒绝(没有免认证选项);token 由调用方持久化、可随时作废;
//! 不经任何第三方服务器。明文 HTTP 下同网段可嗅探,界面上要写明。

mod http;
mod net;

use std::collections::HashMap;
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use vg_core::i18n::t;

pub use net::lan_addresses;

/// 默认端口。避开 5000 / 7000(macOS 隔空播放接收占用)
pub const DEFAULT_PORT: u16 = 8787;
/// 最近这么久内轮询过的设备算「已连接」
const CLIENT_TTL: Duration = Duration::from_secs(6);
/// 验证码连错这么多次就换一个,并暂停验证一阵:6 位数字靠猜在局域网里也猜不完
const MAX_CODE_FAILURES: u32 = 5;
/// 连错之后暂停验证多久
const CODE_LOCKOUT: Duration = Duration::from_secs(60);

/// 窗格在网页上的样子
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct PaneInfo {
    pub id: u64,
    /// 第几个标签页(从 1 开始)
    pub tab: usize,
    pub title: String,
    /// `normal` / `busy` / `done` / `waiting`
    pub status: &'static str,
    /// 状态的中文说明
    pub label: &'static str,
    /// Mac 上当前持有焦点的窗格
    pub active: bool,
    /// 窗格里正在跑 claude
    pub claude: bool,
}

/// 发给网页的快照
#[derive(Debug, Clone, Default, Serialize)]
pub struct Snapshot {
    pub panes: Vec<PaneInfo>,
    /// `screen` 对应的窗格
    pub screen_pane: Option<u64>,
    /// 网页正看着的那个窗格屏幕上的文字(可见区域,去掉末尾空行)
    pub screen: String,
}

/// 可以从手机发来的按键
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
    /// 写进 PTY 的字节。`app_cursor`:程序开着应用光标模式(方向键发 `ESC O x`)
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

/// 网页发来的指令
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum Command {
    /// 把文字输入到窗格;`enter` 为 true 时随后回车
    Text { pane: u64, text: String, enter: bool },
    Key { pane: u64, key: Key },
    /// 在 Mac 上切到这个窗格
    Focus { pane: u64 },
}

/// App 一侧:服务线程通过它读窗格、写输入。会在多个连接线程里同时调用
pub trait Host: Send + Sync + 'static {
    /// 当前的窗格列表,以及 `pane`(None 时为 Mac 上的活动窗格)的屏幕
    fn snapshot(&self, pane: Option<u64>) -> Snapshot;
    /// 执行一条指令;窗格不存在时返回 false
    fn execute(&self, command: Command) -> bool;
}

struct Shared {
    token: String,
    clients: Mutex<HashMap<IpAddr, Instant>>,
    pairing: Mutex<Pairing>,
    host: Arc<dyn Host>,
}

/// 验证码配对:网页上输入电脑上显示的 6 位数字,换到 token。只在内存里,服务重启就换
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

    /// 核对验证码。对了就换一个新码(一码一用);错满次数就换码并暂停验证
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
    /// 还剩几次机会
    Wrong(u32),
    Locked(Duration),
}

/// 电脑上显示的验证码状态
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PairingCode {
    Code(String),
    /// 连错太多次,暂停验证;还要等这么久
    Locked(Duration),
}

/// 运行中的服务;drop 时停止监听
pub struct Server {
    shared: Arc<Shared>,
    stop: Arc<AtomicBool>,
    port: u16,
    thread: Option<JoinHandle<()>>,
}

impl Server {
    /// 在 `0.0.0.0:port` 上开始监听(`port` 为 0 时由系统挑一个)
    pub fn start(port: u16, token: &str, host: Arc<dyn Host>) -> io::Result<Server> {
        if token.len() < 16 {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, t("token 太短", "Token is too short")));
        }
        let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::UNSPECIFIED, port)))?;
        let port = listener.local_addr()?.port();
        let shared = Arc::new(Shared {
            token: token.to_string(),
            clients: Mutex::new(HashMap::new()),
            pairing: Mutex::new(Pairing::new()),
            host,
        });
        let stop = Arc::new(AtomicBool::new(false));
        let thread = {
            let (shared, stop) = (shared.clone(), stop.clone());
            std::thread::Builder::new().name("vg-remote".into()).spawn(move || accept_loop(listener, shared, stop))?
        };
        Ok(Server { shared, stop, port, thread: Some(thread) })
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    /// 网页上要输入的验证码
    pub fn pairing_code(&self) -> PairingCode {
        let p = self.shared.pairing.lock().unwrap();
        match p.locked() {
            Some(left) => PairingCode::Locked(left),
            None => PairingCode::Code(p.code.clone()),
        }
    }

    /// 换一个验证码(旧码立即失效)
    pub fn renew_code(&self) {
        let mut p = self.shared.pairing.lock().unwrap();
        let locked_until = p.locked_until;
        *p = Pairing { locked_until, ..Pairing::new() };
    }

    /// 最近轮询过的设备地址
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
        self.stop.store(true, Ordering::Relaxed);
        // accept 是阻塞的:连自己一下把它叫醒
        let _ = TcpStream::connect_timeout(&SocketAddr::from((Ipv4Addr::LOCALHOST, self.port)), Duration::from_millis(300));
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// 新 token:128 位随机数的十六进制
pub fn new_token() -> String {
    let mut buf = [0u8; 16];
    if getrandom::fill(&mut buf).is_err() {
        // 系统随机源不可用(几乎不会发生):退回时间 + 地址的散列,仍然不可预测到能用的程度
        use std::hash::{BuildHasher, Hasher};
        for chunk in buf.chunks_mut(8) {
            let mut h = std::collections::hash_map::RandomState::new().build_hasher();
            h.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos());
            chunk.copy_from_slice(&h.finish().to_le_bytes()[..chunk.len()]);
        }
    }
    buf.iter().map(|b| format!("{b:02x}")).collect()
}

/// 6 位数字验证码
fn new_code() -> String {
    let mut buf = [0u8; 4];
    let n = if getrandom::fill(&mut buf).is_ok() {
        u32::from_le_bytes(buf)
    } else {
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().subsec_nanos()
    };
    format!("{:06}", n % 1_000_000)
}

/// 不带 token 的地址:在浏览器里手动输入,再填验证码
pub fn base_url(ip: Ipv4Addr, port: u16) -> String {
    format!("http://{ip}:{port}/")
}

/// 手机扫码打开的地址
pub fn pairing_url(ip: Ipv4Addr, port: u16, token: &str) -> String {
    format!("http://{ip}:{port}/?t={token}")
}

/// 二维码:边长(模块数)与按行展开的深色格子;内容太长编不出来时 None
pub fn qr_matrix(text: &str) -> Option<(usize, Vec<bool>)> {
    let code = qrcode::QrCode::with_error_correction_level(text.as_bytes(), qrcode::EcLevel::M).ok()?;
    let width = code.width();
    let cells = code.to_colors().into_iter().map(|c| c == qrcode::Color::Dark).collect();
    Some((width, cells))
}

/// 同时处理的连接数上限:手机页面只有一两个请求在飞,多出来的直接断开,
/// 免得局域网里有人开一堆空连接把线程耗光(token 校验在读完请求之后)
const MAX_CONNECTIONS: usize = 32;

fn accept_loop(listener: TcpListener, shared: Arc<Shared>, stop: Arc<AtomicBool>) {
    let active = Arc::new(AtomicUsize::new(0));
    for stream in listener.incoming() {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        let Ok(stream) = stream else { continue };
        if active.fetch_add(1, Ordering::AcqRel) >= MAX_CONNECTIONS {
            active.fetch_sub(1, Ordering::AcqRel);
            continue; // stream 在这里 drop,连接关闭
        }
        // 线程结束或没起来(闭包被丢弃)时都会归还名额
        let slot = Slot(active.clone());
        let shared = shared.clone();
        let _ = std::thread::Builder::new().name("vg-remote-conn".into()).spawn(move || {
            let _slot = slot;
            if let Err(e) = handle(stream, &shared) {
                log::debug!("remote: {e}");
            }
        });
    }
}

/// 占着一个连接名额,drop 时归还
struct Slot(Arc<AtomicUsize>);

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

fn handle(mut stream: TcpStream, shared: &Shared) -> io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    stream.set_write_timeout(Some(Duration::from_secs(10)))?;
    let peer = stream.peer_addr()?.ip();
    let req = match http::read_request(&mut stream) {
        Ok(r) => r,
        Err(e) => {
            let _ = http::respond(&mut stream, 400, "text/plain; charset=utf-8", b"bad request");
            return Err(e);
        }
    };
    let token = req.header("x-vg-token").or_else(|| req.query("t"));
    let authorized = token.is_some_and(|t| constant_time_eq(t.as_bytes(), shared.token.as_bytes()));
    let (status, kind, body) = route(&req, authorized, peer, shared);
    http::respond(&mut stream, status, kind, &body)
}

type Reply = (u16, &'static str, Vec<u8>);

const JSON: &str = "application/json; charset=utf-8";
const HTML: &str = "text/html; charset=utf-8";

fn route(req: &http::Request, authorized: bool, peer: IpAddr, shared: &Shared) -> Reply {
    // 页面本身不含任何机密:没有 token 时由页面显示验证码输入框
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
        return (403, JSON, br#"{"error":"forbidden"}"#.to_vec());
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

/// 用验证码换 token
fn pair(req: &http::Request, shared: &Shared) -> Reply {
    #[derive(Deserialize)]
    struct Body {
        code: String,
    }
    let Ok(body) = serde_json::from_slice::<Body>(&req.body) else {
        return (400, JSON, br#"{"error":"bad request"}"#.to_vec());
    };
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

/// 手机网页跟随电脑上的界面语言(不看手机浏览器的语言):只改写 `<html lang>`,
/// 页面 JS 据此二选一显示文案。手机开着时电脑切了语言,刷新页面生效
fn page() -> String {
    if !vg_core::i18n::is_en() {
        return PAGE.to_string();
    }
    PAGE.replacen(r#"<html lang="zh-CN">"#, r#"<html lang="en">"#, 1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};

    /// 测试用的 App:记下收到的指令,只有 7 号窗格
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
        let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
        s.write_all(raw.as_bytes()).unwrap();
        let mut out = String::new();
        s.read_to_string(&mut out).unwrap();
        out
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
        let url = pairing_url(Ipv4Addr::new(192, 168, 1, 23), DEFAULT_PORT, &new_token());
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
        let server = Server::start(0, &token, host.clone()).unwrap();
        let port = server.port();

        // 页面本身可以打开(要输验证码),但不含 token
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
        let server = Server::start(0, &token, Arc::new(FakeHost::default())).unwrap();
        let PairingCode::Code(code) = server.pairing_code() else { panic!("不该一开始就锁住") };

        let spaced = format!("{} {}", &code[..3], &code[3..]);
        let ok = pair_with(server.port(), &spaced);
        assert!(ok.starts_with("HTTP/1.1 200"), "{ok}");
        assert!(ok.contains(&token));

        // 一码一用:用过就换
        let PairingCode::Code(next) = server.pairing_code() else { panic!() };
        assert_ne!(next, code);
        let again = pair_with(server.port(), &code);
        assert!(again.starts_with("HTTP/1.1 403") && !again.contains(&token), "{again}");
    }

    #[test]
    fn wrong_codes_lock_pairing_and_rotate_code() {
        let token = new_token();
        let server = Server::start(0, &token, Arc::new(FakeHost::default())).unwrap();
        let PairingCode::Code(code) = server.pairing_code() else { panic!() };
        let wrong = if code == "000000" { "111111" } else { "000000" };
        for left in (1..MAX_CODE_FAILURES).rev() {
            let r = pair_with(server.port(), wrong);
            assert!(r.starts_with("HTTP/1.1 403") && r.contains(&format!(r#""left":{left}"#)), "{r}");
        }
        let r = pair_with(server.port(), wrong);
        assert!(r.contains("locked"), "{r}");
        assert!(matches!(server.pairing_code(), PairingCode::Locked(_)));
        // 锁住期间连旧的正确码也不认
        let r = pair_with(server.port(), &code);
        assert!(!r.contains(&token), "{r}");
    }

    #[test]
    fn delivers_commands_and_snapshots_with_token() {
        let token = new_token();
        let host = Arc::new(FakeHost::default());
        let server = Server::start(0, &token, host.clone()).unwrap();
        let port = server.port();

        let page = request(port, &format!("GET /?t={token} HTTP/1.1\r\n\r\n"));
        assert!(page.starts_with("HTTP/1.1 200"));
        assert!(page.contains("<html"));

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
}
