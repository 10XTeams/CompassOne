//! The App side of phone input: hands panes to the `vg-remote` server thread.
//!
//! The pane list (titles, order, which pane is active) is refreshed by the UI thread every frame; reading status lights, reading the screen and writing input are all done
//! directly on the server thread via [`PaneHandle`] without waiting for a repaint - when you're away from the Mac the window is likely in the background or even locked, so the UI thread can't be relied on.

use std::net::Ipv4Addr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use vg_core::SessionStatus;
use vg_remote::{Command, Host, PaneInfo, Server, Snapshot};

use crate::terminal::session::PaneHandle;

/// Number of screen lines shown on the phone
const SCREEN_LINES: usize = 80;
/// Press Return a moment after writing the text: claude treats a Return right after a big chunk of input as a newline inside a paste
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
    /// "在 Mac 上切过去" (Switch to it on the Mac) was tapped on the phone; waiting for the UI thread to handle it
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
                    // Multi-line text is handled as a paste so the shell doesn't execute each line on the spot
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

/// How long to wait before retrying when the server failed to start
const RETRY_AFTER: Duration = Duration::from_secs(3);

/// Token, listen address and port the server uses: restart the server if any of them changes
type Want = (String, Ipv4Addr, u16);

/// Runtime state of "phone input"
pub(crate) struct Remote {
    pub host: Arc<RemoteHost>,
    pub server: Option<Server>,
    /// Why the server couldn't start (port in use, etc.)
    pub error: Option<String>,
    running: Option<Want>,
    /// Settings and time of the last failed start: retry after a while, recovering by itself once the port frees up
    failed: Option<(Want, Instant)>,
    /// Local LAN addresses (refreshed every two seconds) and the one the user picked; if none picked or it's gone, use the first
    addrs: Vec<(String, Ipv4Addr)>,
    addrs_at: Option<Instant>,
    pub addr_choice: Option<Ipv4Addr>,
    /// HTTPS certificate; regenerated when the address changes and isn't in the certificate
    identity: Option<vg_remote::tls::Identity>,
    /// For tests: listen only on 127.0.0.1, keep the certificate in memory only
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
        // On drop it waits for in-flight commands to finish; requests arriving after that are rejected
        self.server = None;
        self.running = None;
    }

    /// Keep the server in line with the settings: stop if off or no LAN address; restart if on and the token / address / port changed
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
        // Stop the old one first to free the port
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

    /// The UI language changed: if the server isn't up, clear the error in the old language, retry next frame and rewrite it in the new language
    pub fn relocalize(&mut self) {
        if self.failed.take().is_some() {
            self.error = None;
            self.host.ctx.request_repaint();
        }
    }

    /// The certificate must cover `ip`; other local LAN addresses are included too, so switching addresses doesn't need a new certificate each time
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

    /// The address in the QR code, which is also the address the server listens on
    pub fn chosen_ip(&mut self) -> Option<Ipv4Addr> {
        let choice = self.addr_choice;
        let addrs = self.addresses();
        choice.filter(|c| addrs.iter().any(|(_, a)| a == c)).or_else(|| addrs.first().map(|(_, a)| *a))
    }
}
