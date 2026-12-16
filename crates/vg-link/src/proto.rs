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
//! Files of the server computer (a pane's working directory) are listed with [`ToServer::FilesList`] and move in base64
//! chunks of [`crate::files::CHUNK`] bytes, at most [`TRANSFER_WINDOW`] bytes ahead of the receiver's acknowledgements,
//! so a big file can't fill memory or hold up screen updates on the same link; either side can stop a transfer.
//! The client announces the tools of the MCP servers it runs itself ([`ToServer::Tools`], again whenever they change);
//! the server calls them for a pane's agent with [`ToClient::ToolCall`] (stopped with [`ToClient::Cancel`]) and gets the
//! MCP result back unchanged, as JSON text in pieces of at most [`TOOL_RESULT_CHUNK`] bytes
//! ([`ToServer::ToolResult`]), at most [`TRANSFER_WINDOW`] bytes ahead of [`ToClient::ToolResultAck`].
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
    /// Switch to this pane on the server (same as "show on computer" on the web page)
    Focus { pane: u64 },
    /// The client's working directory changed (shown on the server)
    Cwd { cwd: String },
    /// List a folder of the server computer, relative to `pane`'s working directory. Answered with [`ToClient::Files`]
    FilesList {
        id: u64,
        pane: u64,
        path: String,
        #[serde(default)]
        hidden: bool,
    },
    /// Send me this file (relative to `pane`'s working directory): [`ToClient::DownloadStart`], chunks, then
    /// [`ToClient::DownloadEnd`] or [`ToClient::TransferError`]. The server keeps at most [`TRANSFER_WINDOW`] bytes
    /// unacknowledged ([`ToServer::DownloadAck`])
    Download { id: u64, pane: u64, path: String },
    /// Bytes of download `id` received and written so far
    DownloadAck { id: u64, upto: u64 },
    /// Put a file named `name` of `size` bytes into the folder `dir`: wait for [`ToClient::UploadReady`], then send
    /// [`ToServer::UploadChunk`]s (at most [`TRANSFER_WINDOW`] bytes ahead of [`ToClient::UploadAck`]) and
    /// [`ToServer::UploadEnd`]
    Upload { id: u64, pane: u64, dir: String, name: String, size: u64 },
    /// Base64 data
    UploadChunk { id: u64, data: String },
    UploadEnd { id: u64 },
    /// Stop a download or upload (an unfinished upload leaves nothing behind)
    TransferCancel { id: u64 },
    /// The tools of the MCP servers running on this computer that the agent may call (all of them, replacing the last
    /// announcement). Sent after connecting and whenever a server starts, stops or changes its tools
    Tools { servers: Vec<RelayServer> },
    /// A piece of the result of [`ToClient::ToolCall`] `id`: `data` is the JSON text of the MCP `CallToolResult` from
    /// byte `offset` on; `last` ends it. Offset 0 starts over (resent after a reconnect)
    ToolResult { id: u64, offset: u64, data: String, last: bool },
}

/// A tool of an MCP server on the client computer, as that server describes it (passed to the agent unchanged apart
/// from the name and a prefix on the description)
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RelayTool {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default)]
    pub description: String,
    pub input_schema: serde_json::Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_schema: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub annotations: Option<serde_json::Value>,
}

impl RelayTool {
    /// `annotations.readOnlyHint`: shown on the client only; it never skips an approval
    pub fn read_only(&self) -> bool {
        self.annotations.as_ref().and_then(|a| a.get("readOnlyHint")).and_then(serde_json::Value::as_bool).unwrap_or(false)
    }
}

/// A running MCP server on the client computer and its tools
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct RelayServer {
    pub name: String,
    pub tools: Vec<RelayTool>,
}

/// Bytes of tool-result JSON per [`ToServer::ToolResult`] frame
pub const TOOL_RESULT_CHUNK: usize = 128 * 1024;
/// Largest tool result (JSON text) that crosses the link; a bigger one is replaced by an error result saying so
pub const MAX_TOOL_RESULT: usize = 32 * 1024 * 1024;

/// Most bytes of one transfer in flight without an acknowledgement: bounds memory on both sides and how long screen
/// updates on the same link can queue behind file data
pub const TRANSFER_WINDOW: u64 = 1024 * 1024;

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
    /// Answer to [`ToServer::FilesList`]
    Files { id: u64, result: FilesResult },
    DownloadStart { id: u64, name: String, size: u64 },
    /// Base64 data
    DownloadChunk { id: u64, data: String },
    DownloadEnd { id: u64 },
    UploadReady { id: u64 },
    /// Bytes of upload `id` written so far
    UploadAck { id: u64, upto: u64 },
    /// The upload is in place under `name` (may differ from the one asked for: `name (1).ext` when taken)
    UploadDone { id: u64, name: String },
    /// A transfer failed or was stopped on the server (revoked, pane gone, disk error…)
    TransferError { id: u64, error: FsError },
    /// Call `tool` of the MCP server `server` running on the client with `args` (the agent's `arguments`, unchanged).
    /// Answered with [`ToServer::ToolResult`]; [`ToClient::Cancel`] stops it
    ToolCall { id: u64, server: String, tool: String, args: serde_json::Value },
    /// Bytes of tool result `id` received so far
    ToolResultAck { id: u64, upto: u64 },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum FilesResult {
    Ok(Listing),
    Err(FsError),
}

pub use crate::files::{FileEntry, FsError, Listing};

/// A pane as both front ends see it (the client over the link, the web page as JSON from `/api/state`)
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct PaneInfo {
    pub id: u64,
    /// Tab number (1-based)
    pub tab: usize,
    pub title: String,
    pub status: PaneStatus,
    /// Focused on the server
    pub active: bool,
    /// This client is the pane's executor device (its agent's commands run here). Always false on the web page
    pub executor: bool,
    /// Claude Code runs in the pane
    #[serde(default)]
    pub claude: bool,
}

/// The status light of a pane, same meaning as in the App. Serialized as `normal` / `busy` / `done` / `waiting`
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum PaneStatus {
    /// Idle, or finished and already seen (steady green)
    #[default]
    Normal,
    /// Running (red)
    Busy,
    /// Finished, not yet seen (blinks yellow / green)
    Done,
    /// Waiting for an answer, e.g. a permission prompt (blinks yellow / red)
    Waiting,
}

impl PaneStatus {
    /// The light's colors (dark theme of the App; the web page uses the same values): steady color, and the color it
    /// alternates with when blinking
    pub fn colors(self) -> ([u8; 3], Option<[u8; 3]>) {
        const GREEN: [u8; 3] = [0x3c, 0xcb, 0x7f];
        const RED: [u8; 3] = [0xff, 0x5f, 0x57];
        const YELLOW: [u8; 3] = [0xf5, 0xc5, 0x42];
        match self {
            PaneStatus::Normal => (GREEN, None),
            PaneStatus::Busy => (RED, None),
            PaneStatus::Done => (YELLOW, Some(GREEN)),
            PaneStatus::Waiting => (YELLOW, Some(RED)),
        }
    }

    /// Blink rate in Hz (Done slow, Waiting fast, like the App)
    pub fn blink_hz(self) -> f64 {
        match self {
            PaneStatus::Done => 0.8,
            PaneStatus::Waiting => 2.0,
            _ => 0.0,
        }
    }

    /// Short description: (Chinese, English)
    pub fn label(self) -> (&'static str, &'static str) {
        match self {
            PaneStatus::Normal => ("空闲", "Idle"),
            PaneStatus::Busy => ("执行中", "Running"),
            PaneStatus::Done => ("已完成", "Done"),
            PaneStatus::Waiting => ("等你输入", "Needs input"),
        }
    }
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
            ToClient::Panes {
                panes: vec![PaneInfo { id: 3, tab: 1, title: "p".into(), status: PaneStatus::Busy, active: true, executor: true, claude: true }],
            },
            ToClient::Welcome { proof: None, token: "t".into(), server: "mac".into() },
        ];
        for m in msgs {
            let json = serde_json::to_string(&m).unwrap();
            assert_eq!(serde_json::from_str::<ToClient>(&json).unwrap(), m);
        }
        let call = ToClient::ToolCall { id: 9, server: "blender".into(), tool: "render".into(), args: serde_json::json!({"w": 640}) };
        assert_eq!(serde_json::from_str::<ToClient>(&serde_json::to_string(&call).unwrap()).unwrap(), call);
        let tools = ToServer::Tools {
            servers: vec![RelayServer {
                name: "blender".into(),
                tools: vec![RelayTool { name: "render".into(), title: None, description: "d".into(), input_schema: serde_json::json!({"type":"object"}), output_schema: None, annotations: Some(serde_json::json!({"readOnlyHint": true})) }],
            }],
        };
        assert_eq!(serde_json::from_str::<ToServer>(&serde_json::to_string(&tools).unwrap()).unwrap(), tools);
        let hello = ToServer::Hello { version: VERSION, auth: Auth::Pair { nonce: "n".into() }, info: ClientInfo::default() };
        let json = serde_json::to_string(&hello).unwrap();
        assert!(json.contains(r#""t":"hello""#) && json.contains(r#""kind":"pair""#));
        assert_eq!(serde_json::from_str::<ToServer>(&json).unwrap(), hello);
    }

    #[test]
    fn pane_info_wire_format() {
        // The web page reads the same JSON: status as a plain word; `claude` may be missing from older peers
        let p = PaneInfo { id: 1, tab: 2, title: "t".into(), status: PaneStatus::Waiting, ..PaneInfo::default() };
        let json = serde_json::to_string(&p).unwrap();
        assert!(json.contains(r#""status":"waiting""#), "{json}");
        let old: PaneInfo = serde_json::from_str(r#"{"id":1,"tab":2,"title":"t","status":"busy","active":false,"executor":false}"#).unwrap();
        assert_eq!((old.status, old.claude), (PaneStatus::Busy, false));
        let focus = serde_json::to_string(&ToServer::Focus { pane: 4 }).unwrap();
        assert_eq!(focus, r#"{"t":"focus","pane":4}"#);
    }

    #[test]
    fn requests_parse_from_tool_arguments() {
        // The MCP bridge builds requests straight from tool-call arguments plus `op`
        let req: Request = serde_json::from_str(r#"{"op":"edit_file","path":"a","old_string":"x","new_string":"y"}"#).unwrap();
        assert_eq!(req, Request::EditFile { path: "a".into(), old_string: "x".into(), new_string: "y".into(), replace_all: false });
        assert_eq!(Request::Shell { command: "echo hi\necho there".into(), timeout_ms: None }.summary(), "$ echo hi…");
    }
}
