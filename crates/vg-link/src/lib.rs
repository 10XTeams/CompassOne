//! Client mode: a CompassOne pane (the server) drives a second computer (the client).
//!
//! ```text
//!  claude / codex ──stdio MCP──> `compassone mcp` ──unix socket──> CompassOne (server) ══TLS══> compassone-client
//!        (remote_shell, remote_read_file, …)                       │  pane screen ─────────────────> mirror
//!                                                                   └<──────────── keystrokes ─────── (both sides type)
//! ```
//!
//! The AI agent keeps running on the server; every shell command and file operation it makes through the remote tools
//! runs on the client, and the output comes back as the tool result, i.e. into the agent's context.
//!
//! - [`proto`]: the messages exchanged over the link
//! - [`wire`]: length-prefixed JSON frames over a rustls connection, one pump thread per connection, heartbeats
//! - [`pair`]: pairing codes, mutual HMAC proofs bound to the server certificate, tokens
//! - [`tls`]: client-side TLS that records the server certificate while pairing and pins it afterwards
//! - [`server`]: the hub in CompassOne: pairing, bindings, request forwarding, screen mirroring
//! - [`client`]: the session in compassone-client: connect / resume, run requests, reconnect
//! - [`ipc`] + [`mcp`]: the `compassone mcp` bridge that claude / codex start, talking to the hub over a local socket
//! - [`exec`]: runs requests on the client (shell commands, file reads/writes/edits, directory listings)
//!
//! Only std threads and blocking IO: no async runtime, same as `vg-remote`.

pub mod client;
pub mod exec;
#[cfg(unix)]
pub mod ipc;
#[cfg(feature = "keys")]
pub mod keys;
#[cfg(unix)]
pub mod mcp;
pub mod pair;
pub mod proto;
pub mod server;
pub mod tls;
pub mod wire;

/// Default port of the link listener (the phone-input page uses 8787)
pub const DEFAULT_PORT: u16 = 8788;
