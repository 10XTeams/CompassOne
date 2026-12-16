//! Paired devices (browsers and CompassOne Clients) and the one app-wide pairing code both front ends redeem.
//!
//! - The code is 8 characters ([`crate::pair::new_code`]), valid for [`CODE_TTL`], works once; [`MAX_FAILURES`] wrong
//!   attempts from either front end lock pairing for [`LOCKOUT`] and drop the code.
//! - Every paired device gets its own 128-bit token. Only its SHA-256 is stored (`remote-devices.json`, mode 600), so
//!   pairings survive restarts while a leaked file can't be used to connect.
//! - [`Devices::guard`] / revocation: anything that acts for a device (typing into a pane) holds the read guard while it
//!   checks the device and acts; [`Devices::revoke`] takes the write lock, so once it returns nothing more lands.

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, RwLock, RwLockReadGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::pair;
use crate::proto::ClientInfo;

/// A pairing code is valid this long (the App renews it while the code is on screen)
pub const CODE_TTL: Duration = Duration::from_secs(10 * 60);
/// Wrong codes (both front ends together) before pairing is locked
pub const MAX_FAILURES: u32 = 5;
pub const LOCKOUT: Duration = Duration::from_secs(60);
/// `last_seen` is written to disk at most this often per device (web pages poll every second)
const SEEN_SAVE_EVERY: u64 = 60;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// A browser on the web page
    Web,
    /// CompassOne Client (can execute the agent's commands)
    Client,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Device {
    pub id: String,
    pub name: String,
    pub kind: Kind,
    /// SHA-256 of the token (hex); the token itself is never stored
    token_sha256: String,
    /// Unix seconds
    pub created: u64,
    pub last_seen: u64,
    /// Clients: what the client reported last time it connected
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub info: Option<ClientInfo>,
}

/// The pairing code as the App shows it
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Code {
    Active { code: String, left: Duration },
    /// Too many wrong attempts: no code until this has passed
    Locked(Duration),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PairError {
    /// Wrong or expired code; attempts left before the lockout
    Wrong { left: u32 },
    Locked(Duration),
}

#[derive(Serialize, Deserialize)]
struct Stored {
    version: u32,
    devices: Vec<Device>,
}

#[derive(Default)]
struct State {
    devices: Vec<Device>,
    code: Option<(String, Instant)>,
    failures: u32,
    locked_until: Option<Instant>,
    /// last_seen value last written to disk, per device
    saved_seen: HashMap<String, u64>,
}

impl State {
    fn locked(&mut self) -> Option<Duration> {
        let left = self.locked_until.and_then(|t| t.checked_duration_since(Instant::now())).filter(|d| !d.is_zero());
        if left.is_none() && self.locked_until.take().is_some() {
            self.failures = 0;
        }
        left
    }
}

pub struct Devices {
    path: Option<PathBuf>,
    state: Mutex<State>,
    gate: RwLock<()>,
}

pub fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs()
}

impl Devices {
    /// Devices stored at `path` (a missing or unreadable file = none paired yet)
    pub fn open(path: &Path) -> Devices {
        let devices = match std::fs::read(path) {
            Ok(b) => serde_json::from_slice::<Stored>(&b).map(|s| s.devices).unwrap_or_else(|e| {
                log::warn!("{}: {e}", path.display());
                Vec::new()
            }),
            Err(_) => Vec::new(),
        };
        let saved_seen = devices.iter().map(|d| (d.id.clone(), d.last_seen)).collect();
        Devices { path: Some(path.to_path_buf()), state: Mutex::new(State { devices, saved_seen, ..State::default() }), gate: RwLock::new(()) }
    }

    /// Not persisted (tests)
    pub fn in_memory() -> Devices {
        Devices { path: None, state: Mutex::new(State::default()), gate: RwLock::new(()) }
    }

    fn save(&self, st: &State) {
        let Some(path) = &self.path else { return };
        let json = match serde_json::to_vec_pretty(&Stored { version: 1, devices: st.devices.clone() }) {
            Ok(j) => j,
            Err(e) => return log::warn!("devices: {e}"),
        };
        if let Err(e) = path.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|_| write_private(path, &json)) {
            log::warn!("{}: {e}", path.display());
        }
    }

    pub fn list(&self) -> Vec<Device> {
        self.state.lock().unwrap().devices.clone()
    }

    pub fn get(&self, id: &str) -> Option<Device> {
        self.state.lock().unwrap().devices.iter().find(|d| d.id == id).cloned()
    }

    /// The current code, making a new one when there is none or it expired. Call it only while the code is shown:
    /// a code nobody looks at expires
    pub fn code(&self) -> Code {
        let mut st = self.state.lock().unwrap();
        if let Some(left) = st.locked() {
            return Code::Locked(left);
        }
        match &st.code {
            Some((code, at)) if at.elapsed() < CODE_TTL => Code::Active { code: code.clone(), left: CODE_TTL - at.elapsed() },
            _ => {
                let code = pair::new_code();
                st.code = Some((code.clone(), Instant::now()));
                Code::Active { code, left: CODE_TTL }
            }
        }
    }

    /// Pairing is locked after too many wrong codes: time left
    pub fn locked(&self) -> Option<Duration> {
        self.state.lock().unwrap().locked()
    }

    /// Replace the code now (the old one stops working)
    pub fn renew_code(&self) {
        let mut st = self.state.lock().unwrap();
        st.code = None;
        drop(st);
        self.code();
    }

    /// Check a pairing attempt: `matches` gets the current code. On success the code is used up and returned
    /// (the client handshake needs it for the server's proof); failures count towards the lockout
    pub fn redeem(&self, matches: impl FnOnce(&str) -> bool) -> Result<String, PairError> {
        let mut st = self.state.lock().unwrap();
        if let Some(left) = st.locked() {
            return Err(PairError::Locked(left));
        }
        let live = st.code.as_ref().filter(|(_, at)| at.elapsed() < CODE_TTL).map(|(c, _)| c.clone());
        if let Some(code) = live.filter(|c| matches(c)) {
            st.code = None;
            st.failures = 0;
            return Ok(code);
        }
        st.failures += 1;
        if st.failures >= MAX_FAILURES {
            st.code = None;
            st.locked_until = Some(Instant::now() + LOCKOUT);
            return Err(PairError::Locked(LOCKOUT));
        }
        Err(PairError::Wrong { left: MAX_FAILURES - st.failures })
    }

    /// Plain comparison for the web page (the code travels inside TLS there)
    pub fn redeem_typed(&self, typed: &str) -> Result<String, PairError> {
        let typed = pair::normalize(typed);
        self.redeem(|code| pair::constant_time_eq(pair::normalize(code).as_bytes(), typed.as_bytes()))
    }

    /// Register a newly paired device; returns it and its token (shown to the device once, never stored)
    pub fn add(&self, kind: Kind, name: &str, info: Option<ClientInfo>) -> (Device, String) {
        let token = pair::new_token();
        let name: String = name.chars().filter(|c| !c.is_control()).take(48).collect::<String>().trim().to_string();
        let now = now_secs();
        let device = Device {
            id: pair::new_nonce()[..16].to_string(),
            name: if name.is_empty() { "?".into() } else { name },
            kind,
            token_sha256: pair::token_hash(&token),
            created: now,
            last_seen: now,
            info,
        };
        let mut st = self.state.lock().unwrap();
        st.saved_seen.insert(device.id.clone(), now);
        st.devices.push(device.clone());
        self.save(&st);
        (device, token)
    }

    /// The device of `kind` holding `token`; refreshes its last-seen time
    pub fn authenticate(&self, token: &str, kind: Kind) -> Option<Device> {
        if token.len() < 16 {
            return None;
        }
        let hash = pair::token_hash(token);
        let mut st = self.state.lock().unwrap();
        let now = now_secs();
        let d = st.devices.iter_mut().find(|d| d.kind == kind && pair::constant_time_eq(d.token_sha256.as_bytes(), hash.as_bytes()))?;
        d.last_seen = now;
        let found = d.clone();
        if st.saved_seen.get(&found.id).is_none_or(|t| now >= t + SEEN_SAVE_EVERY) {
            st.saved_seen.insert(found.id.clone(), now);
            self.save(&st);
        }
        Some(found)
    }

    /// Update last-seen (e.g. a client disconnecting) and write it out
    pub fn touch(&self, id: &str) {
        let mut st = self.state.lock().unwrap();
        let now = now_secs();
        if let Some(d) = st.devices.iter_mut().find(|d| d.id == id) {
            d.last_seen = now;
            st.saved_seen.insert(id.to_string(), now);
            self.save(&st);
        }
    }

    /// A client reported its OS / shell / working directory
    pub fn set_info(&self, id: &str, info: ClientInfo) {
        let mut st = self.state.lock().unwrap();
        if let Some(d) = st.devices.iter_mut().find(|d| d.id == id) {
            if d.info.as_ref() != Some(&info) {
                d.info = Some(info);
                self.save(&st);
            }
        }
    }

    /// Hold while acting for a device (check it still exists, then act): revocation waits for it
    pub fn guard(&self) -> RwLockReadGuard<'_, ()> {
        self.gate.read().unwrap_or_else(|e| e.into_inner())
    }

    /// Wait until nothing is acting for a device any more (used when the whole feature stops)
    pub fn wait_idle(&self) {
        drop(self.gate.write().unwrap_or_else(|e| e.into_inner()));
    }

    /// Remove one device. Requests already acting for it finish first; nothing acts for it afterwards
    pub fn revoke(&self, id: &str) -> bool {
        let _w = self.gate.write().unwrap_or_else(|e| e.into_inner());
        let mut st = self.state.lock().unwrap();
        let before = st.devices.len();
        st.devices.retain(|d| d.id != id);
        st.saved_seen.remove(id);
        let removed = st.devices.len() != before;
        if removed {
            self.save(&st);
        }
        removed
    }

    pub fn revoke_all(&self) {
        let _w = self.gate.write().unwrap_or_else(|e| e.into_inner());
        let mut st = self.state.lock().unwrap();
        st.devices.clear();
        st.saved_seen.clear();
        self.save(&st);
    }
}

/// Write a file only the owner can read
pub fn write_private(path: &Path, data: &[u8]) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(path)?;
        // mode has no effect if the file already existed, so set it explicitly
        f.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        f.write_all(data)
    }
    #[cfg(not(unix))]
    {
        std::fs::write(path, data)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn active(d: &Devices) -> String {
        match d.code() {
            Code::Active { code, .. } => code,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn code_works_once_and_is_case_insensitive() {
        let d = Devices::in_memory();
        let code = active(&d);
        assert_eq!(active(&d), code, "stable while shown");
        assert_eq!(d.redeem_typed(&code.to_lowercase().replace('-', " ")), Ok(code.clone()));
        assert!(matches!(d.redeem_typed(&code), Err(PairError::Wrong { .. })), "used up");
        assert_ne!(active(&d), code, "a fresh one next time it's shown");
    }

    #[test]
    fn wrong_codes_lock_pairing() {
        let d = Devices::in_memory();
        let code = active(&d);
        for left in (1..MAX_FAILURES).rev() {
            assert_eq!(d.redeem(|_| false), Err(PairError::Wrong { left }));
        }
        assert!(matches!(d.redeem(|_| false), Err(PairError::Locked(_))));
        assert!(matches!(d.code(), Code::Locked(_)));
        assert!(matches!(d.redeem_typed(&code), Err(PairError::Locked(_))), "even the right code while locked");
    }

    #[test]
    fn tokens_are_per_device_hashed_and_persisted() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("remote-devices.json");
        let d = Devices::open(&path);
        let (web, web_token) = d.add(Kind::Web, "iPhone · Safari", None);
        let (cli, cli_token) = d.add(Kind::Client, "win-pc", Some(ClientInfo { os: "windows".into(), ..ClientInfo::default() }));
        assert_ne!(web_token, cli_token);
        assert_eq!(d.authenticate(&web_token, Kind::Web).map(|x| x.id), Some(web.id.clone()));
        assert!(d.authenticate(&web_token, Kind::Client).is_none(), "kind must match");
        assert!(d.authenticate("0123456789abcdef0123456789abcdef", Kind::Web).is_none());

        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(!raw.contains(&web_token) && !raw.contains(&cli_token), "{raw}");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        }

        // Survives a restart
        let again = Devices::open(&path);
        assert_eq!(again.authenticate(&cli_token, Kind::Client).and_then(|x| x.info).map(|i| i.os), Some("windows".into()));
        assert!(again.revoke(&web.id));
        assert!(again.authenticate(&web_token, Kind::Web).is_none());
        assert_eq!(Devices::open(&path).list().len(), 1);
        again.revoke_all();
        assert!(Devices::open(&path).list().is_empty());
        let _ = cli;
    }
}
