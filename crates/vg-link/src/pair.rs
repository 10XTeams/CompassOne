//! Pairing codes, proofs and tokens.
//!
//! The code never crosses the network: each side sends `HMAC-SHA256(code, role | fingerprint | nonce_c | nonce_s)`.
//! 8 characters from a 31-letter alphabet (~40 bits): a fake server that collects the client's proof can't brute-force
//! the code before the handshake times out, and the real server only allows a few online guesses.

use ring::{digest, hmac};

/// No 0/O, 1/I/L: easy to read aloud and type
const ALPHABET: &[u8] = b"23456789ABCDEFGHJKMNPQRSTUVWXYZ";
const CODE_LEN: usize = 8;

fn random_bytes<const N: usize>() -> [u8; N] {
    let mut buf = [0u8; N];
    getrandom::fill(&mut buf).expect("system random source unavailable");
    buf
}

/// New pairing code, `ABCD-EFGH`
pub fn new_code() -> String {
    // Rejection sampling keeps every letter equally likely
    let mut out = String::new();
    while out.len() < CODE_LEN + 1 {
        for b in random_bytes::<16>() {
            if (b as usize) < ALPHABET.len() * (256 / ALPHABET.len()) && out.len() < CODE_LEN + 1 {
                if out.len() == CODE_LEN / 2 {
                    out.push('-');
                }
                out.push(ALPHABET[b as usize % ALPHABET.len()] as char);
            }
        }
    }
    out
}

/// What the user typed → canonical form: uppercase, no dashes or spaces, look-alikes mapped (O→0 isn't in the alphabet, so it's dropped as wrong)
pub fn normalize(code: &str) -> String {
    code.chars().filter(|c| !c.is_whitespace() && *c != '-').map(|c| c.to_ascii_uppercase()).collect()
}

/// 128 random bits as hex
pub fn new_token() -> String {
    hex(&random_bytes::<16>())
}

pub fn new_nonce() -> String {
    hex(&random_bytes::<16>())
}

/// SHA-256 of the certificate DER, hex
pub fn fingerprint(cert_der: &[u8]) -> String {
    hex(digest::digest(&digest::SHA256, cert_der).as_ref())
}

/// `AB:CD:…` first 8 bytes, for showing on screen
pub fn short_fingerprint(fp: &str) -> String {
    fp.as_bytes().chunks(2).take(8).map(|c| String::from_utf8_lossy(c).to_uppercase()).collect::<Vec<_>>().join(":")
}

#[derive(Clone, Copy)]
pub enum Role {
    Client,
    Server,
}

pub fn proof(code: &str, role: Role, fingerprint: &str, nonce_c: &str, nonce_s: &str) -> String {
    let key = hmac::Key::new(hmac::HMAC_SHA256, normalize(code).as_bytes());
    let role = match role {
        Role::Client => "client",
        Role::Server => "server",
    };
    let msg = format!("compassone-link-v1|{role}|{fingerprint}|{nonce_c}|{nonce_s}");
    hex(hmac::sign(&key, msg.as_bytes()).as_ref())
}

/// Constant-time check of a received proof
pub fn verify(code: &str, role: Role, fingerprint: &str, nonce_c: &str, nonce_s: &str, mac: &str) -> bool {
    let expected = proof(code, role, fingerprint, nonce_c, nonce_s);
    constant_time_eq(expected.as_bytes(), mac.as_bytes())
}

pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_look_right() {
        for _ in 0..50 {
            let c = new_code();
            assert_eq!(c.len(), 9, "{c}");
            assert_eq!(&c[4..5], "-");
            assert!(normalize(&c).bytes().all(|b| ALPHABET.contains(&b)));
        }
        assert_ne!(new_code(), new_code());
        assert_eq!(normalize(" abcd-efgh "), "ABCDEFGH");
    }

    #[test]
    fn proofs_bind_code_role_and_certificate() {
        let p = proof("ABCD-EFGH", Role::Client, "fp", "nc", "ns");
        assert!(verify("abcdefgh", Role::Client, "fp", "nc", "ns", &p));
        assert!(!verify("ABCDEFGJ", Role::Client, "fp", "nc", "ns", &p));
        assert!(!verify("ABCDEFGH", Role::Server, "fp", "nc", "ns", &p));
        assert!(!verify("ABCDEFGH", Role::Client, "other-fp", "nc", "ns", &p));
        assert!(!verify("ABCDEFGH", Role::Client, "fp", "nc", "other", &p));
    }
}
