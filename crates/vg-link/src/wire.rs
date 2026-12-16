//! One TLS connection = one pump thread that owns the socket and the rustls state.
//!
//! Frames are a 4-byte big-endian length followed by that many bytes of JSON. A zero-length frame is a heartbeat:
//! each side sends one when it has been quiet for [`HEARTBEAT`], and gives the connection up after [`DEAD_AFTER`] of silence
//! (Wi-Fi dropped, laptop lid closed), so both sides notice a dead link without waiting for TCP.
//!
//! The pump polls with a short read timeout instead of splitting the stream: rustls state can't be shared between a
//! reader and a writer thread, and a LAN link doesn't mind ~15 ms of extra latency.

use std::io::{self, Read, Write};
use std::marker::PhantomData;
use std::net::{IpAddr, SocketAddr, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::de::DeserializeOwned;
use serde::Serialize;

pub const HEARTBEAT: Duration = Duration::from_secs(4);
pub const DEAD_AFTER: Duration = Duration::from_secs(15);
/// Handshake / blocking-write timeout
const IO_TIMEOUT: Duration = Duration::from_secs(10);
const POLL: Duration = Duration::from_millis(15);
/// Plaintext bytes written per pump round before reading again
const ROUND: usize = 64 * 1024;
/// Largest frame accepted (a file being written can be big; a screen is tens of KB)
pub const MAX_FRAME: usize = 32 * 1024 * 1024;

type Notify = Arc<dyn Fn() + Send + Sync>;

struct State {
    alive: AtomicBool,
    closing: AtomicBool,
    peer: SocketAddr,
    notify: Mutex<Option<Notify>>,
}

impl State {
    fn notify(&self) {
        if let Some(n) = self.notify.lock().unwrap().clone() {
            n();
        }
    }
}

/// Sends `S`, receives `R`
pub struct Link<S, R> {
    out: Sender<Vec<u8>>,
    inbox: Receiver<R>,
    state: Arc<State>,
    _send: PhantomData<fn(S)>,
}

/// Cloneable sending half
pub struct LinkSender<S> {
    out: Sender<Vec<u8>>,
    state: Arc<State>,
    _send: PhantomData<fn(S)>,
}

impl<S> Clone for LinkSender<S> {
    fn clone(&self) -> Self {
        LinkSender { out: self.out.clone(), state: self.state.clone(), _send: PhantomData }
    }
}

fn encode<S: Serialize>(msg: &S) -> Option<Vec<u8>> {
    let json = serde_json::to_vec(msg).ok()?;
    let mut frame = Vec::with_capacity(json.len() + 4);
    frame.extend_from_slice(&(json.len() as u32).to_be_bytes());
    frame.extend_from_slice(&json);
    Some(frame)
}

impl<S: Serialize> LinkSender<S> {
    /// false when the link is gone
    pub fn send(&self, msg: &S) -> bool {
        self.state.alive.load(Ordering::SeqCst) && encode(msg).is_some_and(|f| self.out.send(f).is_ok())
    }

    pub fn is_alive(&self) -> bool {
        self.state.alive.load(Ordering::SeqCst)
    }

    pub fn close(&self) {
        self.state.closing.store(true, Ordering::SeqCst);
    }
}

impl<S: Serialize, R: DeserializeOwned + Send + 'static> Link<S, R> {
    /// Connect to a server (TLS handshake done before returning)
    pub fn connect(addr: SocketAddr, config: Arc<rustls::ClientConfig>) -> io::Result<Link<S, R>> {
        let sock = TcpStream::connect_timeout(&addr, IO_TIMEOUT)?;
        let name = rustls::pki_types::ServerName::IpAddress(match addr.ip() {
            IpAddr::V4(ip) => ip.into(),
            IpAddr::V6(ip) => ip.into(),
        });
        let conn = rustls::ClientConnection::new(config, name).map_err(io::Error::other)?;
        Link::start(rustls::Connection::Client(conn), sock)
    }

    /// Accepted socket on the server (TLS handshake done before returning)
    pub fn accept(sock: TcpStream, config: Arc<rustls::ServerConfig>) -> io::Result<Link<S, R>> {
        let conn = rustls::ServerConnection::new(config).map_err(io::Error::other)?;
        Link::start(rustls::Connection::Server(conn), sock)
    }

    /// A server connection whose handshake the listener already ran (to read the negotiated ALPN)
    pub fn from_server(conn: rustls::ServerConnection, sock: TcpStream) -> io::Result<Link<S, R>> {
        Link::start(rustls::Connection::Server(conn), sock)
    }

    fn start(mut conn: rustls::Connection, mut sock: TcpStream) -> io::Result<Link<S, R>> {
        sock.set_nodelay(true)?;
        sock.set_read_timeout(Some(IO_TIMEOUT))?;
        sock.set_write_timeout(Some(IO_TIMEOUT))?;
        while conn.is_handshaking() {
            conn.complete_io(&mut sock)?;
        }
        sock.set_read_timeout(Some(POLL))?;
        let state = Arc::new(State {
            alive: AtomicBool::new(true),
            closing: AtomicBool::new(false),
            peer: sock.peer_addr()?,
            notify: Mutex::new(None),
        });
        let (out, out_rx) = mpsc::channel();
        let (in_tx, inbox) = mpsc::channel();
        {
            let state = state.clone();
            std::thread::Builder::new().name("vg-link".into()).spawn(move || {
                if let Err(e) = pump::<R>(&mut conn, &mut sock, &out_rx, &in_tx, &state) {
                    log::debug!("link {}: {e}", state.peer);
                }
                state.alive.store(false, Ordering::SeqCst);
                let _ = sock.shutdown(std::net::Shutdown::Both);
                state.notify();
            })?;
        }
        Ok(Link { out, inbox, state, _send: PhantomData })
    }
}

impl<S: Serialize, R> Link<S, R> {
    pub fn send(&self, msg: &S) -> bool {
        self.state.alive.load(Ordering::SeqCst) && encode(msg).is_some_and(|f| self.out.send(f).is_ok())
    }

    pub fn sender(&self) -> LinkSender<S> {
        LinkSender { out: self.out.clone(), state: self.state.clone(), _send: PhantomData }
    }
}

impl<S, R> Link<S, R> {
    /// Called (from the pump thread) after every incoming message and when the link dies: wake a UI or a waiter
    pub fn set_notify(&self, f: impl Fn() + Send + Sync + 'static) {
        *self.state.notify.lock().unwrap() = Some(Arc::new(f));
    }

    /// None on timeout or when the link died (check [`Link::is_alive`])
    pub fn recv_timeout(&self, d: Duration) -> Option<R> {
        self.inbox.recv_timeout(d).ok()
    }

    pub fn try_recv(&self) -> Option<R> {
        self.inbox.try_recv().ok()
    }

    /// Messages already received stay readable after the link dies
    pub fn is_alive(&self) -> bool {
        self.state.alive.load(Ordering::SeqCst)
    }

    pub fn peer(&self) -> SocketAddr {
        self.state.peer
    }

    /// Send close_notify and stop; the pump finishes writing what was already queued first
    pub fn close(&self) {
        self.state.closing.store(true, Ordering::SeqCst);
    }
}

impl<S, R> Drop for Link<S, R> {
    fn drop(&mut self) {
        self.close();
    }
}

fn would_block(e: &io::Error) -> bool {
    matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut | io::ErrorKind::Interrupted)
}

fn pump<R: DeserializeOwned>(
    conn: &mut rustls::Connection,
    sock: &mut TcpStream,
    out_rx: &Receiver<Vec<u8>>,
    in_tx: &Sender<R>,
    state: &State,
) -> io::Result<()> {
    let mut last_rx = Instant::now();
    let mut last_tx = Instant::now();
    let mut buf: Vec<u8> = Vec::new();
    let mut tmp = vec![0u8; 64 * 1024];
    // The frame being written and how far it got: big frames (file chunks) go out over several rounds
    let mut out: Vec<u8> = Vec::new();
    let mut pos = 0;
    let mut fast = false;
    loop {
        let mut closing = state.closing.load(Ordering::SeqCst);
        // At most ROUND bytes per round, then read: both sides keep reading while sending bulk data, so two transfers
        // in opposite directions can't fill both socket buffers and block each other
        let mut budget = if closing { usize::MAX } else { ROUND };
        while budget > 0 {
            if pos == out.len() {
                match out_rx.try_recv() {
                    Ok(frame) => (out, pos) = (frame, 0),
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        closing = true;
                        break;
                    }
                }
            }
            let end = pos + (out.len() - pos).min(budget);
            let n = conn.writer().write(&out[pos..end])?;
            if n == 0 {
                // rustls' plaintext buffer is full: move it to the socket first
                while conn.wants_write() {
                    conn.write_tls(sock)?;
                }
                continue;
            }
            pos += n;
            budget = budget.saturating_sub(n);
            last_tx = Instant::now();
        }
        if closing && pos < out.len() {
            conn.writer().write_all(&out[pos..])?;
            pos = out.len();
        }
        // Heartbeats only between frames
        if pos == out.len() && last_tx.elapsed() >= HEARTBEAT {
            conn.writer().write_all(&0u32.to_be_bytes())?;
            last_tx = Instant::now();
        }
        if closing {
            conn.send_close_notify();
        }
        while conn.wants_write() {
            conn.write_tls(sock)?;
        }
        if closing {
            return Ok(());
        }
        // More to send: only glance at the socket for incoming data instead of waiting a whole poll interval
        let busy = pos < out.len();
        if busy != fast {
            sock.set_read_timeout(Some(if busy { Duration::from_millis(1) } else { POLL }))?;
            fast = busy;
        }

        match conn.read_tls(sock) {
            Ok(0) => return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "peer closed")),
            Ok(_) => {
                conn.process_new_packets().map_err(io::Error::other)?;
                last_rx = Instant::now();
            }
            Err(e) if would_block(&e) => {}
            Err(e) => return Err(e),
        }
        // Drain plaintext every round, not only after new TLS records: the first frames can already sit in rustls when the
        // listener completed the handshake itself. The peer's last frames (e.g. "unbound") often arrive together with its
        // close_notify: parse them before stopping
        let mut eof = false;
        loop {
            match conn.reader().read(&mut tmp) {
                Ok(0) => {
                    eof = true;
                    break;
                }
                Ok(n) => buf.extend_from_slice(&tmp[..n]),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) => return Err(e),
            }
        }
        let mut got = false;
        while buf.len() >= 4 {
            let len = u32::from_be_bytes([buf[0], buf[1], buf[2], buf[3]]) as usize;
            if len > MAX_FRAME {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "frame too large"));
            }
            if buf.len() < 4 + len {
                break;
            }
            if len > 0 {
                // A message this side doesn't know (newer peer) is skipped: frames are length-delimited, the rest stays in sync
                match serde_json::from_slice::<R>(&buf[4..4 + len]) {
                    Ok(msg) => {
                        if in_tx.send(msg).is_err() {
                            // Receiver dropped: nobody's listening any more
                            state.closing.store(true, Ordering::SeqCst);
                        }
                        got = true;
                    }
                    Err(e) => log::debug!("link {}: skipped a frame: {e}", state.peer),
                }
            }
            buf.drain(..4 + len);
        }
        if got {
            state.notify();
        }
        if eof {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "peer closed"));
        }
        if last_rx.elapsed() > DEAD_AFTER {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "no heartbeat"));
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::proto::{ToClient, ToServer};
    use std::net::TcpListener;

    /// Server config from a throwaway self-signed certificate made by `vg-remote`'s generator would pull in another crate;
    /// tests use a fixed test certificate instead (see `test_cert`).
    pub(crate) fn test_server_config() -> (Arc<rustls::ServerConfig>, Vec<u8>) {
        let (cert, key) = crate::wire::test_cert::pair();
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let config = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![rustls::pki_types::CertificateDer::from(cert.clone())],
                rustls::pki_types::PrivateKeyDer::Pkcs8(key.into()),
            )
            .unwrap();
        (Arc::new(config), cert)
    }

    #[test]
    fn frames_flow_both_ways_and_pinning_works() {
        let (server_cfg, cert) = test_server_config();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (sock, _) = listener.accept().unwrap();
            let link: Link<ToClient, ToServer> = Link::accept(sock, server_cfg.clone()).unwrap();
            let got = link.recv_timeout(Duration::from_secs(5)).unwrap();
            link.send(&ToClient::Challenge { nonce: "n".into() });
            // second connection: pinned to a wrong fingerprint, the TLS handshake must fail
            let (sock, _) = listener.accept().unwrap();
            let refused = Link::<ToClient, ToServer>::accept(sock, server_cfg).is_err();
            std::thread::sleep(Duration::from_millis(100));
            (got, refused)
        });

        let (cfg, seen) = crate::tls::client_config(crate::tls::Expect::Any).unwrap();
        let link: Link<ToServer, ToClient> = Link::connect(addr, cfg).unwrap();
        assert_eq!(seen.lock().unwrap().clone(), Some(crate::pair::fingerprint(&cert)));
        link.send(&ToServer::Input { pane: 1, text: "héllo".into(), paste: false });
        assert_eq!(link.recv_timeout(Duration::from_secs(5)), Some(ToClient::Challenge { nonce: "n".into() }));

        let (cfg, _) = crate::tls::client_config(crate::tls::Expect::Pinned("00".repeat(32))).unwrap();
        assert!(Link::<ToServer, ToClient>::connect(addr, cfg).is_err());
        let (got, refused) = server.join().unwrap();
        assert_eq!(got, ToServer::Input { pane: 1, text: "héllo".into(), paste: false });
        assert!(refused);
    }
}

#[cfg(test)]
pub(crate) mod test_cert {
    //! A self-signed ECDSA P-256 certificate generated at test time with ring, DER built by hand (minimal, enough for rustls)
    use ring::rand::SystemRandom;
    use ring::signature::{EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_ASN1_SIGNING};

    fn tlv(tag: u8, body: &[u8]) -> Vec<u8> {
        let mut out = vec![tag];
        let len = body.len();
        if len < 0x80 {
            out.push(len as u8);
        } else if len < 0x100 {
            out.extend_from_slice(&[0x81, len as u8]);
        } else {
            out.extend_from_slice(&[0x82, (len >> 8) as u8, len as u8]);
        }
        out.extend_from_slice(body);
        out
    }
    fn seq(parts: &[&[u8]]) -> Vec<u8> {
        tlv(0x30, &parts.concat())
    }

    pub fn pair() -> (Vec<u8>, Vec<u8>) {
        let rng = SystemRandom::new();
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &rng).unwrap();
        let kp = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, pkcs8.as_ref(), &rng).unwrap();
        let ecdsa_sha256 = seq(&[&[0x06, 0x08, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x02]]);
        let name = seq(&[&tlv(0x31, &seq(&[&[0x06, 0x03, 0x55, 0x04, 0x03], &tlv(0x0c, b"test")]))]);
        let validity = seq(&[&tlv(0x17, b"200101000000Z"), &tlv(0x17, b"491231000000Z")]);
        let alg = seq(&[
            &[0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01],
            &[0x06, 0x08, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07],
        ]);
        let mut bits = vec![0u8];
        bits.extend_from_slice(kp.public_key().as_ref());
        let spki = seq(&[&alg, &tlv(0x03, &bits)]);
        let version = tlv(0xa0, &[0x02, 0x01, 0x02]);
        let tbs = seq(&[&version, &[0x02, 0x01, 0x01], &ecdsa_sha256, &name, &validity, &name, &spki]);
        let sig = kp.sign(&rng, &tbs).unwrap();
        let mut sig_bits = vec![0u8];
        sig_bits.extend_from_slice(sig.as_ref());
        let cert = seq(&[&tbs, &ecdsa_sha256, &tlv(0x03, &sig_bits)]);
        (cert, pkcs8.as_ref().to_vec())
    }
}
