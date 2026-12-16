//! Messages on the link. Every frame is one JSON object tagged by `t`.
//!
//! Handshake (after TLS):
//! ```text
//! pairing:  C → Hello{Pair{nonce_c}}   S → Challenge{nonce_s}   C → Proof{mac_c}   S → Welcome{proof: mac_s, token}
//! resume:   C → Hello{Resume{token}}   S → Welcome{proof: None, token}                 (server key already pinned)
//! ```
//! A client pairs with the App, not with a pane. After the handshake the server pushes the pane list ([`ToClient::Panes`])
//! whenever it changes and the screen of the pane the client watches ([`ToClient::Screen`]); the client picks that pane
//! with [`ToServer::Watch`]. Panes whose executor device is this client send it [`ToClient::Exec`] requests.
//! The client proves knowledge of the code first, so a fake server learns nothing it can brute-force within the handshake;
//! the server then proves it too, so a fake server can't get the client to run commands. Both proofs cover the certificate
//! fingerprint the client actually saw, so a man in the middle with its own certificate fails both.

use serde::{Deserialize, Serialize};

/// Protocol version: bumped on incompatible changes; the server rejects other versions with a readable reason
pub const VERSION: u32 = 2;

/// What the client is: shown on the server and written into the tool descriptions, so the agent uses the right syntax
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ClientInfo {
    pub hostname: String,
    /// `macos` / `windows` / `linux`
    pub os: String,
    /// The shell commands run in, e.g. `PowerShell`, `zsh`
    pub shell: String,
    pub home: String,
    /// Working directory of the client's command session when it connected
    pub cwd: String,
    /// compassone-client version
    pub version: String,
}

impl ClientInfo {
    /// One-line description for the agent: "Windows (PowerShell), host DESKTOP-1, home C:\Users\me"
    pub fn describe(&self) -> String {
        let os = match self.os.as_str() {
            "macos" => "macOS",
            "windows" => "Windows",
            "linux" => "Linux",
            other => other,
        };
        format!("{os} ({}), host {}, home {}", self.shell, self.hostname, self.home)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Auth {
    /// First connection: prove knowledge of the pairing code shown on the server
    Pair { nonce: String },
    /// Reconnect with the token from an earlier Welcome
    Resume { token: String },
}

/// Client → server
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum ToServer {
    Hello { version: u32, auth: Auth, info: ClientInfo },
    Proof { mac: String },
    /// Result of an [`ToClient::Exec`]; may arrive after a reconnect
    Result { id: u64, out: Output },
    /// Typed on the client: written into `pane` as is; `paste` wraps it as a bracketed paste when the pane wants that
    Input {
        pane: u64,
        text: String,
        #[serde(default)]
        paste: bool,
    },
    /// Mirror this pane from now on
    Watch { pane: u64 },
    /// The client's working directory changed (shown on the server)
    Cwd { cwd: String },
}

/// Server → client
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum ToClient {
    Challenge { nonce: String },
    Welcome {
        /// Server's proof of the code (pairing only)
        proof: Option<String>,
        token: String,
        /// Server computer name, shown on the client
        server: String,
    },
    /// Handshake refused; the client shows `reason` and doesn't retry automatically
    Reject { reason: String, retry: bool },
    Exec { id: u64, req: Request },
    /// The caller gave up (timeout / agent interrupted): kill the command if it's still running
    Cancel { id: u64 },
    /// The panes on the server, sent again whenever something in the list changes
    Panes { panes: Vec<PaneInfo> },
    /// Screen of the watched pane
    Screen { pane: u64, screen: Screen },
    /// The server revoked this device: forget the token
    Unbound { reason: String },
}

/// A pane as the client sees it
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct PaneInfo {
    pub id: u64,
    /// Tab number (1-based)
    pub tab: usize,
    pub title: String,
    /// `normal` / `busy` / `done` / `waiting`
    pub status: String,
    /// Focused on the server
    pub active: bool,
    /// This client is the pane's executor device (its agent's commands run here)
    pub executor: bool,
}

/// Work the agent asks the client to do
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Request {
    Shell {
        command: String,
        #[serde(default)]
        timeout_ms: Option<u64>,
    },
    ReadFile {
        path: String,
        #[serde(default)]
        offset: Option<usize>,
        #[serde(default)]
        limit: Option<usize>,
    },
    WriteFile { path: String, content: String },
    EditFile {
        path: String,
        old_string: String,
        new_string: String,
        #[serde(default)]
        replace_all: bool,
    },
    ListDir {
        #[serde(default)]
        path: Option<String>,
    },
}

impl Request {
    /// One line for activity logs: `$ ls -la`, `read src/main.rs`
    pub fn summary(&self) -> String {
        let one_line = |s: &str| {
            let first = s.lines().next().unwrap_or("");
            let mut out: String = first.chars().take(160).collect();
            if out.len() < s.len() {
                out.push('…');
            }
            out
        };
        match self {
            Request::Shell { command, .. } => format!("$ {}", one_line(command)),
            Request::ReadFile { path, .. } => format!("read {path}"),
            Request::WriteFile { path, content } => format!("write {path} ({} bytes)", content.len()),
            Request::EditFile { path, .. } => format!("edit {path}"),
            Request::ListDir { path } => format!("ls {}", path.as_deref().unwrap_or(".")),
        }
    }

    /// Longest time the server waits for the result (the command's own timeout plus slack for transfer / reconnects)
    pub fn wait_limit(&self) -> std::time::Duration {
        let base = match self {
            Request::Shell { timeout_ms, .. } => crate::exec::shell_timeout(*timeout_ms),
            _ => std::time::Duration::from_secs(30),
        };
        base + std::time::Duration::from_secs(30)
    }
}

/// What goes back to the agent
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Output {
    pub text: String,
    pub is_error: bool,
}

impl Output {
    pub fn ok(text: impl Into<String>) -> Output {
        Output { text: text.into(), is_error: false }
    }
    pub fn err(text: impl Into<String>) -> Output {
        Output { text: text.into(), is_error: true }
    }
}

/// The visible screen of a pane, colors already resolved to RGB by the server's theme
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Screen {
    pub cols: u16,
    pub rows: u16,
    pub fg: [u8; 3],
    pub bg: [u8; 3],
    pub cursor_color: [u8; 3],
    /// (column, row), None when hidden
    pub cursor: Option<(u16, u16)>,
    /// One entry per row: runs of cells with the same style
    pub lines: Vec<Vec<Run>>,
    /// Pane title on the server
    pub title: String,
    /// Application cursor mode (vim / less): arrow keys must send `ESC O x`
    #[serde(default)]
    pub app_cursor: bool,
}

/// Cells starting at `col` that share colors and flags. With [`Run::WIDE`] every character covers two cells.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Run {
    pub col: u16,
    pub text: String,
    pub fg: [u8; 3],
    pub bg: [u8; 3],
    #[serde(default, skip_serializing_if = "is_zero")]
    pub flags: u8,
}

fn is_zero(v: &u8) -> bool {
    *v == 0
}

impl Run {
    pub const WIDE: u8 = 1;
    pub const UNDERLINE: u8 = 2;
    pub const STRIKE: u8 = 4;
    pub const BOLD: u8 = 8;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_round_trip() {
        let msgs = vec![
            ToClient::Exec { id: 7, req: Request::Shell { command: "ls".into(), timeout_ms: None } },
            ToClient::Screen {
                pane: 3,
                screen: Screen { cols: 2, rows: 1, lines: vec![vec![Run { col: 0, text: "hi".into(), ..Run::default() }]], ..Screen::default() },
            },
            ToClient::Panes { panes: vec![PaneInfo { id: 3, tab: 1, title: "p".into(), status: "busy".into(), active: true, executor: true }] },
            ToClient::Welcome { proof: None, token: "t".into(), server: "mac".into() },
        ];
        for m in msgs {
            let json = serde_json::to_string(&m).unwrap();
            assert_eq!(serde_json::from_str::<ToClient>(&json).unwrap(), m);
        }
        let hello = ToServer::Hello { version: VERSION, auth: Auth::Pair { nonce: "n".into() }, info: ClientInfo::default() };
        let json = serde_json::to_string(&hello).unwrap();
        assert!(json.contains(r#""t":"hello""#) && json.contains(r#""kind":"pair""#));
        assert_eq!(serde_json::from_str::<ToServer>(&json).unwrap(), hello);
    }

    #[test]
    fn requests_parse_from_tool_arguments() {
        // The MCP bridge builds requests straight from tool-call arguments plus `op`
        let req: Request = serde_json::from_str(r#"{"op":"edit_file","path":"a","old_string":"x","new_string":"y"}"#).unwrap();
        assert_eq!(req, Request::EditFile { path: "a".into(), old_string: "x".into(), new_string: "y".into(), replace_all: false });
        assert_eq!(Request::Shell { command: "echo hi\necho there".into(), timeout_ms: None }.summary(), "$ echo hi…");
    }
}
