//! 手机输入的 App 一侧:把窗格交给 `vg-remote` 的服务线程。
//!
//! 窗格列表(标题、顺序、谁是活动窗格)由 UI 线程每帧刷新;读状态灯、读屏幕、写输入都在服务线程里
//! 经 [`PaneHandle`] 直接做,不等重绘 —— 人不在 Mac 前时窗口多半在后台甚至锁屏,不能指望 UI 线程。

use std::net::Ipv4Addr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use vg_core::SessionStatus;
use vg_remote::{Command, Host, PaneInfo, Server, Snapshot};

use crate::terminal::session::PaneHandle;

/// 手机上看到的屏幕行数
const SCREEN_LINES: usize = 80;
/// 文字写进去之后隔一会儿再回车:claude 会把紧跟在一大段输入后面的回车当成粘贴里的换行
const ENTER_DELAY: Duration = Duration::from_millis(120);

pub(crate) struct Entry {
    pub id: u64,
    pub tab: usize,
    pub title: String,
    pub active: bool,
    pub handle: PaneHandle,
}

pub(crate) struct RemoteHost {
    panes: Mutex<Vec<Entry>>,
    /// 手机上点了「在 Mac 上切过去」,等 UI 线程处理
    focus: Mutex<Option<u64>>,
    ctx: egui::Context,
}

impl RemoteHost {
    fn new(ctx: egui::Context) -> RemoteHost {
        RemoteHost { panes: Mutex::new(Vec::new()), focus: Mutex::new(None), ctx }
    }

    pub fn set_panes(&self, panes: Vec<Entry>) {
        *self.panes.lock().unwrap() = panes;
    }

    pub fn take_focus(&self) -> Option<u64> {
        self.focus.lock().unwrap().take()
    }

    fn handle(&self, pane: u64) -> Option<PaneHandle> {
        self.panes.lock().unwrap().iter().find(|e| e.id == pane).map(|e| e.handle.clone())
    }
}

fn status_name(s: SessionStatus) -> &'static str {
    match s {
        SessionStatus::Normal => "normal",
        SessionStatus::Busy => "busy",
        SessionStatus::Done => "done",
        SessionStatus::Waiting => "waiting",
    }
}

impl Host for RemoteHost {
    fn snapshot(&self, pane: Option<u64>) -> Snapshot {
        let list = self.panes.lock().unwrap();
        let panes = list
            .iter()
            .map(|e| {
                let status = e.handle.shared.status();
                PaneInfo {
                    id: e.id,
                    tab: e.tab,
                    title: e.title.clone(),
                    status: status_name(status),
                    label: status.label(),
                    active: e.active,
                    claude: e.handle.shared.usage().is_some(),
                }
            })
            .collect();
        let shown = pane.and_then(|id| list.iter().find(|e| e.id == id)).or_else(|| list.iter().find(|e| e.active));
        let (screen_pane, screen) = match shown {
            Some(e) => (Some(e.id), e.handle.screen_tail(SCREEN_LINES)),
            None => (None, String::new()),
        };
        Snapshot { panes, screen_pane, screen }
    }

    fn execute(&self, command: Command) -> bool {
        match command {
            Command::Text { pane, text, enter } => {
                let Some(h) = self.handle(pane) else { return false };
                if !text.is_empty() {
                    // 多行按粘贴处理,免得每一行都被 shell 当场执行
                    if text.contains('\n') {
                        h.paste(&text);
                    } else {
                        h.type_text(&text);
                    }
                    if enter {
                        std::thread::sleep(ENTER_DELAY);
                    }
                }
                if enter {
                    h.write(&b"\r"[..]);
                }
            }
            Command::Key { pane, key } => {
                let Some(h) = self.handle(pane) else { return false };
                h.write(key.bytes(h.app_cursor()).to_vec());
            }
            Command::Focus { pane } => {
                if self.handle(pane).is_none() {
                    return false;
                }
                *self.focus.lock().unwrap() = Some(pane);
            }
        }
        self.ctx.request_repaint();
        true
    }
}

/// 服务没起来时隔多久重试
const RETRY_AFTER: Duration = Duration::from_secs(3);

/// 服务要用的 token、监听地址、端口:任何一项变了就重启服务
type Want = (String, Ipv4Addr, u16);

/// 「手机输入」的运行状态
pub(crate) struct Remote {
    pub host: Arc<RemoteHost>,
    pub server: Option<Server>,
    /// 服务起不来的原因(端口被占用等)
    pub error: Option<String>,
    running: Option<Want>,
    /// 上次没起来的设置和时间:隔一会儿再试,端口空出来后自己恢复
    failed: Option<(Want, Instant)>,
    /// 本机局域网地址(两秒刷新一次)与用户选的那个;没选或选的不在了就用第一个
    addrs: Vec<(String, Ipv4Addr)>,
    addrs_at: Option<Instant>,
    pub addr_choice: Option<Ipv4Addr>,
    /// HTTPS 证书;换了地址且不在证书里时重新生成
    identity: Option<vg_remote::tls::Identity>,
    /// 测试用:只在 127.0.0.1 上监听,证书只放内存
    pub loopback_only: bool,
}

impl Remote {
    pub fn new(ctx: egui::Context) -> Remote {
        Remote {
            host: Arc::new(RemoteHost::new(ctx)),
            server: None,
            error: None,
            running: None,
            failed: None,
            addrs: Vec::new(),
            addrs_at: None,
            addr_choice: None,
            identity: None,
            loopback_only: false,
        }
    }

    fn stop(&mut self) {
        // drop 时会等正在执行的指令做完,之后到的请求都被拒绝
        self.server = None;
        self.running = None;
    }

    /// 让服务和设置一致:关着或没有局域网地址就停;开着且 token / 地址 / 端口变了就重启
    pub fn apply(&mut self, enabled: bool, token: &str, port: u16) {
        let ip = if self.loopback_only { Some(Ipv4Addr::LOCALHOST) } else { self.chosen_ip() };
        let (true, Some(ip)) = (enabled, ip) else {
            self.stop();
            self.failed = None;
            self.error = None;
            return;
        };
        let want = (token.to_string(), ip, port);
        if self.running.as_ref() == Some(&want) {
            return;
        }
        if self.failed.as_ref().is_some_and(|(w, at)| *w == want && at.elapsed() < RETRY_AFTER) {
            return;
        }
        // 先停旧的,释放端口
        self.stop();
        match self.tls_for(ip).and_then(|tls| Server::start(ip, port, token, self.host.clone(), tls)) {
            Ok(s) => {
                self.server = Some(s);
                self.running = Some(want);
                self.failed = None;
                self.error = None;
            }
            Err(e) => {
                self.error = Some(if e.kind() == std::io::ErrorKind::AddrInUse {
                    vg_core::tr!("端口 {port} 已被占用,换一个端口再试", "Port {port} is already in use. Try another port")
                } else {
                    vg_core::tr!("无法开始监听 {ip}:{e}", "Couldn't start listening on {ip}: {e}")
                });
                self.failed = Some((want, Instant::now()));
                self.host.ctx.request_repaint_after(RETRY_AFTER);
            }
        }
    }

    /// 切了界面语言:没起来的话清掉旧语言的报错,下一帧立即重试并用新语言重写
    pub fn relocalize(&mut self) {
        if self.failed.take().is_some() {
            self.error = None;
            self.host.ctx.request_repaint();
        }
    }

    /// 证书要覆盖 `ip`;顺带把本机其他局域网地址也放进去,切地址时不用每次换证书
    fn tls_for(&mut self, ip: Ipv4Addr) -> std::io::Result<Arc<vg_remote::TlsConfig>> {
        if !self.identity.as_ref().is_some_and(|id| id.covers(ip)) {
            let mut ips: Vec<Ipv4Addr> = self.addrs.iter().map(|(_, a)| *a).collect();
            if !ips.contains(&ip) {
                ips.push(ip);
            }
            self.identity = Some(if self.loopback_only {
                vg_remote::tls::generate(&ips)?
            } else {
                vg_remote::tls::load_or_create(&vg_core::paths::config_dir(), &ips)?
            });
        }
        self.identity.as_ref().expect("just set").server_config()
    }

    pub fn addresses(&mut self) -> &[(String, Ipv4Addr)] {
        if self.addrs_at.is_none_or(|t| t.elapsed() > Duration::from_secs(2)) {
            self.addrs = vg_remote::lan_addresses();
            self.addrs_at = Some(Instant::now());
        }
        &self.addrs
    }

    /// 二维码上的、也是服务监听的地址
    pub fn chosen_ip(&mut self) -> Option<Ipv4Addr> {
        let choice = self.addr_choice;
        let addrs = self.addresses();
        choice.filter(|c| addrs.iter().any(|(_, a)| a == c)).or_else(|| addrs.first().map(|(_, a)| *a))
    }
}
