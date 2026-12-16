//! Executor devices, App side: the `compassone mcp` bridge entry point, the per-pane environment, the agent adapters
//! ([`adapter`]) and the extra arguments written next to the state file of every pane that has an executor device, so
//! the zsh wrappers pick them up. The listener, hub and pane registry live in [`crate::remote`].

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use vg_core::settings::ProjectAgent;
use vg_link::proto::ClientInfo;

/// A fresh path for the local socket the `compassone mcp` bridges connect to: one per App instance (tests run several
/// in one process, and each must keep its own socket)
pub fn new_socket_path() -> PathBuf {
    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let pid = std::process::id();
    vg_core::paths::run_dir().join(if n == 0 { format!("link-{pid}.sock") } else { format!("link-{pid}-{n}.sock") })
}

/// Extra environment for every pane's shell: which pane it is and how the bridge reaches the App (`sock`: the App's socket)
pub fn pane_environment(pane: u64, sock: Option<&Path>) -> Vec<(String, String)> {
    let mut env = vec![("COMPASSONE_PANE".to_string(), pane.to_string())];
    if let Some(sock) = sock {
        env.push(("COMPASSONE_LINK_SOCK".to_string(), sock.to_string_lossy().into_owned()));
    }
    if let Ok(exe) = std::env::current_exe() {
        env.push(("COMPASSONE_BIN".to_string(), exe.to_string_lossy().into_owned()));
    }
    env
}

/// `compassone mcp --sock <path> --pane <id>`: run as the MCP server the agents start in a pane with an executor device. Returns None when the arguments aren't ours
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
        eprintln!("compassone mcp: executor devices need CompassOne on macOS or Linux");
        Some(1)
    }
}

/// What an agent's arguments are built from: the pane, the App's bridge socket, the pane's state file (the argument
/// files and the MCP config sit next to it) and what is known about its executor device
pub(crate) struct Ctx<'a> {
    pub pane: u64,
    pub sock: &'a Path,
    pub state_file: &'a Path,
    pub info: Option<&'a ClientInfo>,
}

/// The agents that can work on a pane's executor device, and the extra arguments that point them at it (the zsh
/// wrappers in `vg_core::shell` add them; see the module docs there). None: not supported yet. The wrapper of such an
/// agent warns in a pane with an executor and runs it unchanged, on this computer. Supporting one more agent is one
/// arm here plus its arguments function
pub(crate) fn adapter(agent: ProjectAgent) -> Option<fn(&Ctx) -> Vec<String>> {
    match agent {
        ProjectAgent::Claude => Some(|c: &Ctx| claude_args(c.state_file, c.info)),
        ProjectAgent::Codex => Some(|c: &Ctx| codex_args(c.pane, c.sock, c.info)),
        ProjectAgent::Copilot => Some(|c: &Ctx| copilot_args(c.state_file)),
        // Not installed where this was written, so its options couldn't be checked: no guessing
        ProjectAgent::Antigravity => None,
    }
}

/// The agents that can use an executor device (for the UI)
pub fn supported_agents() -> impl Iterator<Item = ProjectAgent> {
    ProjectAgent::ALL.into_iter().filter(|a| adapter(*a).is_some())
}

/// Argument files written per pane with an executor device (content, so unchanged files aren't rewritten every frame)
pub(crate) struct ArgsFiles {
    /// The App's bridge socket
    sock: PathBuf,
    written: HashMap<u64, (PathBuf, String)>,
}

impl ArgsFiles {
    pub fn new(sock: PathBuf) -> ArgsFiles {
        ArgsFiles { sock, written: HashMap::new() }
    }

    /// `targets`: (pane, its state file, its executor's info). Writes their files; removes those of every other pane
    pub fn sync(&mut self, targets: Vec<(u64, PathBuf, Option<ClientInfo>)>) {
        let keep: Vec<u64> = targets.iter().map(|(id, _, _)| *id).collect();
        for (id, state_file, info) in targets {
            let ctx = Ctx { pane: id, sock: &self.sock, state_file: &state_file, info: info.as_ref() };
            let files: Vec<(&str, Vec<String>)> =
                ProjectAgent::ALL.iter().filter_map(|a| adapter(*a).map(|args| (a.command(), args(&ctx)))).collect();
            let content = format!("{files:?}");
            if self.written.get(&id).is_some_and(|(_, c)| *c == content) {
                continue;
            }
            for (command, args) in &files {
                write_args(&state_file, command, args);
            }
            // Also the wrappers' sign that the pane has an executor: an agent without an argument file is warned about
            let _ = std::fs::write(mcp_config_path(&state_file), mcp_config(id, &self.sock));
            self.written.insert(id, (state_file, content));
        }
        let gone: Vec<u64> = self.written.keys().filter(|id| !keep.contains(id)).copied().collect();
        for id in gone {
            if let Some((state_file, _)) = self.written.remove(&id) {
                remove_args(&state_file);
            }
        }
    }
}

impl Drop for ArgsFiles {
    fn drop(&mut self) {
        self.sync(Vec::new());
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
    for agent in ProjectAgent::ALL {
        let _ = std::fs::remove_file(args_path(state_file, agent.command()));
    }
    let _ = std::fs::remove_file(mcp_config_path(state_file));
}

fn bridge_command(pane: u64, sock: &Path) -> (String, Vec<String>) {
    let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("compassone"));
    // Unit tests run from target/<profile>/deps/compassone-<hash>: the bridge is the real binary one level up
    #[cfg(test)]
    let exe = exe.parent().and_then(Path::parent).map(|d| d.join("compassone")).unwrap_or(exe);
    let exe = exe.to_string_lossy().into_owned();
    (exe, vec!["mcp".into(), "--sock".into(), sock.to_string_lossy().into_owned(), "--pane".into(), pane.to_string()])
}

fn mcp_config(pane: u64, sock: &Path) -> String {
    let (command, args) = bridge_command(pane, sock);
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
        // Read-only remote tools don't need a permission prompt each time; commands and edits still ask. Tools relayed
        // from the client's own MCP servers (`<server>__<tool>`) are never pre-allowed: Claude asks as usual
        "--allowedTools".into(),
        ["remote_read_file", "remote_list_dir", "remote_info"].map(|t| format!("{prefix}{t}")).join(","),
        "--append-system-prompt".into(),
        vg_link::mcp::agent_prompt(info, &[]),
    ]
}

/// TOML basic string (JSON string escapes are valid TOML)
fn toml_str(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| "\"\"".into())
}

pub fn codex_args(pane: u64, sock: &Path, info: Option<&ClientInfo>) -> Vec<String> {
    let (command, args) = bridge_command(pane, sock);
    let name = vg_link::mcp::SERVER_NAME;
    let args_toml = format!("[{}]", args.iter().map(|a| toml_str(a)).collect::<Vec<_>>().join(","));
    vec![
        "-c".into(),
        format!("mcp_servers.{name}.command={}", toml_str(&command)),
        "-c".into(),
        format!("mcp_servers.{name}.args={args_toml}"),
        "-c".into(),
        format!("developer_instructions={}", toml_str(&vg_link::mcp::agent_prompt(info, &[]))),
        // Codex's own shell would run commands on this computer
        "--disable".into(),
        "shell_tool".into(),
        "--disable".into(),
        "unified_exec".into(),
    ]
}

/// Copilot CLI's built-in tools that would act on this computer instead of the executor device (names as of Copilot
/// CLI 1.0.114; which of them a session has depends on the model and the OS). The model doesn't see them at all.
/// Subagents (`task`, `search_code_subagent`) go too: they come with their own local shell and file tools
const COPILOT_LOCAL_TOOLS: &str = "bash,read_bash,write_bash,stop_bash,list_bash,\
powershell,read_powershell,write_powershell,stop_powershell,list_powershell,\
view,create,edit,apply_patch,str_replace_editor,glob,grep,rg,lsp,task,search_code_subagent";

/// `state_file`: the pane's state file (the MCP config sits next to it)
pub fn copilot_args(state_file: &Path) -> Vec<String> {
    let server = vg_link::mcp::SERVER_NAME;
    // --excluded-tools / --deny-tool / --allow-tool take several values and would swallow the user's own arguments
    // (`copilot mcp list`): give each its values after `=` (one argument, comma-separated) and end with the
    // single-value --additional-mcp-config
    vec![
        // The bridge's MCP instructions (where the project lives, which tools to use) go into the system prompt; Copilot
        // has no option for extra system instructions, and otherwise includes MCP instructions only of allowlisted servers
        "--allow-all-mcp-server-instructions".into(),
        format!("--excluded-tools={COPILOT_LOCAL_TOOLS}"),
        // Whatever tool still tries to: every shell command and file write is refused (permission rules, by kind, so a
        // renamed or new built-in tool is covered too; deny rules win over --allow-all / --yolo)
        "--deny-tool=shell,write".into(),
        // Read-only remote tools don't need a permission prompt each time; commands and edits still ask, and so do the
        // tools relayed from the client's own MCP servers
        format!("--allow-tool={}", ["remote_read_file", "remote_list_dir", "remote_info"].map(|t| format!("{server}({t})")).join(",")),
        // The built-in Computer Use server drives this computer's apps and screen
        "--disable-mcp-server=computer-use".into(),
        "--additional-mcp-config".into(),
        format!("@{}", mcp_config_path(state_file).display()),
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

    /// Remote turned on (loopback), the App's code paired with a client session on this machine
    fn paired_client(h: &mut Harness<'_, CompassOneApp>, dir: &std::path::Path) -> (Session, String, u16) {
        h.state_mut().settings.remote_enabled = true;
        h.state_mut().settings.remote_port = 0;
        h.state_mut().remote.loopback_only = true;
        h.state_mut().sync_remote();
        let port = h.state().remote.server.as_ref().expect("listening").port();
        let vg_link::devices::Code::Active { code, .. } = h.state().remote.devices.code() else { panic!("locked") };
        let exec = Arc::new(Executor::new(Shell::Posix("/bin/zsh".into()), dir.canonicalize().unwrap()));
        let client = Session::start(Target::Pair { addr: std::net::SocketAddr::from(([127, 0, 0, 1], port)), code }, exec, "test", false, || {});
        step_until(h, "client connected", |_| matches!(client.conn(), Conn::Connected { .. }));
        let device = h.state().remote.devices.list().pop().unwrap().id;
        (client, device, port)
    }

    /// Real pane with a real zsh and a client session on this machine as its executor device: arguments for the
    /// wrappers get written, the client mirrors the pane and types into it, a request through the bridge socket runs
    /// on the client, and revoking the device cleans everything up
    #[test]
    fn executor_pane_end_to_end() {
        let mut h = Harness::builder().with_size(egui::vec2(900.0, 600.0)).build_eframe(|cc| {
            let mut app = CompassOneApp::new(cc);
            app.settings.save_history = false;
            app
        });
        step_until(&mut h, "pane", |h| h.state().ws.active_pane_id().is_some());
        let pane = h.state().ws.active_pane_id().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let (client, device, _) = paired_client(&mut h, dir.path());

        // Paired but not an executor yet: the pane list arrives, no wrapper files
        step_until(&mut h, "pane list", |_| client.panes().iter().any(|p| p.id == pane && !p.executor));
        let state_file = h.state().ws.panes[&pane].session.handle().state_file().to_path_buf();
        let args_file = std::path::PathBuf::from(format!("{}.link-claude", state_file.display()));
        assert!(!args_file.exists());

        // Pick the client as the pane's executor: wrapper arguments mention its OS
        assert!(h.state().remote.hub.as_ref().unwrap().set_executor(pane, Some(&device)));
        step_until(&mut h, "claude args", |_| std::fs::read_to_string(&args_file).is_ok_and(|s| s.contains("POSIX shell")));
        let args = std::fs::read_to_string(&args_file).unwrap();
        assert!(args.contains("--mcp-config\0") && args.contains("--disallowedTools\0Bash,"), "{args:?}");
        assert!(std::fs::read_to_string(format!("{}.link-codex", state_file.display())).unwrap().contains("shell_tool"));
        let copilot = std::fs::read_to_string(format!("{}.link-copilot", state_file.display())).unwrap();
        assert!(copilot.contains("\0--deny-tool=shell,write\0") && copilot.ends_with(&format!("\0@{}.link-mcp.json", state_file.display())), "{copilot:?}");
        // Not supported yet: no file, so the wrapper warns and runs it unchanged
        assert!(!std::path::Path::new(&format!("{}.link-agy", state_file.display())).exists());
        step_until(&mut h, "executor flag", |_| client.panes().iter().any(|p| p.id == pane && p.executor));

        // Typing on the client reaches the real shell; its output comes back in the mirror
        step_until(&mut h, "mirror", |_| client.screen_pane() == Some(pane));
        client.send_input("echo mirror-$((40+2))\r");
        step_until(&mut h, "mirror", |_| {
            client.screen().1.is_some_and(|s| s.lines.iter().flatten().any(|r| r.text.contains("mirror-42")))
        });

        // What the MCP bridge does: a request over the local socket runs on the client
        let out = vg_link::ipc::call(&h.state().remote.sock, pane, Some(Request::Shell { command: "pwd".into(), timeout_ms: None }), &AtomicBool::new(false));
        assert_eq!(out.text, dir.path().canonicalize().unwrap().to_string_lossy());

        // Revoke the device: wrapper files go away, the client is told; the listener keeps running for others
        assert!(h.state().remote.devices.revoke(&device));
        step_until(&mut h, "client stopped", |_| matches!(client.conn(), Conn::Stopped { .. }));
        step_until(&mut h, "cleanup", |h| !args_file.exists() && h.state().remote.hub.as_ref().unwrap().executor(pane).is_none());
        for rest in ["link-codex", "link-copilot", "link-mcp.json"] {
            assert!(!std::path::Path::new(&format!("{}.{rest}", state_file.display())).exists(), "{rest}");
        }
        assert!(h.state().remote.server.is_some());

        // Turning the feature off stops listening
        h.state_mut().settings.remote_enabled = false;
        h.state_mut().sync_remote();
        assert!(h.state().remote.server.is_none() && h.state().remote.hub.is_none());
    }

    /// Files of a real pane over both front ends: the root is the shell's working directory and follows `cd`; list,
    /// download and upload through the client link and the web page; nothing outside the folder is reachable
    #[test]
    fn files_of_a_real_pane_end_to_end() {
        use std::io::{Read, Write};
        use vg_link::client::TransferState;
        use vg_link::proto::FilesResult;
        let mut h = Harness::builder().with_size(egui::vec2(900.0, 600.0)).build_eframe(|cc| {
            let mut app = CompassOneApp::new(cc);
            app.settings.save_history = false;
            app
        });
        step_until(&mut h, "pane", |h| h.state().ws.active_pane_id().is_some());
        let pane = h.state().ws.active_pane_id().unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().canonicalize().unwrap();
        let root = base.join("项目");
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("README.md"), "hello").unwrap();
        std::fs::write(base.join("outside.txt"), "secret").unwrap();
        let here = base.join("client");
        std::fs::create_dir_all(&here).unwrap();

        // The shell cds into the project: that becomes the root
        h.state().ws.panes[&pane].session.write(format!("cd '{}'\r", root.display()).into_bytes());
        step_until(&mut h, "cwd", |h| h.state().ws.panes[&pane].session.shared.cwd().is_some_and(|d| d.canonicalize().ok() == Some(root.clone())));
        let (client, device, port) = paired_client(&mut h, &here);

        let list = |h: &mut Harness<'_, CompassOneApp>, path: &str| {
            let id = client.list_files(pane, path, false).unwrap();
            let mut got = None;
            step_until(h, "listing", |_| {
                got = client.files().filter(|(i, _)| *i == id).map(|(_, r)| r);
                got.is_some()
            });
            got.unwrap()
        };
        match list(&mut h, "") {
            FilesResult::Ok(l) => {
                assert_eq!(l.entries.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(), ["src", "README.md"]);
                assert!(l.root.ends_with("项目"), "{}", l.root);
            }
            other => panic!("{other:?}"),
        }
        assert!(matches!(list(&mut h, ".."), FilesResult::Err(_)));
        let finished = |h: &mut Harness<'_, CompassOneApp>, id: u64| {
            let mut t = None;
            step_until(h, "transfer", |_| {
                t = client.transfers().into_iter().find(|t| t.id == id && !matches!(t.state, TransferState::Starting | TransferState::Running));
                t.is_some()
            });
            t.unwrap()
        };
        // Client: download, then upload into src
        let t = finished(&mut h, client.download(pane, "README.md", &here));
        assert_eq!(t.state, TransferState::Done);
        assert_eq!(std::fs::read_to_string(here.join("README.md")).unwrap(), "hello");
        std::fs::write(here.join("notes.txt"), "from the client").unwrap();
        let t = finished(&mut h, client.upload(pane, "src", &here.join("notes.txt")));
        assert_eq!(t.state, TransferState::Done);
        assert_eq!(std::fs::read_to_string(root.join("src/notes.txt")).unwrap(), "from the client");

        // Web page: pair, list, upload (name clash), download by ticket
        let vg_link::devices::Code::Active { code, .. } = h.state().remote.devices.code() else { panic!("locked") };
        let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
        let body = format!(r#"{{"code":"{code}","name":"web"}}"#);
        let reply = vg_remote::test_client::request(addr, &format!("POST /api/pair HTTP/1.1\r\nContent-Length: {}\r\n\r\n{body}", body.len())).unwrap();
        let token = serde_json::from_str::<serde_json::Value>(&reply[reply.find("\r\n\r\n").unwrap() + 4..]).unwrap()["token"].as_str().unwrap().to_string();
        let ls = vg_remote::test_client::request(addr, &format!("GET /api/files?pane={pane}&path=src HTTP/1.1\r\nX-VG-Token: {token}\r\n\r\n")).unwrap();
        assert!(ls.starts_with("HTTP/1.1 200") && ls.contains(r#""name":"notes.txt""#), "{ls}");
        let up = vg_remote::test_client::request(addr, &format!("POST /api/files/upload?pane={pane}&path=src&name=notes.txt HTTP/1.1\r\nX-VG-Token: {token}\r\nContent-Length: 3\r\n\r\nweb")).unwrap();
        assert!(up.contains(r#""name":"notes (1).txt""#), "{up}");
        assert_eq!(std::fs::read_to_string(root.join("src/notes (1).txt")).unwrap(), "web");
        let req = r#"{"pane":PANE,"path":"src/notes (1).txt"}"#.replace("PANE", &pane.to_string());
        let ticket = vg_remote::test_client::request(addr, &format!("POST /api/files/ticket HTTP/1.1\r\nX-VG-Token: {token}\r\nContent-Length: {}\r\n\r\n{req}", req.len())).unwrap();
        let ticket = serde_json::from_str::<serde_json::Value>(&ticket[ticket.find("\r\n\r\n").unwrap() + 4..]).unwrap()["ticket"].as_str().unwrap().to_string();
        let mut c = vg_remote::test_client::connect(addr).unwrap();
        write!(c, "GET /api/files/download?ticket={ticket} HTTP/1.1\r\nConnection: close\r\n\r\n").unwrap();
        let mut got = Vec::new();
        let _ = c.read_to_end(&mut got);
        let got = String::from_utf8_lossy(&got);
        assert!(got.starts_with("HTTP/1.1 200") && got.ends_with("\r\n\r\nweb"), "{got}");
        let out = vg_remote::test_client::request(addr, &format!("GET /api/files?pane={pane}&path=.. HTTP/1.1\r\nX-VG-Token: {token}\r\n\r\n")).unwrap();
        assert!(out.starts_with("HTTP/1.1 400"), "{out}");

        // cd into src: the root follows, the old top level is out of reach
        h.state().ws.panes[&pane].session.write(b"cd src\r".to_vec());
        step_until(&mut h, "cwd follows", |h| h.state().ws.panes[&pane].session.shared.cwd().is_some_and(|d| d.ends_with("src")));
        match list(&mut h, "") {
            FilesResult::Ok(l) => assert_eq!(l.entries.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(), ["notes (1).txt", "notes.txt"]),
            other => panic!("{other:?}"),
        }
        let t = finished(&mut h, client.download(pane, "../README.md", &here));
        assert!(matches!(t.state, TransferState::Failed(_)), "{t:?}");

        // Revoked: the client is cut off, the web token stops working for files
        assert!(h.state().remote.devices.revoke(&device));
        step_until(&mut h, "client stopped", |_| matches!(client.conn(), vg_link::client::Conn::Stopped { .. }));
        h.state().remote.devices.revoke_all();
        let gone = vg_remote::test_client::request(addr, &format!("GET /api/files?pane={pane} HTTP/1.1\r\nX-VG-Token: {token}\r\n\r\n")).unwrap();
        assert!(gone.starts_with("HTTP/1.1 403"), "{gone}");
    }

    /// The child-process side of the fake MCP server (see `vg_link::mcp_host::fake`); does nothing in a normal run
    #[test]
    fn fake_mcp_server_entry() {
        if std::env::var_os(vg_link::mcp_host::fake::ENV).is_some() {
            vg_link::mcp_host::fake::run();
        }
    }

    /// A real pane whose executor device runs its own MCP server: the bridge on the App's socket lists the relayed tools
    /// next to the built-ins and calls them (a big image comes back intact); the Remote popup's data shows the counts;
    /// claude's arguments don't pre-allow them; when the pane drops the executor the agent is told and they disappear
    #[test]
    fn relayed_mcp_tools_in_a_real_pane() {
        use serde_json::json;
        use vg_link::mcp_host::{fake, McpHost, Status};
        let mut h = Harness::builder().with_size(egui::vec2(900.0, 600.0)).build_eframe(|cc| {
            let mut app = CompassOneApp::new(cc);
            app.settings.save_history = false;
            app
        });
        step_until(&mut h, "pane", |h| h.state().ws.active_pane_id().is_some());
        let pane = h.state().ws.active_pane_id().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("mcp.json");
        std::fs::write(&cfg, json!({"mcpServers": {"blender": fake::spec(&std::env::current_exe().unwrap(), &[])}}).to_string()).unwrap();
        let host = Arc::new(McpHost::new(cfg));
        host.reload();
        // The first start can be slow: a cold re-exec of this big test binary, and the login shell asked for its PATH
        let until = Instant::now() + Duration::from_secs(90);
        while !host.servers().iter().any(|s| s.status == Status::Running) {
            assert!(Instant::now() < until, "fake server didn't start: {:?}", host.servers());
            std::thread::sleep(Duration::from_millis(50));
        }

        // Pair a client that offers the host's tools
        let (plain, _, port) = paired_client(&mut h, dir.path());
        drop(plain);
        let vg_link::devices::Code::Active { code, .. } = h.state().remote.devices.code() else { panic!("locked") };
        let exec = Arc::new(Executor::new(Shell::Posix("/bin/zsh".into()), dir.path().canonicalize().unwrap()));
        let target = Target::Pair { addr: std::net::SocketAddr::from(([127, 0, 0, 1], port)), code };
        let client = Session::start_with_host(target, exec, Some(host.clone()), "test", false, || {});
        step_until(&mut h, "client connected", |_| matches!(client.conn(), Conn::Connected { .. }));
        let device = h.state().remote.devices.list().into_iter().find(|d| h.state().remote.hub.as_ref().unwrap().peer(&d.id).is_some()).unwrap().id;
        assert!(h.state().remote.hub.as_ref().unwrap().set_executor(pane, Some(&device)));
        step_until(&mut h, "relayed tools at the hub", |h| h.state().remote.hub.as_ref().unwrap().relayed(pane).servers.iter().map(|s| s.tools.len()).sum::<usize>() == 8);

        // claude: built-in read-only tools pre-allowed, relayed ones not
        let state_file = h.state().ws.panes[&pane].session.handle().state_file().to_path_buf();
        let args_file = std::path::PathBuf::from(format!("{}.link-claude", state_file.display()));
        step_until(&mut h, "claude args", |_| args_file.exists());
        let args = std::fs::read_to_string(&args_file).unwrap();
        assert!(args.contains("mcp__compassone__remote_read_file") && !args.contains("blender__"), "{args:?}");

        let (mut agent, bridge) = vg_link::mcp::testing::Agent::start(h.state().remote.sock.clone(), pane);
        let id = agent.request("initialize", json!({"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "t", "version": "1"}}));
        assert!(agent.reply(id, 10)["result"]["instructions"].as_str().unwrap().contains("(blender)"));
        let names = agent.tool_names();
        assert!(names.contains(&"remote_shell".to_string()) && names.contains(&"blender__image".to_string()), "{names:?}");
        let n = 1_200_000;
        let r = agent.call("blender__image", json!({"bytes": n}));
        assert_eq!(vg_link::files::b64::decode(r["content"][1]["data"].as_str().unwrap()).unwrap(), fake::image_bytes(n));
        let out = agent.call("remote_shell", json!({"command": "pwd"}));
        assert_eq!(out["content"][0]["text"], dir.path().canonicalize().unwrap().to_string_lossy().as_ref());

        // Executor removed from the pane: the agent is told and the relayed tools are gone
        assert!(h.state().remote.hub.as_ref().unwrap().set_executor(pane, None));
        agent.list_changed(15);
        assert!(!agent.tool_names().iter().any(|n| n.starts_with("blender__")));
        drop(client);
        drop(agent);
        bridge.join().unwrap();
        drop(host);
    }

    #[test]
    fn claude_args_end_with_a_single_value_option() {
        let args = super::claude_args(std::path::Path::new("/x/1.state"), None);
        assert_eq!(args[args.len() - 2], "--append-system-prompt");
        assert_eq!(args[1], "/x/1.state.link-mcp.json");
        let codex = super::codex_args(3, std::path::Path::new("/run/x.sock"), None);
        assert!(codex.iter().any(|a| a.starts_with("mcp_servers.compassone.args=[\"mcp\",\"--sock\"") && a.ends_with(",\"--pane\",\"3\"]")), "{codex:?}");
    }

    /// Copilot's multi-value options carry their values after `=` and the last option takes exactly one value, so the
    /// user's own arguments (`copilot mcp list`, `copilot -p "…"`) after them aren't swallowed (checked against Copilot
    /// CLI 1.0.114's parser: `copilot --deny-tool shell write version` treats `version` as a tool rule)
    #[test]
    fn copilot_args_keep_the_users_arguments() {
        let args = super::copilot_args(std::path::Path::new("/x/1 state"));
        assert_eq!(args[args.len() - 2..], ["--additional-mcp-config".to_string(), "@/x/1 state.link-mcp.json".to_string()]);
        for a in &args[..args.len() - 2] {
            assert!(a.starts_with("--") && (a.contains('=') || a == "--allow-all-mcp-server-instructions"), "{a}");
        }
        assert!(args.contains(&"--allow-tool=compassone(remote_read_file),compassone(remote_list_dir),compassone(remote_info)".to_string()));
        let excluded = args.iter().find_map(|a| a.strip_prefix("--excluded-tools=")).unwrap();
        for t in ["bash", "powershell", "view", "edit", "create", "apply_patch", "glob", "rg"] {
            assert!(excluded.split(',').any(|e| e == t), "{t}");
        }
        assert!(!excluded.contains(' '));
    }

    #[test]
    fn supported_agents_list() {
        use vg_core::settings::ProjectAgent;
        assert_eq!(super::supported_agents().collect::<Vec<_>>(), [ProjectAgent::Claude, ProjectAgent::Codex, ProjectAgent::Copilot]);
    }

    /// Real agents in a pane with an executor device (spends a few tokens / one premium request; run with `--ignored`,
    /// `VG_AGENT=claude`, `codex` or `copilot`):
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
        let dir = tempfile::tempdir().unwrap();
        let (client, device, _) = paired_client(&mut h, dir.path());
        assert!(h.state().remote.hub.as_ref().unwrap().set_executor(pane, Some(&device)));
        for _ in 0..30 {
            h.step();
            std::thread::sleep(Duration::from_millis(30));
        }
        let prompt = "Run the shell command: echo REMOTE_$((6*7)) . Then reply with only its output.";
        let cmd = match agent.as_str() {
            "codex" => format!("codex exec --skip-git-repo-check '{prompt}'\r"),
            // -p denies whatever would ask: allow the one remote tool it needs. The tool names it lists show what the
            // exclusions left (eprinted at the end)
            "copilot" => format!(
                "copilot -s --allow-tool='compassone(remote_shell)' -p '{prompt} On a second line, list the names of all the tools you can call, comma-separated.'\r"
            ),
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
