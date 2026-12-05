//! The App side of client mode (see `vg-link`): runs the hub while any pane is bound, hands it pane screens and input,
//! and writes the extra claude / codex arguments next to each bound pane's state file so the zsh wrappers pick them up.
//!
//! The listener only runs while at least one pane is bound: no open port when the feature isn't in use.

use std::collections::HashMap;
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use vg_core::Theme;
use vg_link::proto::{ClientInfo, Screen};
use vg_link::server::{Hub, Panes};

use crate::terminal::session::PaneHandle;

/// Certificate the clients pin (separate from phone input's, which is reissued when the address changes)
const IDENTITY_FILE: &str = "link-tls.json";

/// Local socket the `compassone mcp` bridges connect to (one per App process)
pub fn socket_path() -> PathBuf {
    vg_core::paths::run_dir().join(format!("link-{}.sock", std::process::id()))
}

/// Extra environment for every pane's shell: which pane it is and how the bridge reaches the App
pub fn pane_environment(pane: u64) -> Vec<(String, String)> {
    let mut env = vec![
        ("COMPASSONE_PANE".to_string(), pane.to_string()),
        ("COMPASSONE_LINK_SOCK".to_string(), socket_path().to_string_lossy().into_owned()),
    ];
    if let Ok(exe) = std::env::current_exe() {
        env.push(("COMPASSONE_BIN".to_string(), exe.to_string_lossy().into_owned()));
    }
    env
}

/// `compassone mcp --sock <path> --pane <id>`: run as the MCP server claude / codex start. Returns None when the arguments aren't ours
pub fn run_mcp_from_args() -> Option<i32> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) != Some("mcp") {
        return None;
    }
    let value = |flag: &str| args.iter().position(|a| a == flag).and_then(|i| args.get(i + 1)).cloned();
    let (Some(sock), Some(pane)) = (value("--sock"), value("--pane").and_then(|p| p.parse::<u64>().ok())) else {
        eprintln!("usage: compassone mcp --sock <path> --pane <id>");
        return Some(2);
    };
    #[cfg(unix)]
    {
        Some(match vg_link::mcp::serve(PathBuf::from(sock), pane) {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("compassone mcp: {e}");
                1
            }
        })
    }
    #[cfg(not(unix))]
    {
        let _ = (sock, pane);
        eprintln!("compassone mcp: client mode needs macOS or Linux on the server side");
        Some(1)
    }
}

/// Panes the hub may touch, refreshed by the UI thread every frame
#[derive(Default)]
pub(crate) struct LinkPanes {
    panes: Mutex<HashMap<u64, (PaneHandle, String)>>,
    theme: Mutex<Option<Theme>>,
}

impl Panes for LinkPanes {
    fn write(&self, pane: u64, text: &str, paste: bool) -> bool {
        let Some(h) = self.panes.lock().unwrap().get(&pane).map(|(h, _)| h.clone()) else { return false };
        if paste {
            h.paste(text);
        } else {
            h.write(text.as_bytes().to_vec());
        }
        true
    }

    fn screen(&self, pane: u64) -> Option<Screen> {
        let (h, title) = self.panes.lock().unwrap().get(&pane).cloned()?;
        let theme = self.theme.lock().unwrap().clone().unwrap_or(Theme::DARK);
        Some(h.link_screen(&theme, &title))
    }
}

pub(crate) struct Link {
    pub hub: Option<Hub>,
    #[cfg(unix)]
    ipc: Option<vg_link::ipc::IpcServer>,
    pub panes: Arc<LinkPanes>,
    /// Why the listener couldn't start
    pub error: Option<String>,
    /// Address and port being listened on
    pub listening: Option<(Ipv4Addr, u16)>,
    /// Argument files written per bound pane (content, so unchanged files aren't rewritten every frame)
    written: HashMap<u64, (PathBuf, String)>,
    ctx: egui::Context,
}

impl Link {
    pub fn new(ctx: egui::Context) -> Link {
        Link {
            hub: None,
            #[cfg(unix)]
            ipc: None,
            panes: Arc::new(LinkPanes::default()),
            error: None,
            listening: None,
            written: HashMap::new(),
            ctx,
        }
    }

    /// Start listening on `ip:port` (restarting if either changed). Restarting drops existing bindings
    fn ensure(&mut self, ip: Ipv4Addr, port: u16) -> Result<(), String> {
        if self.hub.is_some() && self.listening.is_some_and(|(i, p)| i == ip && (p == port || port == 0)) {
            return Ok(());
        }
        self.stop();
        // Tests keep the certificate in memory instead of the user's config directory
        let identity = if cfg!(test) {
            vg_remote::tls::generate(&[])
        } else {
            vg_remote::tls::load_or_create_pinned(&vg_core::paths::config_dir(), IDENTITY_FILE)
        }
        .map_err(|e| e.to_string())?;
        let tls = identity.server_config().map_err(|e| e.to_string())?;
        let fingerprint = vg_link::pair::fingerprint(&identity.cert);
        let hub = Hub::start(ip, port, tls, fingerprint, self.panes.clone()).map_err(|e| {
            if e.kind() == std::io::ErrorKind::AddrInUse {
                vg_core::tr!("端口 {port} 已被占用,在设置里换一个端口再试", "Port {port} is already in use. Pick another port in Settings")
            } else {
                vg_core::tr!("无法开始监听 {ip}:{port}:{e}", "Couldn't start listening on {ip}:{port}: {e}")
            }
        })?;
        let ctx = self.ctx.clone();
        hub.set_on_change(move || ctx.request_repaint());
        #[cfg(unix)]
        {
            let _ = std::fs::create_dir_all(vg_core::paths::run_dir());
            self.ipc = Some(vg_link::ipc::IpcServer::start(&socket_path(), hub.handle()).map_err(|e| e.to_string())?);
        }
        // The real port (differs from `port` when it was 0)
        self.listening = Some((ip, hub.addr().port()));
        self.hub = Some(hub);
        Ok(())
    }

    fn stop(&mut self) {
        #[cfg(unix)]
        {
            self.ipc = None;
        }
        self.hub = None;
        self.listening = None;
        // Don't keep closed panes alive through stale handles
        self.panes.panes.lock().unwrap().clear();
    }

    /// Bind `pane`: starts the listener if needed. Returns the pairing code (None when a client already paired)
    pub fn bind(&mut self, pane: u64, ip: Ipv4Addr, port: u16) -> Option<String> {
        match self.ensure(ip, port) {
            Ok(()) => {
                self.error = None;
                self.hub.as_ref().and_then(|h| h.bind(pane))
            }
            Err(e) => {
                self.error = Some(e);
                None
            }
        }
    }

    pub fn unbind(&mut self, pane: u64) {
        if let Some(h) = &self.hub {
            h.unbind(pane, "在 CompassOne 上解除了绑定 / unbound in CompassOne");
        }
    }

    pub fn status(&self, pane: u64) -> Option<vg_link::server::Status> {
        self.hub.as_ref().and_then(|h| h.status(pane))
    }

    /// Any bound pane has a client connected right now (status bar dot)
    pub fn any_connected(&self) -> bool {
        self.hub.as_ref().is_some_and(|h| h.bound_panes().iter().any(|p| h.status(*p).is_some_and(|s| s.connected)))
    }

    /// Every frame: pane handles and theme for the hub, argument files for the wrappers; stop listening once nothing is bound
    pub fn sync(&mut self, panes: Vec<(u64, PaneHandle, String)>, theme: &Theme) {
        let Some(hub) = &self.hub else {
            self.clear_written(&[]);
            return;
        };
        *self.panes.theme.lock().unwrap() = Some(theme.clone());
        let bound = hub.bound_panes();
        let mut files = Vec::new();
        {
            let mut map = self.panes.panes.lock().unwrap();
            map.clear();
            for (id, handle, title) in panes {
                if bound.contains(&id) {
                    files.push((id, handle.state_file().to_path_buf(), hub.info(id)));
                }
                map.insert(id, (handle, title));
            }
        }
        for (id, state_file, info) in files {
            let claude = claude_args(&state_file, info.as_ref());
            let codex = codex_args(id, info.as_ref());
            let content = format!("{claude:?}{codex:?}");
            if self.written.get(&id).is_some_and(|(_, c)| *c == content) {
                continue;
            }
            write_args(&state_file, "claude", &claude);
            write_args(&state_file, "codex", &codex);
            let _ = std::fs::write(mcp_config_path(&state_file), mcp_config(id));
            self.written.insert(id, (state_file, content));
        }
        self.clear_written(&bound);
        if bound.is_empty() {
            self.stop();
        }
    }

    /// Remove the argument files of panes that are no longer bound
    fn clear_written(&mut self, keep: &[u64]) {
        let gone: Vec<u64> = self.written.keys().filter(|id| !keep.contains(id)).copied().collect();
        for id in gone {
            if let Some((state_file, _)) = self.written.remove(&id) {
                remove_args(&state_file);
            }
        }
    }
}

impl Drop for Link {
    fn drop(&mut self) {
        self.clear_written(&[]);
    }
}

fn args_path(state_file: &Path, agent: &str) -> PathBuf {
    PathBuf::from(format!("{}.link-{agent}", state_file.display()))
}

fn mcp_config_path(state_file: &Path) -> PathBuf {
    PathBuf::from(format!("{}.link-mcp.json", state_file.display()))
}

fn write_args(state_file: &Path, agent: &str, args: &[String]) {
    let _ = std::fs::write(args_path(state_file, agent), args.join("\0"));
}

fn remove_args(state_file: &Path) {
    for agent in ["claude", "codex"] {
        let _ = std::fs::remove_file(args_path(state_file, agent));
    }
    let _ = std::fs::remove_file(mcp_config_path(state_file));
}

fn bridge_command(pane: u64) -> (String, Vec<String>) {
    let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("compassone"));
    // Unit tests run from target/<profile>/deps/compassone-<hash>: the bridge is the real binary one level up
    #[cfg(test)]
    let exe = exe.parent().and_then(Path::parent).map(|d| d.join("compassone")).unwrap_or(exe);
    let exe = exe.to_string_lossy().into_owned();
    (exe, vec!["mcp".into(), "--sock".into(), socket_path().to_string_lossy().into_owned(), "--pane".into(), pane.to_string()])
}

fn mcp_config(pane: u64) -> String {
    let (command, args) = bridge_command(pane);
    serde_json::json!({ "mcpServers": { vg_link::mcp::SERVER_NAME: { "type": "stdio", "command": command, "args": args } } }).to_string()
}

/// Claude Code's local tools that would act on this computer instead of the client
const CLAUDE_LOCAL_TOOLS: &str = "Bash,BashOutput,KillShell,Read,Write,Edit,NotebookEdit,Glob,Grep";

/// `state_file`: the pane's state file (the MCP config sits next to it)
pub fn claude_args(state_file: &Path, info: Option<&ClientInfo>) -> Vec<String> {
    let prefix = format!("mcp__{}__", vg_link::mcp::SERVER_NAME);
    // --mcp-config / --disallowedTools / --allowedTools take several values and would swallow the user's own arguments
    // (`claude "fix it"`, `claude mcp list`): end with the single-value --append-system-prompt
    vec![
        "--mcp-config".into(),
        mcp_config_path(state_file).to_string_lossy().into_owned(),
        "--disallowedTools".into(),
        CLAUDE_LOCAL_TOOLS.into(),
        // Read-only remote tools don't need a permission prompt each time; commands and edits still ask
        "--allowedTools".into(),
        ["remote_read_file", "remote_list_dir", "remote_info"].map(|t| format!("{prefix}{t}")).join(","),
        "--append-system-prompt".into(),
        vg_link::mcp::agent_prompt(info),
    ]
}

/// TOML basic string (JSON string escapes are valid TOML)
fn toml_str(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| "\"\"".into())
}

pub fn codex_args(pane: u64, info: Option<&ClientInfo>) -> Vec<String> {
    let (command, args) = bridge_command(pane);
    let name = vg_link::mcp::SERVER_NAME;
    let args_toml = format!("[{}]", args.iter().map(|a| toml_str(a)).collect::<Vec<_>>().join(","));
    vec![
        "-c".into(),
        format!("mcp_servers.{name}.command={}", toml_str(&command)),
        "-c".into(),
        format!("mcp_servers.{name}.args={args_toml}"),
        "-c".into(),
        format!("developer_instructions={}", toml_str(&vg_link::mcp::agent_prompt(info))),
        // Codex's own shell would run commands on this computer
        "--disable".into(),
        "shell_tool".into(),
        "--disable".into(),
        "unified_exec".into(),
    ]
}

#[cfg(all(test, unix))]
mod tests {
    use std::sync::atomic::AtomicBool;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use egui_kittest::Harness;
    use vg_link::client::{Conn, Session, Target};
    use vg_link::exec::{Executor, Shell};
    use vg_link::proto::Request;

    use crate::app::CompassOneApp;

    fn step_until(h: &mut Harness<'_, CompassOneApp>, what: &str, mut f: impl FnMut(&mut Harness<'_, CompassOneApp>) -> bool) {
        let until = Instant::now() + Duration::from_secs(15);
        while !f(h) {
            assert!(Instant::now() < until, "timed out waiting for {what}");
            h.step();
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Real pane with a real zsh, bound to a client session on this machine: arguments for the wrappers get written,
    /// the client mirrors the pane and types into it, and a request through the bridge socket runs on the client
    #[test]
    fn bound_pane_end_to_end() {
        let mut h = Harness::builder().with_size(egui::vec2(900.0, 600.0)).build_eframe(|cc| {
            let mut app = CompassOneApp::new(cc);
            app.settings.save_history = false;
            app
        });
        step_until(&mut h, "pane", |h| h.state().ws.active_pane_id().is_some());
        let pane = h.state().ws.active_pane_id().unwrap();
        let code = h.state_mut().link.bind(pane, std::net::Ipv4Addr::LOCALHOST, 0).expect("code");
        let (_, port) = h.state().link.listening.unwrap();
        h.step();

        let dir = tempfile::tempdir().unwrap();
        let exec = Arc::new(Executor::new(Shell::Posix("/bin/zsh".into()), dir.path().canonicalize().unwrap()));
        let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
        let client = Session::start(Target::Pair { addr, code }, exec, "test", false, || {});
        step_until(&mut h, "client connected", |_| matches!(client.conn(), Conn::Connected { .. }));

        // Wrapper arguments next to the pane's state file, mentioning the client's OS once it connected
        let state_file = h.state().ws.panes[&pane].session.handle().state_file().to_path_buf();
        let args_file = std::path::PathBuf::from(format!("{}.link-claude", state_file.display()));
        step_until(&mut h, "claude args", |_| std::fs::read_to_string(&args_file).is_ok_and(|s| s.contains("POSIX shell")));
        let args = std::fs::read_to_string(&args_file).unwrap();
        assert!(args.contains("--mcp-config\0") && args.contains("--disallowedTools\0Bash,"), "{args:?}");
        assert!(std::fs::read_to_string(format!("{}.link-codex", state_file.display())).unwrap().contains("shell_tool"));

        // Typing on the client reaches the real shell; its output comes back in the mirror
        client.send_input("echo mirror-$((40+2))\r");
        step_until(&mut h, "mirror", |_| {
            client.screen().1.is_some_and(|s| s.lines.iter().flatten().any(|r| r.text.contains("mirror-42")))
        });

        // What the MCP bridge does: a request over the local socket runs on the client
        let out = vg_link::ipc::call(&super::socket_path(), pane, Some(Request::Shell { command: "pwd".into(), timeout_ms: None }), &AtomicBool::new(false));
        assert_eq!(out.text, dir.path().canonicalize().unwrap().to_string_lossy());

        // Unbind: wrapper files go away, the listener stops, the client is told
        h.state_mut().link.unbind(pane);
        h.step();
        step_until(&mut h, "cleanup", |h| h.state().link.hub.is_none() && !args_file.exists());
        step_until(&mut h, "client stopped", |_| matches!(client.conn(), Conn::Stopped { .. }));
    }

    #[test]
    fn claude_args_end_with_a_single_value_option() {
        let args = super::claude_args(std::path::Path::new("/x/1.state"), None);
        assert_eq!(args[args.len() - 2], "--append-system-prompt");
        assert_eq!(args[1], "/x/1.state.link-mcp.json");
        let codex = super::codex_args(3, None);
        assert!(codex.iter().any(|a| a.starts_with("mcp_servers.compassone.args=[\"mcp\",\"--sock\"") && a.ends_with(",\"--pane\",\"3\"]")), "{codex:?}");
    }

    /// Real agents in a bound pane (spends a few tokens; run with `--ignored`, `VG_AGENT=claude` or `codex`):
    /// the agent must run its command through remote_shell on the client
    #[test]
    #[ignore]
    fn real_agent_uses_remote_tools() {
        let agent = std::env::var("VG_AGENT").unwrap_or_else(|_| "claude".into());
        let mut h = Harness::builder().with_size(egui::vec2(1000.0, 700.0)).build_eframe(|cc| {
            let mut app = CompassOneApp::new(cc);
            app.settings.save_history = false;
            app
        });
        step_until(&mut h, "pane", |h| h.state().ws.active_pane_id().is_some());
        let pane = h.state().ws.active_pane_id().unwrap();
        let code = h.state_mut().link.bind(pane, std::net::Ipv4Addr::LOCALHOST, 0).expect("code");
        let (_, port) = h.state().link.listening.unwrap();
        let dir = tempfile::tempdir().unwrap();
        let exec = Arc::new(Executor::new(Shell::Posix("/bin/zsh".into()), dir.path().canonicalize().unwrap()));
        let client = Session::start(Target::Pair { addr: std::net::SocketAddr::from(([127, 0, 0, 1], port)), code }, exec, "test", false, || {});
        step_until(&mut h, "client connected", |_| matches!(client.conn(), Conn::Connected { .. }));
        for _ in 0..30 {
            h.step();
            std::thread::sleep(Duration::from_millis(30));
        }
        let prompt = "Run the shell command: echo REMOTE_$((6*7)) . Then reply with only its output.";
        let cmd = match agent.as_str() {
            "codex" => format!("codex exec --skip-git-repo-check '{prompt}'\r"),
            _ => format!("claude -p --allowedTools mcp__compassone__remote_shell -- '{prompt}'\r"),
        };
        h.state().ws.panes[&pane].session.write(cmd.into_bytes());
        let until = Instant::now() + Duration::from_secs(240);
        loop {
            h.step();
            std::thread::sleep(Duration::from_millis(100));
            let ran = client.activity().iter().any(|a| a.output.as_deref() == Some("REMOTE_42"));
            if ran {
                break;
            }
            if Instant::now() > until {
                panic!("agent never ran the command on the client. Screen:\n{}", h.state().ws.panes[&pane].session.screen_tail(40));
            }
        }
        // And the answer shows up in the pane
        step_until(&mut h, "answer", |h| h.state().ws.panes[&pane].session.screen_tail(40).lines().any(|l| l.trim() == "REMOTE_42"));
        eprintln!("{}", h.state().ws.panes[&pane].session.screen_tail(20));
    }
}
