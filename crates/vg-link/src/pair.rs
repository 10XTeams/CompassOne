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

/// SHA-256 of the certificate's public key (its SubjectPublicKeyInfo), hex. Pinning the key rather than the whole
/// certificate lets CompassOne renew the certificate (new dates, new LAN addresses) without breaking paired clients.
/// Falls back to the whole DER when the certificate can't be walked (both sides compute it the same way).
pub fn fingerprint(cert_der: &[u8]) -> String {
    hex(digest::digest(&digest::SHA256, spki(cert_der).unwrap_or(cert_der)).as_ref())
}

/// SHA-256 of a token, hex: what the device store keeps instead of the token
pub fn token_hash(token: &str) -> String {
    hex(digest::digest(&digest::SHA256, token.as_bytes()).as_ref())
}

/// (tag, contents, whole element, rest)
type Element<'a> = (u8, &'a [u8], &'a [u8], &'a [u8]);

/// One DER element
fn element(b: &[u8]) -> Option<Element<'_>> {
    let tag = *b.first()?;
    let first = *b.get(1)? as usize;
    let (len, head) = if first < 0x80 {
        (first, 2)
    } else {
        let n = first & 0x7f;
        if n == 0 || n > 4 {
            return None;
        }
        let mut len = 0usize;
        for i in 0..n {
            len = (len << 8) | *b.get(2 + i)? as usize;
        }
        (len, 2 + n)
    };
    let end = head.checked_add(len)?;
    (end <= b.len()).then(|| (tag, &b[head..end], &b[..end], &b[end..]))
}

/// Certificate → tbsCertificate → (optional [0] version), serial, signature, issuer, validity, subject, **SPKI**
fn spki(cert: &[u8]) -> Option<&[u8]> {
    let (0x30, cert, _, _) = element(cert)? else { return None };
    let (0x30, tbs, _, _) = element(cert)? else { return None };
    let mut rest = tbs;
    if rest.first() == Some(&0xa0) {
        rest = element(rest)?.3;
    }
    for _ in 0..5 {
        rest = element(rest)?.3;
    }
    let (0x30, _, whole, _) = element(rest)? else { return None };
    Some(whole)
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
    let msg = format!("compassone-link-v2|{role}|{fingerprint}|{nonce_c}|{nonce_s}");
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

    #[test]
    fn fingerprint_covers_the_key_not_the_certificate() {
        let (cert, _) = crate::wire::test_cert::pair();
        let key = spki(&cert).expect("walks the test certificate");
        assert_eq!(key[0], 0x30);
        assert_eq!(fingerprint(&cert), hex(digest::digest(&digest::SHA256, key).as_ref()));
        // Garbage falls back to hashing the bytes as they are
        assert_eq!(fingerprint(b"xyz"), hex(digest::digest(&digest::SHA256, b"xyz").as_ref()));
        assert_eq!(token_hash("a").len(), 64);
    }
}
