//! The App side of Remote: one pane registry ([`AppPanes`]) both front ends read and write through, the shared
//! listener ([`Server`], web page + clients on one port) with the client hub ([`Hub`]) behind it, the paired-device
//! store, and the argument files of panes that have an executor device.
//!
//! The pane list (titles, order, which pane is active) is refreshed by the UI thread every frame; reading status lights,
//! reading the screen and writing input are all done directly on the connection threads via [`PaneHandle`] without
//! waiting for a repaint - when you're away from the Mac the window is likely in the background or even locked, so the
//! UI thread can't be relied on.
//!
//! The listener and the hub run while the feature is on. Executor assignments live in the hub (memory only): they are
//! cleared when the feature is turned off, the pane closes or the App restarts; paired devices persist.

use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use vg_core::{SessionStatus, Theme};
use vg_link::devices::Devices;
use vg_link::server::Hub;
use vg_remote::{Command, Host, PaneInfo, Server, Snapshot};

use crate::terminal::session::PaneHandle;

/// Number of screen lines shown on the web page
const SCREEN_LINES: usize = 80;
/// Press Return a moment after writing the text: claude treats a Return right after a big chunk of input as a newline inside a paste
const ENTER_DELAY: Duration = Duration::from_millis(120);
/// Paired devices, next to settings.json
const DEVICES_FILE: &str = "remote-devices.json";

pub(crate) struct Entry {
    pub id: u64,
    pub tab: usize,
    pub title: String,
    pub active: bool,
    pub handle: PaneHandle,
}

/// The panes the remote front ends may touch
pub(crate) struct AppPanes {
    panes: Mutex<Vec<Entry>>,
    /// "Show on computer" was tapped on the web page; waiting for the UI thread to handle it
    focus: Mutex<Option<u64>>,
    /// Colors for client mirrors
    theme: Mutex<Option<Theme>>,
    ctx: egui::Context,
}

impl AppPanes {
    fn new(ctx: egui::Context) -> AppPanes {
        AppPanes { panes: Mutex::new(Vec::new()), focus: Mutex::new(None), theme: Mutex::new(None), ctx }
    }

    pub fn set_panes(&self, panes: Vec<Entry>, theme: &Theme) {
        *self.panes.lock().unwrap() = panes;
        *self.theme.lock().unwrap() = Some(theme.clone());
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

impl Host for AppPanes {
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

impl vg_link::server::Panes for AppPanes {
    fn write(&self, pane: u64, text: &str, paste: bool) -> bool {
        let Some(h) = self.handle(pane) else { return false };
        if paste {
            h.paste(text);
        } else {
            h.write(text.as_bytes().to_vec());
        }
        true
    }

    fn screen(&self, pane: u64) -> Option<vg_link::proto::Screen> {
        let (h, title) = self.panes.lock().unwrap().iter().find(|e| e.id == pane).map(|e| (e.handle.clone(), e.title.clone()))?;
        let theme = self.theme.lock().unwrap().clone().unwrap_or(Theme::DARK);
        Some(h.link_screen(&theme, &title))
    }

    fn list(&self) -> Vec<vg_link::proto::PaneInfo> {
        self.panes
            .lock()
            .unwrap()
            .iter()
            .map(|e| vg_link::proto::PaneInfo {
                id: e.id,
                tab: e.tab,
                title: e.title.clone(),
                status: status_name(e.handle.shared.status()).into(),
                active: e.active,
                executor: false,
            })
            .collect()
    }
}

/// How long to wait before retrying when the listener failed to start
const RETRY_AFTER: Duration = Duration::from_secs(3);

/// Listen address and port: restart the listener if either changes
type Want = (Ipv4Addr, u16);

/// Runtime state of Remote
pub(crate) struct Remote {
    pub panes: Arc<AppPanes>,
    pub devices: Arc<Devices>,
    /// Client links (runs while the feature is on)
    pub hub: Option<Hub>,
    /// The shared listener
    pub server: Option<Server>,
    /// Local socket for the `compassone mcp` bridges (unix only)
    #[cfg(unix)]
    ipc: Option<vg_link::ipc::IpcServer>,
    /// Why the listener couldn't start (port in use, etc.)
    pub error: Option<String>,
    running: Option<Want>,
    /// Settings and time of the last failed start: retry after a while, recovering by itself once the port frees up
    failed: Option<(Want, Instant)>,
    /// Local LAN addresses (refreshed every two seconds) and the one the user picked; if none picked or it's gone, use the first
    addrs: Vec<(String, Ipv4Addr)>,
    addrs_at: Option<Instant>,
    pub addr_choice: Option<Ipv4Addr>,
    /// TLS identity (stable; re-signed with the same key near expiry)
    identity: Option<vg_remote::tls::Identity>,
    /// For tests: listen only on 127.0.0.1, keep the certificate in memory only
    pub loopback_only: bool,
    /// Argument files for the zsh wrappers of panes with an executor device
    args: crate::link::ArgsFiles,
    /// This instance's bridge socket (handed to every pane's shell)
    pub sock: PathBuf,
}

impl Remote {
    pub fn new(ctx: egui::Context) -> Remote {
        // Tests never touch the user's paired devices
        let devices = if cfg!(test) { Devices::in_memory() } else { Devices::open(&vg_core::paths::config_dir().join(DEVICES_FILE)) };
        let sock = crate::link::new_socket_path();
        Remote {
            panes: Arc::new(AppPanes::new(ctx)),
            devices: Arc::new(devices),
            hub: None,
            server: None,
            #[cfg(unix)]
            ipc: None,
            error: None,
            running: None,
            failed: None,
            addrs: Vec::new(),
            addrs_at: None,
            addr_choice: None,
            identity: None,
            loopback_only: false,
            args: crate::link::ArgsFiles::new(sock.clone()),
            sock,
        }
    }

    /// Stop everything: in-flight web commands and typing finish first, nothing lands afterwards; agent requests fail
    pub fn stop(&mut self) {
        self.server = None;
        #[cfg(unix)]
        {
            self.ipc = None;
        }
        self.hub = None;
        self.running = None;
        self.args.sync(Vec::new());
        // Don't keep closed panes alive through stale handles
        self.panes.panes.lock().unwrap().clear();
    }

    /// Keep the listener in line with the settings: stop if off or no LAN address; (re)start if the address / port changed
    pub fn apply(&mut self, enabled: bool, port: u16) {
        let ip = if self.loopback_only { Some(Ipv4Addr::LOCALHOST) } else { self.chosen_ip() };
        let (true, Some(ip)) = (enabled, ip) else {
            if self.hub.is_some() || self.server.is_some() {
                self.stop();
            }
            self.failed = None;
            self.error = None;
            return;
        };
        // Certificate close to expiry (App left running for months): re-sign it and restart the listener
        if self.identity.as_ref().is_some_and(|id| !id.fresh()) {
            self.identity = None;
            self.running = None;
        }
        let want = (ip, port);
        if self.server.is_some() && self.running == Some(want) {
            return;
        }
        if self.failed.as_ref().is_some_and(|(w, at)| *w == want && at.elapsed() < RETRY_AFTER) {
            return;
        }
        // Stop the old listener first to free the port; the hub (and its clients' executor roles) stays
        self.server = None;
        self.running = None;
        match self.start(ip, port) {
            Ok(()) => {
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
                self.panes.ctx.request_repaint_after(RETRY_AFTER);
            }
        }
    }

    fn start(&mut self, ip: Ipv4Addr, port: u16) -> std::io::Result<()> {
        if self.identity.is_none() {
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
        let identity = self.identity.as_ref().expect("just set");
        if self.hub.is_none() {
            let hub = Hub::new(self.devices.clone(), vg_link::pair::fingerprint(&identity.cert), self.panes.clone())?;
            let ctx = self.panes.ctx.clone();
            hub.set_on_change(move || ctx.request_repaint());
            #[cfg(unix)]
            {
                let _ = std::fs::create_dir_all(vg_core::paths::run_dir());
                self.ipc = Some(vg_link::ipc::IpcServer::start(&self.sock, hub.handle())?);
            }
            self.hub = Some(hub);
        }
        let hub = self.hub.as_ref().map(|h| h.handle());
        self.server = Some(Server::start(ip, port, identity.server_config()?, self.devices.clone(), self.panes.clone(), hub)?);
        Ok(())
    }

    /// The UI language changed: if the listener isn't up, clear the error in the old language, retry next frame and rewrite it in the new language
    pub fn relocalize(&mut self) {
        if self.failed.take().is_some() {
            self.error = None;
            self.panes.ctx.request_repaint();
        }
    }

    pub fn addresses(&mut self) -> &[(String, Ipv4Addr)] {
        if self.addrs_at.is_none_or(|t| t.elapsed() > Duration::from_secs(2)) {
            self.addrs = vg_remote::lan_addresses();
            self.addrs_at = Some(Instant::now());
        }
        &self.addrs
    }

    /// The address in the QR code, which is also the address the listener uses
    pub fn chosen_ip(&mut self) -> Option<Ipv4Addr> {
        let choice = self.addr_choice;
        let addrs = self.addresses();
        choice.filter(|c| addrs.iter().any(|(_, a)| a == c)).or_else(|| addrs.first().map(|(_, a)| *a))
    }

    /// Any device (web page or client) connected right now
    pub fn any_connected(&self) -> bool {
        self.hub.as_ref().is_some_and(|h| h.any_connected()) || self.server.as_ref().is_some_and(|s| !s.web_seen().is_empty())
    }

    /// Whether `device` is connected right now, and from where
    pub fn device_peer(&self, device: &str) -> Option<std::net::IpAddr> {
        if let Some(peer) = self.hub.as_ref().and_then(|h| h.peer(device)) {
            return Some(peer.ip());
        }
        self.server.as_ref()?.web_seen().into_iter().find(|(id, _)| id == device).map(|(_, ip)| ip)
    }

    /// Every frame: the pane list and theme for the connection threads; executor bookkeeping and argument files
    pub fn sync(&mut self, panes: Vec<Entry>, theme: &Theme) {
        let Some(hub) = &self.hub else {
            self.args.sync(Vec::new());
            self.panes.set_panes(panes, theme);
            return;
        };
        let executors = hub.executors();
        for pane in executors.keys().filter(|id| !panes.iter().any(|e| e.id == **id)) {
            hub.forget_pane(*pane);
        }
        let targets: Vec<(u64, PathBuf, Option<vg_link::proto::ClientInfo>)> = panes
            .iter()
            .filter(|e| executors.contains_key(&e.id))
            .map(|e| (e.id, e.handle.state_file().to_path_buf(), hub.info(e.id)))
            .collect();
        self.args.sync(targets);
        self.panes.set_panes(panes, theme);
    }
}
