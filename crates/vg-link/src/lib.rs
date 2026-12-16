//! Remote, native side: CompassOne (the server) and CompassOne Client on another computer. The client pairs with the
//! App, mirrors any pane and types into it; panes that pick it as their *executor device* run their agent's commands on it.
//!
//! ```text
//!  claude / codex / copilot ──stdio MCP──> `compassone mcp` ──unix socket──> CompassOne (server) ══TLS══> compassone-client
//!                  (remote_shell, remote_read_file, …)                       │  pane screen ─────────────────> mirror
//!                                                                             └<──────────── keystrokes ─────── (both sides type)
//! ```
//!
//! The AI agent keeps running on the server; every shell command and file operation it makes through the remote tools
//! runs on the client, and the output comes back as the tool result, i.e. into the agent's context.
//!
//! - [`proto`]: the messages exchanged over the link
//! - [`wire`]: length-prefixed JSON frames over a rustls connection, one pump thread per connection, heartbeats
//! - [`pair`]: pairing codes, mutual HMAC proofs bound to the server's key, tokens
//! - [`devices`]: paired devices (web and client) with hashed tokens, and the app-wide pairing code
//! - [`tls`]: client-side TLS that records the server key while pairing and pins it afterwards
//! - [`server`]: the hub in CompassOne: client handshakes, pane lists, executor devices, request forwarding, mirroring
//! - [`client`]: the session in compassone-client: connect / resume, run requests, reconnect
//! - [`ipc`] + [`mcp`]: the `compassone mcp` bridge that the agents start, talking to the hub over a local socket
//! - [`mcp_host`]: MCP servers on the client computer whose tools the agent may call through the link (relayed tools)
//! - [`exec`]: runs requests on the client (shell commands, file reads/writes/edits, directory listings)
//! - [`files`]: the server computer's files for both front ends (browse / download / upload within a pane's folder)
//! - [`keys`]: one key -> terminal bytes table for the App, the client mirror and the web page
//!
//! The hub has no listener of its own: `vg-remote` accepts every connection on one port and hands TLS connections that
//! negotiated [`ALPN`] to [`server::HubHandle::serve`]; everything else is the web page.
//!
//! Only std threads and blocking IO: no async runtime, same as `vg-remote`.

pub mod client;
pub mod devices;
pub mod exec;
pub mod files;
#[cfg(unix)]
pub mod ipc;
pub mod keys;
#[cfg(unix)]
pub mod mcp;
pub mod mcp_host;
pub mod pair;
pub mod proto;
pub mod server;
pub mod tls;
pub mod wire;

/// Default port of the Remote listener (web page and clients share it)
pub const DEFAULT_PORT: u16 = 8787;

/// TLS ALPN protocol a client offers; the listener sends connections without it to the web page
pub const ALPN: &[u8] = b"compassone-link";
